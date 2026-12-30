//! A transaction that ran DDL before another session's DDL on a table, then changes the same table:
//! every pair of one change each, before the other's or while it waits for it, and random runs of
//! several. If it commits, the table is what the same statements give one after the other
//! (`serial`), column by column, its rows by scan and by each index, before and after a restart; else
//! it is what the other session left. (Its commit took a table's columns for a set: a column both
//! had changed was there twice, one changed went to the end, and later rows with it: 57 of 84 pairs
//! of ALTERs.)
//!
//! The same for other objects with lists whose order or positions mean something (an enum's labels,
//! a composite type's attributes, partitions, publications) or whose items have keys (rights).
//!
//! `DDL_MERGE_ALL=1` for every pair (a part of them runs else), `DDL_MERGE_SEED=<n>` for other
//! random runs, `DDL_MERGE_SHOW=1` for what each case came to.

mod common;

use common::Event;
use common::pgclient::PgClient;
use pg_engine::engine::{Engine, EngineOptions};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// What the other session does, and what this one does; `$` is a number of its own.
const CHANGES: &[&str] = &[
    "ALTER TABLE t ALTER a SET STATISTICS 5$",
    "ALTER TABLE t ALTER a SET DEFAULT 7$",
    "ALTER TABLE t ALTER b TYPE varchar(2$)",
    "ALTER TABLE t ALTER a TYPE bigint",
    "ALTER TABLE t ALTER a TYPE text USING a || 'x$'",
    "ALTER TABLE t ALTER a SET NOT NULL",
    "ALTER TABLE t DROP a",
    "ALTER TABLE t RENAME a TO a$",
    "ALTER TABLE t RENAME b TO b$",
    "ALTER TABLE t ADD c$ int; UPDATE t SET c$ = id + 10",
    "ALTER TABLE t ADD d$ int DEFAULT 4$; UPDATE t SET d$ = id WHERE id > 1",
    "ALTER TABLE t ADD CONSTRAINT k$ CHECK (a > 0)",
    "ALTER TABLE t ADD CONSTRAINT u$ UNIQUE (a)",
    "ALTER TABLE t ADD CONSTRAINT f$ FOREIGN KEY (a) REFERENCES r",
    "ALTER TABLE t VALIDATE CONSTRAINT nv",
    "ALTER TABLE t RENAME CONSTRAINT nv TO nv$",
    "ALTER TABLE t DROP CONSTRAINT t_pkey",
    "ALTER TABLE t SET (fillfactor = 5$)",
    "ALTER TABLE t ADD g$ int GENERATED ALWAYS AS (a * 2) STORED",
    "CREATE UNIQUE INDEX i$ ON t (a)",
    "CREATE INDEX i$ ON t ((a + 1)) WHERE b IS NOT NULL",
    "DROP INDEX tb",
    "CREATE TRIGGER g$ BEFORE UPDATE OF b ON t FOR EACH ROW WHEN (old.a > 0) EXECUTE FUNCTION trg()",
    "CREATE POLICY p$ ON t USING (a > 0)",
    "CREATE STATISTICS s$ ON a, b FROM t",
    "CREATE VIEW v$ AS SELECT a, b FROM t",
    "GRANT SELECT (a) ON t TO PUBLIC",
    "GRANT INSERT ON t TO ddl_merge_role",
    "COMMENT ON COLUMN t.a IS 'c$'",
    "INSERT INTO t VALUES (9$, 9$, 'n')",
    "UPDATE t SET b = b || '$'",
    "TRUNCATE t",
];

/// The same of other objects.
const OTHERS: &[&str] = &[
    "ALTER TYPE e ADD VALUE 'v$'",
    "ALTER TYPE e ADD VALUE 'w$' BEFORE 'b'",
    "ALTER TYPE e RENAME VALUE 'a' TO 'a$'",
    "ALTER TYPE ct ADD ATTRIBUTE x$ int",
    "ALTER TYPE ct DROP ATTRIBUTE p",
    "ALTER TYPE ct RENAME ATTRIBUTE q TO q$",
    "ALTER TYPE ct ALTER ATTRIBUTE q TYPE varchar(3$)",
    "ALTER DOMAIN d ADD CONSTRAINT dc$ CHECK (VALUE > $)",
    "ALTER DOMAIN d SET DEFAULT 1$",
    "ALTER DOMAIN d DROP CONSTRAINT d_check",
    "ALTER FUNCTION fn(int) SET work_mem = '1$MB'",
    "ALTER FUNCTION fn(int) SET search_path = s$",
    "CREATE OR REPLACE FUNCTION fn(i int) RETURNS int LANGUAGE sql AS 'SELECT $'",
    "GRANT EXECUTE ON FUNCTION fn(int) TO ddl_merge_role",
    "REVOKE ALL ON FUNCTION fn(int) FROM PUBLIC",
    "GRANT USAGE ON SCHEMA sc TO PUBLIC",
    "GRANT CREATE ON SCHEMA sc TO ddl_merge_role",
    "COMMENT ON SCHEMA sc IS '$'",
    "ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO PUBLIC",
    "ALTER DEFAULT PRIVILEGES GRANT INSERT ON TABLES TO ddl_merge_role",
    "ALTER PUBLICATION pb ADD TABLE other",
    "ALTER PUBLICATION pb ADD TABLE r (x)",
    "ALTER PUBLICATION pb DROP TABLE t",
    "ALTER PUBLICATION pb SET (publish = 'insert')",
    "CREATE TABLE pt$ PARTITION OF pt FOR VALUES IN ($)",
    "ALTER TABLE pt ADD z$ int DEFAULT 1$; UPDATE pt SET z$ = 3",
    "ALTER TABLE pt DROP b",
    "CREATE INDEX px$ ON pt (a)",
    "ALTER TABLE pt DETACH PARTITION pt0",
    "ALTER TABLE pt ADD UNIQUE (a, b)",
    "CREATE TABLE py$ PARTITION OF pt FOR VALUES IN (7)",
    "INSERT INTO pt VALUES (0, $)",
    "ALTER TABLE pt0 ADD CONSTRAINT pk$ CHECK (b < 1000)",
    "ALTER STATISTICS st SET STATISTICS 1$",
    "ALTER STATISTICS st RENAME TO st$",
    "ALTER SCHEMA sc OWNER TO ddl_merge_role",
    "ALTER FUNCTION fn(int) OWNER TO ddl_merge_role",
    "ALTER TYPE e OWNER TO ddl_merge_role",
    "GRANT USAGE ON TYPE e TO ddl_merge_other WITH GRANT OPTION",
    "REVOKE ALL ON TYPE e FROM PUBLIC",
    "ALTER SERVER sv OWNER TO ddl_merge_role",
    "ALTER SERVER sv OPTIONS (SET host 'h$')",
    "GRANT USAGE ON FOREIGN SERVER sv TO ddl_merge_other",
    "REVOKE USAGE ON FOREIGN SERVER sv FROM PUBLIC",
];

/// Pairs that always run: what each guards isn't in the part of the rest that does.
const ALWAYS: &[(&str, &str)] = &[
    ("REVOKE ALL ON FUNCTION", "GRANT EXECUTE ON FUNCTION"),
    ("GRANT EXECUTE ON FUNCTION", "REVOKE ALL ON FUNCTION"),
    ("ALTER FUNCTION fn(int) SET search_path", "CREATE OR REPLACE FUNCTION"),
    // (An ACL says who granted: beside a new owner it kept the old one's rights, which the new one's REVOKE didn't touch.)
    ("ALTER SCHEMA sc OWNER", "GRANT USAGE ON SCHEMA"),
    ("GRANT USAGE ON SCHEMA", "ALTER SCHEMA sc OWNER"),
    ("ALTER FUNCTION fn(int) OWNER", "REVOKE ALL ON FUNCTION"),
    ("REVOKE ALL ON FUNCTION", "ALTER FUNCTION fn(int) OWNER"),
    ("ALTER FUNCTION fn(int) OWNER", "CREATE OR REPLACE FUNCTION"),
    ("ALTER TYPE e OWNER", "GRANT USAGE ON TYPE"),
    ("REVOKE ALL ON TYPE", "ALTER TYPE e OWNER"),
    ("ALTER SERVER sv OWNER", "REVOKE USAGE ON FOREIGN SERVER"),
    ("GRANT USAGE ON FOREIGN SERVER", "ALTER SERVER sv OWNER"),
    ("ALTER SERVER sv OWNER", "ALTER SERVER sv OPTIONS"),
];

/// Both do the same under no lock yet that lets the second see it was done (a364-51b).
const OPEN: &str = "ALTER DOMAIN d DROP CONSTRAINT d_check | ALTER DOMAIN d DROP CONSTRAINT d_check | waits";

const SETUP: &str = "CREATE TABLE r(x int PRIMARY KEY); INSERT INTO r SELECT generate_series(1, 200); \
    CREATE TABLE t(id int PRIMARY KEY, a int, b text, CONSTRAINT nv CHECK (id > 0) NOT VALID); \
    CREATE INDEX tb ON t (b); INSERT INTO t VALUES (1, 11, 'x'), (2, 12, 'y'), (3, 13, 'z'); \
    CREATE TABLE other(z int); CREATE TABLE first(z int); \
    CREATE FUNCTION trg() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'; \
    CREATE TYPE e AS ENUM ('a', 'b', 'c'); CREATE TYPE ct AS (p int, q text, r int); CREATE DOMAIN d AS int CHECK (VALUE > 0); \
    CREATE FUNCTION fn(i int) RETURNS int LANGUAGE sql AS 'SELECT 0'; CREATE SCHEMA sc; CREATE PUBLICATION pb FOR TABLE t; \
    CREATE TABLE pt(a int, b int) PARTITION BY LIST (a); CREATE TABLE pt0 PARTITION OF pt FOR VALUES IN (0); INSERT INTO pt VALUES (0, 5); \
    CREATE STATISTICS st (ndistinct) ON id, b FROM t; \
    CREATE FOREIGN DATA WRAPPER fw; CREATE SERVER sv FOREIGN DATA WRAPPER fw OPTIONS (host 'h'); GRANT USAGE ON FOREIGN SERVER sv TO PUBLIC";

/// What `OTHERS` change.
const OBJECTS: &[&str] = &[
    "SELECT enumlabel, enumsortorder FROM pg_enum WHERE enumtypid = 'e'::regtype ORDER BY enumsortorder",
    "SELECT attnum, attname, atttypid::regtype, atttypmod, attisdropped FROM pg_attribute WHERE attrelid = (SELECT typrelid FROM pg_type WHERE typname = 'ct') ORDER BY 1",
    "SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint WHERE contypid = 'd'::regtype ORDER BY 1",
    "SELECT typdefault FROM pg_type WHERE typname = 'd'",
    "SELECT proowner::regrole, proconfig, proacl, prosrc FROM pg_proc WHERE proname = 'fn'",
    "SELECT typowner::regrole, typacl FROM pg_type WHERE typname = 'e'",
    "SELECT srvowner::regrole, srvacl, srvoptions FROM pg_foreign_server",
    "SELECT nspowner::regrole, nspacl, obj_description(oid, 'pg_namespace') FROM pg_namespace WHERE nspname = 'sc'",
    "SELECT defaclobjtype, defaclacl FROM pg_default_acl ORDER BY 1",
    "SELECT pubinsert, pubupdate, (SELECT string_agg(prrelid::regclass || coalesce(prattrs::text, ''), ' ' ORDER BY prrelid::regclass::text) FROM pg_publication_rel WHERE prpubid = p.oid) FROM pg_publication p",
    "SELECT attrelid::regclass, attnum, attname, attisdropped FROM pg_attribute WHERE attrelid IN (SELECT 'pt'::regclass UNION SELECT oid FROM pg_class WHERE relname ~ '^p[ty][0-9]') AND attnum > 0 ORDER BY 1::text, 2",
    "SELECT inhrelid::regclass, inhseqno, pg_get_expr(relpartbound, inhrelid) FROM pg_inherits JOIN pg_class c ON c.oid = inhrelid ORDER BY 1::text",
    "SELECT indexrelid::regclass, pg_get_indexdef(indexrelid) FROM pg_index WHERE indrelid::regclass::text ~ '^p[ty]' ORDER BY 1::text",
    "SELECT stxname, stxstattarget FROM pg_statistic_ext ORDER BY 1",
    "SELECT * FROM pt ORDER BY 1, 2",
    "INSERT INTO pt(a) VALUES (0), (1), (2)",
    "INSERT INTO pt(a) VALUES (0)",
    "SELECT * FROM pt ORDER BY 1, 2",
    "SELECT 'b'::e < 'c'::e, enum_range(NULL::e)",
    "SELECT 0::d",
    "SELECT fn(1)",
];

/// What the catalog says of the table and what belongs to it, one query a line.
const TABLE: &[&str] = &[
    "SELECT attnum, attname, atttypid::regtype, atttypmod, attnotnull, attisdropped, attstattarget, attgenerated, \
     CASE WHEN NOT attisdropped THEN attacl END, CASE WHEN NOT attisdropped THEN col_description(attrelid, attnum) END, \
     (SELECT pg_get_expr(adbin, adrelid) FROM pg_attrdef WHERE adrelid = attrelid AND adnum = attnum) \
     FROM pg_attribute WHERE attrelid = 't'::regclass AND attnum > 0 ORDER BY attnum",
    "SELECT conname, contype, convalidated, pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = 't'::regclass ORDER BY 1",
    "SELECT indexrelid::regclass, indisvalid, pg_get_indexdef(indexrelid) FROM pg_index WHERE indrelid = 't'::regclass ORDER BY 1::text",
    "SELECT reloptions, relacl, relchecks, relhastriggers FROM pg_class WHERE oid = 't'::regclass",
    "SELECT tgname, pg_get_triggerdef(oid) FROM pg_trigger WHERE tgrelid = 't'::regclass AND NOT tgisinternal ORDER BY 1",
    "SELECT polname, pg_get_expr(polqual, polrelid) FROM pg_policy WHERE polrelid = 't'::regclass ORDER BY 1",
    "SELECT stxname, pg_get_statisticsobjdef(oid) FROM pg_statistic_ext WHERE stxrelid = 't'::regclass ORDER BY 1",
    "SELECT c.relname, pg_get_viewdef(c.oid) FROM pg_class c WHERE relkind = 'v' AND relnamespace = 'public'::regnamespace ORDER BY 1",
];

fn line(events: &[Event]) -> String {
    let mut out = Vec::new();
    for e in events {
        match e {
            Event::Error(f) => out.push(format!("ERR {} {}", f.code, f.message)),
            Event::Result { rows, .. } => {
                out.extend(rows.iter().map(|r| r.iter().map(|v| v.as_deref().unwrap_or("NULL")).collect::<Vec<_>>().join("|")));
            }
            Event::Notice(_) => {}
        }
    }
    out.join("\n    ")
}

fn ask(c: &mut PgClient, sql: &str) -> String {
    line(&c.simple_query(sql).unwrap())
}

fn run(c: &mut PgClient, sql: &str) {
    let r = ask(c, sql);
    assert!(!r.contains("ERR "), "{sql}: {r}");
}

/// The table as the catalog has it, and its rows: each live column by itself, by a sequential scan
/// and by the indexes.
fn state(c: &mut PgClient) -> String {
    let mut out: Vec<String> = TABLE.iter().map(|q| ask(c, q)).collect();
    let columns = ask(c, "SELECT quote_ident(attname) FROM pg_attribute WHERE attrelid = 't'::regclass AND attnum > 0 AND NOT attisdropped ORDER BY attnum");
    for seq in ["on", "off"] {
        run(c, &format!("SET enable_seqscan = {seq}; SET enable_sort = {seq}"));
        for column in columns.lines().map(str::trim) {
            out.push(format!("{column}: {}", ask(c, &format!("SELECT {column} FROM t ORDER BY {column}")).replace("\n    ", " ")));
            out.push(ask(c, &format!("SELECT count(*) FROM t WHERE {column} IS NOT NULL")));
        }
    }
    run(c, "RESET enable_seqscan; RESET enable_sort");
    out.push(ask(c, "SELECT * FROM t ORDER BY id"));
    out.join("\n  ")
}

/// Whether the table still takes rows: what a new one, a change of all, and a delete come to.
fn use_it(c: &mut PgClient) -> String {
    let columns = ask(c, "SELECT quote_ident(attname) FROM pg_attribute WHERE attrelid = 't'::regclass AND attnum > 0 AND NOT attisdropped AND attgenerated = '' ORDER BY attnum");
    let first = columns.lines().next().unwrap_or("id").trim().to_string();
    let mut out = vec![ask(c, &format!("INSERT INTO t ({first}) VALUES (77)"))];
    out.extend(columns.lines().map(|x| ask(c, &format!("UPDATE t SET {0} = {0}", x.trim()))));
    out.push(ask(c, "INSERT INTO t VALUES (78, 78, 'w')"));
    out.push(ask(c, "DELETE FROM t WHERE id = 2"));
    out.push(ask(c, "ANALYZE t"));
    out.push(state(c));
    out.join("\n  ")
}

struct Case {
    name: String,
    /// It changes objects of `OTHERS`, not the table.
    others: bool,
    /// The other session's transaction, committed before (or while) this one's statements.
    theirs: Vec<String>,
    ours: Vec<String>,
    /// This transaction's first statement on the table waits for the other's end.
    wait: bool,
    /// It ends with PREPARE TRANSACTION, then COMMIT PREPARED, which must do it.
    prepared: bool,
}

struct Server(String);

impl Server {
    fn connect(&self, db: &str) -> PgClient {
        PgClient::connect(&self.0, "postgres", "pw", db).unwrap_or_else(|e| panic!("connect to {db}: {e:?}"))
    }

    fn fresh(&self, ctl: &mut PgClient, db: &str) {
        run(ctl, &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"));
        let create = format!("CREATE DATABASE {db} TEMPLATE ddl_merge");
        while let r = ask(ctl, &create) && !r.is_empty() {
            assert!(r.starts_with("ERR 55006"), "{create}: {r}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Whether the statements ran, each to its end; a failed one ends its transaction.
fn all(c: &mut PgClient, sqls: &[String]) -> Result<(), String> {
    for sql in sqls {
        let r = ask(c, sql);
        if r.contains("ERR ") {
            run(c, "ROLLBACK");
            return Err(r);
        }
    }
    Ok(())
}

type Kept = Mutex<Vec<(String, String, String)>>;

/// One case, in database `ddl_merge_<worker>`: how the transaction ended, and what is wrong with
/// the table. `alone`: what each of the others' transactions comes to by itself. `keep`: the case's
/// database (one of its own) and the table's state there, for after a restart.
fn check(srv: &Server, ctl: &mut PgClient, worker: usize, case: &Case, alone: &Mutex<BTreeMap<String, String>>, keep: Option<&Kept>) -> (Result<(), String>, Option<String>) {
    let own = keep.map(|k| format!("ddl_merge_kept_{}_{worker}", k.lock().unwrap().len()));
    let scratch = format!("ddl_merge_{worker}");
    let db = own.as_deref().unwrap_or(&scratch);
    srv.fresh(ctl, db);
    let (mut a, mut b) = (srv.connect(db), srv.connect(db));
    run(&mut a, "BEGIN; COMMENT ON TABLE first IS 'x'");
    let pid = ask(&mut a, "SELECT pg_backend_pid()");
    // (Neither waits for the other but where the case says so; if it did, it would for good.)
    run(&mut b, "SET lock_timeout = '15s'; BEGIN");
    let theirs = all(&mut b, &case.theirs);
    assert!(!theirs.as_ref().is_err_and(|e| e.contains("ERR 55P03")), "{}: waits for this transaction", case.name);
    let mut ours = Ok(());
    let mut rest = &case.ours[..];
    if case.wait && theirs.is_ok() {
        a.send_query(&case.ours[0]).unwrap();
        rest = &case.ours[1..];
        let limit = Instant::now() + Duration::from_secs(20);
        while !a.readable_within(Duration::from_millis(2)).unwrap() && ask(ctl, &format!("SELECT cardinality(pg_blocking_pids({pid}))")) == "0" {
            assert!(Instant::now() < limit, "{}: neither done nor waiting", case.name);
        }
        run(&mut b, "COMMIT");
        let r = line(&a.results().unwrap());
        if r.contains("ERR ") {
            run(&mut a, "ROLLBACK");
            ours = Err(r);
        }
    } else if theirs.is_ok() {
        run(&mut b, "COMMIT");
    }
    if ours.is_ok() {
        let gid = format!("{db}_{}", case.prepared as u8);
        let last = if case.prepared { format!("PREPARE TRANSACTION '{gid}'") } else { "COMMIT".into() };
        ours = all(&mut a, rest).and_then(|()| match ask(&mut a, &last) {
            r if r.contains("ERR ") => Err(r),
            _ => Ok(()),
        });
        if case.prepared && ours.is_ok() {
            let r = ask(&mut b, &format!("COMMIT PREPARED '{gid}'"));
            assert!(r.is_empty(), "{}: prepared, then {r}", case.name);
        }
    }
    let shown = |c: &mut PgClient| match case.others {
        true => OBJECTS.iter().map(|q| ask(c, q)).collect::<Vec<_>>().join("\n  "),
        false => state(c) + &use_it(c),
    };
    let here = shown(&mut b);
    if let Some(keep) = keep {
        keep.lock().unwrap().push((db.to_string(), case.name.clone(), state(&mut b)));
    }
    drop((a, b));
    // The same, one after the other. (Without this one's, as often: kept.)
    let key = theirs.as_ref().map_or(String::new(), |()| case.theirs.join("; "));
    let known = if ours.is_err() { alone.lock().unwrap().get(&key).cloned() } else { None };
    if let Some(serial) = known {
        return (ours, differs(&here, &serial));
    }
    srv.fresh(ctl, &scratch);
    let mut c = srv.connect(&scratch);
    let _ = theirs.is_ok().then(|| run(&mut c, &case.theirs.join("; ")));
    if ours.is_ok() {
        run(&mut c, "BEGIN; COMMENT ON TABLE first IS 'x'");
        if let Err(e) = all(&mut c, &case.ours).and_then(|()| match ask(&mut c, "COMMIT") {
            r if r.contains("ERR ") => Err(r),
            _ => Ok(()),
        }) {
            return (ours, Some(format!("committed, but not after the other: {e}\n    here: {}", here.lines().next().unwrap_or(""))));
        }
    }
    let serial = shown(&mut c);
    let bad = differs(&here, &serial);
    if ours.is_err() {
        alone.lock().unwrap().insert(key, serial);
    }
    (ours, bad)
}

fn differs(here: &str, serial: &str) -> Option<String> {
    let (h, s): (Vec<&str>, Vec<&str>) = (here.lines().collect(), serial.lines().collect());
    let i = (0..h.len().max(s.len())).find(|&i| h.get(i) != s.get(i))?;
    Some(format!("one after the other: {}\n    here:                {}", s.get(i).unwrap_or(&""), h.get(i).unwrap_or(&"")))
}

struct OnPanic<'a>(&'a str);

impl Drop for OnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("in {}", self.0);
        }
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % n
    }
}

fn open(dir: &std::path::Path) -> (std::sync::Arc<Engine>, Server) {
    let engine = Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        sync: false,
        idle_close: Duration::from_secs(60),
        superuser: "postgres".into(),
        max_prepared_transactions: 20,
        password: Some("pw".into()),
        settings: vec![("autovacuum".into(), "off".into())],
        ..Default::default()
    })
    .unwrap();
    let auth = pg_engine::server::AuthMethod::Trust;
    let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", pg_engine::server::ServerOptions { auth }).unwrap();
    (engine, Server(addr.to_string()))
}

#[test]
fn concurrent_changes_of_one_table_go_together_or_fail() {
    const THREADS: usize = 8;
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = open(dir.path());
    let mut ctl = srv.connect("postgres");
    run(&mut ctl, "CREATE ROLE ddl_merge_role; CREATE ROLE ddl_merge_other");
    run(&mut ctl, "CREATE DATABASE ddl_merge");
    let mut t = srv.connect("ddl_merge");
    run(&mut t, SETUP);
    drop(t);

    let split = |s: &str, n: usize| -> Vec<String> { s.replace('$', &n.to_string()).split("; ").map(str::to_string).collect() };
    let whole = std::env::var_os("DDL_MERGE_ALL").is_some();
    let mut cases = Vec::new();
    for (list, others) in [(CHANGES, false), (OTHERS, true)] {
        for (i, theirs) in list.iter().enumerate() {
            for (j, ours) in list.iter().enumerate() {
                // (Every pair of changes of the table's columns, a part of the rest; waiting is
                // another way to the same merge.)
                let always = ALWAYS.iter().any(|(a, b)| theirs.starts_with(a) && ours.starts_with(b));
                let columns = !others && i < 11 && j < 11;
                for (wait, part) in [(false, if columns { 1 } else { 6 }), (true, 13)] {
                    if whole && (!wait || (i + j) % 3 == 0) || (i + 2 * j) % part == 0 || always && !wait {
                        let name = format!("{theirs} | {ours}{}", if wait { " | waits" } else { "" });
                        if name != OPEN {
                            let prepared = (i + j) % 4 == 1;
                            let name = if prepared { name + " | prepared" } else { name };
                            cases.push(Case { name, others, theirs: split(theirs, 1), ours: split(ours, 2), wait, prepared });
                        }
                    }
                }
            }
        }
    }
    let seed = std::env::var("DDL_MERGE_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1u64);
    let mut rng = Rng(seed);
    for k in 0..if whole { 300 } else { 60 } {
        let mut some = |n: usize, at: usize| -> Vec<String> {
            (0..=rng.below(n)).flat_map(|i| split(CHANGES[rng.below(CHANGES.len())], at + i)).collect()
        };
        let (theirs, ours) = (some(3, 1), some(3, 5));
        let name = format!("random {seed}/{k}: {} | {}", theirs.join("; "), ours.join("; "));
        cases.push(Case { name, others: false, theirs, ours, wait: k % 2 == 1, prepared: k % 3 == 1 });
    }

    let (next, wrong, ends) = (AtomicUsize::new(0), Mutex::new(Vec::new()), Mutex::new(BTreeMap::<String, usize>::new()));
    let (alone, kept) = (Mutex::new(BTreeMap::new()), Kept::default());
    let show = std::env::var_os("DDL_MERGE_SHOW").is_some();
    std::thread::scope(|s| {
        for k in 0..THREADS {
            let (srv, cases, next, wrong, ends, alone, kept) = (&srv, &cases, &next, &wrong, &ends, &alone, &kept);
            s.spawn(move || {
                let mut ctl = srv.connect("postgres");
                while let Some(case) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let _at = OnPanic(&case.name);
                    let (end, bad) = check(srv, &mut ctl, k, case, alone, case.name.starts_with("random").then_some(kept));
                    let end = end.err().map_or("committed".to_string(), |e| e.chars().take(9).collect());
                    if show {
                        println!("{end} {}{}", case.name, if bad.is_some() { " WRONG" } else { "" });
                    }
                    *ends.lock().unwrap().entry(end).or_default() += 1;
                    if let Some(bad) = bad {
                        wrong.lock().unwrap().push(format!("{}\n    {bad}", case.name));
                    }
                }
            });
        }
    });
    println!("{:?}", ends.lock().unwrap());
    let mut wrong = wrong.into_inner().unwrap();
    wrong.sort();
    assert!(wrong.is_empty(), "{} of {} went wrong:\n{}", wrong.len(), cases.len(), wrong.join("\n"));
    drop(ctl);
    engine.shutdown();
    drop(engine);
    let (engine, srv) = open(dir.path());
    for (db, name, was) in kept.into_inner().unwrap() {
        assert_eq!(state(&mut srv.connect(&db)), was, "after a restart: {name}");
    }
    engine.shutdown();
}

/// What another session committed since a transaction's first DDL, and what the transaction then
/// writes or changes: refused, or right (the count is 0). None is in the changed table's own record.
#[test]
fn a_transaction_that_ran_ddl_misses_no_committed_change() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineOptions { data_dir: dir.path().into(), sync: false, ..Default::default() }).unwrap();
    let (mut a, mut b) = (engine.connect(1, "postgres", "postgres", "t").unwrap(), engine.connect(2, "postgres", "postgres", "t").unwrap());
    let cases = [
        ("ALTER TABLE ch ADD c int; UPDATE ch SET c = 5", "UPDATE t SET id = 11 WHERE id = 1", "SELECT count(*) FROM ch WHERE c IS DISTINCT FROM 5"),
        ("CREATE UNIQUE INDEX ci ON ch (tid)", "UPDATE t SET id = 11 WHERE id = 1", "SET enable_seqscan = off; SELECT 1 - count(*) FROM ch WHERE tid = 11; RESET enable_seqscan"),
        ("CREATE TABLE p5 PARTITION OF p FOR VALUES IN (5)", "INSERT INTO p VALUES (5)", "SELECT count(*) FROM pd WHERE a = 5"),
        ("ALTER TABLE n ADD FOREIGN KEY (tid) REFERENCES t", "DELETE FROM t WHERE id = 3", "SELECT count(*) FROM n WHERE tid NOT IN (SELECT id FROM t)"),
        ("ALTER TABLE n ADD FOREIGN KEY (tid) REFERENCES u", "TRUNCATE u", "SELECT count(*) FROM n WHERE tid NOT IN (SELECT id FROM u)"),
        ("CREATE TRIGGER g BEFORE INSERT ON n FOR EACH ROW EXECUTE FUNCTION tf()", "INSERT INTO n VALUES (3, 'x')", "SELECT count(*) FROM n WHERE b = 'x'"),
        ("ALTER TABLE u DROP CONSTRAINT u_pkey", "ALTER TABLE n ADD FOREIGN KEY (tid) REFERENCES u", "SELECT count(*) FROM pg_constraint WHERE contype = 'f' AND confrelid = 'u'::regclass"),
        ("ALTER TABLE t ALTER id TYPE bigint", "ALTER TABLE ch DROP CONSTRAINT ch_tid_fkey", "SELECT count(*) FROM pg_constraint WHERE contype = 'f' AND conrelid = 'ch'::regclass"),
        ("CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'", "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 2'", "SELECT count(*) - 1 FROM pg_proc WHERE proname = 'f'"),
        ("CREATE TYPE ty AS ENUM ('a')", "CREATE TYPE ty AS (i int)", "SELECT count(*) - 1 FROM pg_type WHERE typname = 'ty'"),
    ];
    let mut wrong = Vec::new();
    let mut done = 0;
    for (theirs, mine, count) in cases {
        let all = |s: &mut pg_engine::session::Session, sql: &str| {
            sql.split("; ").try_fold(String::new(), |_, q| s.query(q).map(|r| format!("{:?}", r.last().map(|r| &r.rows))))
        };
        for q in [
            "DROP SCHEMA IF EXISTS s CASCADE; CREATE SCHEMA s; SET search_path = s",
            "CREATE TABLE first (i int); CREATE TABLE t (id int PRIMARY KEY); INSERT INTO t VALUES (1), (2), (3)",
            "CREATE TABLE ch (id int PRIMARY KEY, tid int REFERENCES t ON UPDATE CASCADE); INSERT INTO ch VALUES (1, 1), (2, 2)",
            "CREATE TABLE u (id int PRIMARY KEY); INSERT INTO u VALUES (3); CREATE TABLE n (tid int, b text); INSERT INTO n VALUES (3, 'y')",
            "CREATE TABLE p (a int) PARTITION BY LIST (a); CREATE TABLE pd PARTITION OF p DEFAULT",
        ] {
            all(&mut a, q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
        }
        a.query("CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN new.b = ''t''; RETURN new; END'").unwrap();
        all(&mut b, "SET search_path = s; BEGIN; COMMENT ON TABLE first IS 'x'").unwrap();
        all(&mut a, theirs).unwrap_or_else(|e| panic!("{theirs}: {e:?}"));
        let r = all(&mut b, mine).and_then(|_| all(&mut b, "COMMIT"));
        let _ = b.query("ROLLBACK");
        match r {
            Err(e) if ["40001", "42P01", "42704", "42830", "42710", "42723", "23503", "0A000"].contains(&e.code) => {}
            Err(e) => wrong.push(format!("{theirs} / {mine}: {e:?}")),
            // (The last SELECT's row, a RESET after it aside.)
            Ok(_) => {
                done += 1;
                let of: String = count.split("; ").filter_map(|q| a.query(q).unwrap().last().map(|r| format!("{:?}", r.rows))).filter(|r| r != "[]").collect();
                if of != "[[Int8(0)]]" {
                    wrong.push(format!("{theirs} / {mine}: {of}"));
                }
            }
        }
    }
    eprintln!("{done} of {} went through", cases.len());
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    drop((a, b));
    engine.shutdown();
}

/// Two changes of the cluster-wide catalogs that can't both be: a name twice, or a reference to a role
/// that the other drops. Whatever the one that commits last did in between (its catalog then has the
/// other's change already, and its commit finds nothing new: it checked nothing), at most one stays.
#[test]
fn two_changes_of_the_clusters_catalogs_that_dont_go_together_leave_one() {
    const APART: &[(&str, &str)] = &[
        ("CREATE ROLE x", "CREATE ROLE x SUPERUSER"),
        ("ALTER ROLE y RENAME TO x", "ALTER ROLE z RENAME TO x"),
        ("CREATE ROLE x", "ALTER ROLE z RENAME TO x"),
        ("ALTER TABLESPACE s1 RENAME TO sx", "ALTER TABLESPACE s2 RENAME TO sx"),
        ("ALTER DATABASE one OWNER TO y", "DROP ROLE y"),
        ("REASSIGN OWNED BY z TO y", "DROP ROLE y"),
        ("ALTER TABLESPACE s1 OWNER TO y", "DROP ROLE y"),
        ("GRANT y TO z", "DROP ROLE y"),
        ("GRANT z TO y", "DROP ROLE y"),
        ("ALTER ROLE y SET work_mem = '1MB'", "DROP ROLE y"),
        ("GRANT CREATE ON DATABASE one TO y", "DROP ROLE y"),
        // (Recorded twice, a REVOKE left one.)
        ("GRANT y TO z", "GRANT y TO z"),
        ("GRANT SET ON PARAMETER log_statement TO y", "GRANT SET ON PARAMETER log_statement TO z"),
    ];
    const BROKEN: &str = "SELECT (SELECT count(*) - count(DISTINCT rolname) FROM pg_authid) + (SELECT count(*) - count(DISTINCT spcname) FROM pg_tablespace)
        + (SELECT count(*) - count(DISTINCT (roleid, member, grantor)) FROM pg_auth_members) + (SELECT count(*) - count(DISTINCT parname) FROM pg_parameter_acl)
        + (SELECT count(*) FROM (SELECT datdba FROM pg_database UNION ALL SELECT spcowner FROM pg_tablespace UNION ALL SELECT roleid FROM pg_auth_members
           UNION ALL SELECT member FROM pg_auth_members UNION ALL SELECT setrole FROM pg_db_role_setting WHERE setrole <> 0
           UNION ALL SELECT grantee FROM pg_database, aclexplode(datacl) WHERE grantee <> 0) r(r) WHERE r NOT IN (SELECT oid FROM pg_authid))";
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = open(dir.path());
    let mut ctl = srv.connect("postgres");
    for sql in ["SET allow_in_place_tablespaces = on", "CREATE TABLESPACE s1 LOCATION ''", "CREATE TABLESPACE s2 LOCATION ''", "CREATE DATABASE one", "CREATE DATABASE two"] {
        run(&mut ctl, sql);
    }
    let mut failed = Vec::new();
    for (mine, theirs) in APART.iter().flat_map(|&(a, b)| [(a, b), (b, a)]) {
        for (between, last, from) in ["", "SELECT 1", "CREATE TABLE zz(a int)"].iter().flat_map(|b| {
            ["COMMIT", "PREPARE TRANSACTION 'apart'; COMMIT PREPARED 'apart'"].iter().flat_map(move |l| ["one", "two"].map(|f| (*b, *l, f)))
        }) {
            let case = format!("{mine} // {theirs} ({from}) // {between} // {last}");
            run(&mut ctl, "CREATE ROLE y; CREATE ROLE z; ALTER DATABASE two OWNER TO z");
            let (mut a, mut b) = (srv.connect("one"), srv.connect(from));
            run(&mut a, "BEGIN");
            run(&mut a, mine);
            // (A DROP ROLE beside a reference to the role waits for it.)
            run(&mut b, "SET lock_timeout = '100ms'");
            let theirs = ask(&mut b, theirs);
            let mut said = String::new();
            for sql in std::iter::once(between).chain(last.split("; ")).filter(|s| !s.is_empty()) {
                let r = ask(&mut a, sql);
                // (PREPARE TRANSACTION refuses it, or it is committed.)
                if sql.starts_with("COMMIT PREPARED") && r.contains("ERR") && !r.contains("does not exist") {
                    failed.push(format!("{case}: prepared, then {r}"));
                }
                said += &format!("{r} ; ");
            }
            let broken = ask(&mut ctl, BROKEN);
            if broken != "0" {
                failed.push(format!("{case}: {broken} broken; theirs {theirs}, mine {said}"));
            }
            for sql in ["ROLLBACK", "ROLLBACK PREPARED 'apart'", "DROP TABLE IF EXISTS zz"] {
                let _ = ask(&mut a, sql);
            }
            drop((a, b));
            for sql in ["ALTER DATABASE one OWNER TO postgres", "ALTER DATABASE two OWNER TO postgres", "ALTER TABLESPACE sx RENAME TO s1", "ALTER TABLESPACE sx RENAME TO s2",
                "ALTER TABLESPACE s1 OWNER TO postgres", "REVOKE ALL ON DATABASE one FROM y", "REVOKE ALL ON PARAMETER log_statement FROM y", "REVOKE ALL ON PARAMETER log_statement FROM z", "DROP ROLE IF EXISTS x", "DROP ROLE IF EXISTS x", "DROP ROLE IF EXISTS y", "DROP ROLE IF EXISTS z"] {
                let _ = ask(&mut ctl, sql);
            }
        }
    }
    assert!(failed.is_empty(), "{} left broken:\n{}", failed.len(), failed.join("\n"));
    drop(ctl);
    engine.shutdown();
}

/// Two who each have an option from the owner may grant it to each other, straight or by way of a third. Once the owner has
/// taken it back from both with CASCADE, what has no way left to the owner is gone; what another granted who has it from the
/// owner stays. **Not as 18.6, on purpose**: there still_has counts the other's grant, so `bob=r*/car` and `car=r*/bob` stay
/// for good and both read on. (Its dumps load all the same: a ring without the owner can't be loaded into 18.6 either.)
#[test]
fn an_owners_revokes_leave_no_ring_of_grants() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = open(dir.path());
    let mut c = srv.connect("postgres");
    run(&mut c, "CREATE ROLE ann; CREATE ROLE bob; CREATE ROLE car; CREATE ROLE dan; CREATE ROLE eve; CREATE ROLE vow");
    const ACL: &str = "SELECT concat(relacl, (SELECT attacl FROM pg_attribute WHERE attrelid = c.oid AND attname = 'a')) FROM pg_class c WHERE relname = 'x'";
    for (what, cols, own) in [("SELECT", "", "ann=arwdDxtm/ann,"), ("SELECT (a)", " (a)", "")] {
        for (back, ring) in [(&[("car", "bob")][..], "bob=r*/car"), (&[("car", "vow"), ("vow", "bob")], "vow=r*/car,bob=r*/vow")] {
            run(&mut c, "CREATE TABLE x(a int, b int); ALTER TABLE x OWNER TO ann");
            for (by, to) in [("ann", "bob, car, dan"), ("bob", "car")].iter().chain(back).chain(&[("car", "dan")]) {
                run(&mut c, &format!("SET ROLE {by}; GRANT {what} ON x TO {to} WITH GRANT OPTION; RESET ROLE"));
            }
            run(&mut c, &format!("SET ROLE dan; GRANT {what} ON x TO eve; RESET ROLE; SET ROLE ann; REVOKE ALL{cols} ON x FROM bob CASCADE; RESET ROLE"));
            // (bob has it from car, who has it from ann.)
            assert_eq!(ask(&mut c, ACL), format!("{{{own}car=r*/ann,dan=r*/ann,car=r*/bob,{ring},dan=r*/car,eve=r/dan}}"));
            // (Without CASCADE it is refused: car's grants would go with it. 18.6 does it, and they stay by the ring.)
            assert!(ask(&mut c, &format!("SET ROLE ann; REVOKE ALL{cols} ON x FROM car")).contains("dependent privileges exist"));
            run(&mut c, &format!("SET ROLE ann; REVOKE ALL{cols} ON x FROM car CASCADE; RESET ROLE"));
            assert_eq!(ask(&mut c, ACL), format!("{{{own}dan=r*/ann,eve=r/dan}}"));
            for (who, may) in [("bob", false), ("car", false), ("vow", false), ("dan", true), ("eve", true)] {
                assert_eq!(!ask(&mut c, &format!("SET ROLE {who}; SELECT a FROM x")).contains("permission denied"), may, "{who}, {what}");
            }
            run(&mut c, "RESET ROLE; DROP TABLE x");
        }
    }
    drop(c);
    engine.shutdown();
}

/// Another database's sessions see a database's new owner and its rights in one step, and its owner under a role's new name.
/// (The owner came from the cluster's registry before the rights from the catalog; by a new name, it was the superuser.)
#[test]
fn a_databases_owner_and_rights_change_in_one_step() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = open(dir.path());
    let mut ctl = srv.connect("postgres");
    for sql in ["CREATE ROLE ann", "CREATE ROLE bob", "CREATE ROLE vow", "CREATE DATABASE owned OWNER ann", "CREATE DATABASE seen OWNER ann", "GRANT CREATE ON DATABASE owned TO vow"] {
        run(&mut ctl, sql);
    }
    let mut beside = srv.connect("seen");
    const SEEN: &str = "SELECT datname, datdba::regrole, datacl FROM pg_database WHERE datname IN ('owned', 'seen') ORDER BY 1";
    const MAY: &str = "SET ROLE ann; SELECT pg_has_role('pg_database_owner', 'USAGE')";
    let steps = [
        ("ALTER DATABASE owned OWNER TO bob", "owned|bob|{=Tc/bob,bob=CTc/bob,vow=C/bob}\n    seen|ann|NULL"),
        ("ALTER ROLE ann RENAME TO anna", "owned|bob|{=Tc/bob,bob=CTc/bob,vow=C/bob}\n    seen|anna|NULL"),
        ("ALTER DATABASE owned OWNER TO vow", "owned|vow|{=Tc/vow,vow=CTc/vow}\n    seen|anna|NULL"),
    ];
    let mut was = ask(&mut beside, SEEN);
    assert_eq!(was, "owned|ann|{=Tc/ann,ann=CTc/ann,vow=C/ann}\n    seen|ann|NULL");
    for (k, (sql, after)) in steps.iter().enumerate() {
        pg_engine::engine::hold_for_test(Some("shared catalogs of seen"));
        std::thread::scope(|s| {
            let h = s.spawn(|| run(&mut ctl, sql));
            let end = Instant::now() + Duration::from_secs(30);
            while pg_engine::engine::held_for_test() == 0 && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(1));
            }
            let (at, may) = (ask(&mut beside, SEEN), (k < 2).then(|| ask(&mut beside, MAY)));
            pg_engine::engine::hold_for_test(None);
            h.join().unwrap();
            assert_eq!(at, was, "while {sql} commits");
            assert!(may.is_none_or(|m| m == "t"), "seen is ann's while {sql} commits");
        });
        run(&mut beside, "RESET ROLE");
        was = ask(&mut beside, SEEN);
        assert_eq!(was, *after);
    }
    drop((ctl, beside));
    engine.shutdown();
}

/// tools/damaged-tables.sql lists what doesn't come from the owner, a ring once, and its statements end it, none of them with
/// an error: self grants and rings (left here by a membership that is gone), a column's right by the table's option, and a
/// foreign data wrapper's, which can't be given to who isn't a superuser.
#[test]
fn damaged_tables_lists_rights_without_a_basis_and_what_ends_them() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = open(dir.path());
    let mut c = srv.connect("postgres");
    for r in ["ann", "bob", "car", "dan", "vow", "grp"] {
        run(&mut c, &format!("CREATE ROLE {r}"));
    }
    run(&mut c, "GRANT grp TO bob; CREATE FOREIGN DATA WRAPPER w; CREATE TABLE x(a int, \"b c\" int); CREATE SCHEMA evil; CREATE FUNCTION evil.format(text, VARIADIC text[]) RETURNS text LANGUAGE sql AS 'SELECT NULL'; ALTER TABLE x OWNER TO ann");
    for (by, what, to) in [("ann", "SELECT, UPDATE", "bob, grp"), ("ann", "SELECT (\"b c\")", "bob, grp"), ("bob", "SELECT", "car, bob, dan"), ("bob", "UPDATE", "car"), ("bob", "SELECT (\"b c\")", "bob, dan"), ("dan", "SELECT", "car"), ("car", "SELECT, UPDATE", "vow")] {
        run(&mut c, &format!("SET ROLE {by}; GRANT {what} ON x TO {to} WITH GRANT OPTION; RESET ROLE"));
    }
    run(&mut c, "SET ROLE bob; GRANT SELECT (a) ON x TO dan; SET ROLE ann; REVOKE ALL ON x FROM bob; GRANT UPDATE ON x TO bob; RESET ROLE; GRANT USAGE ON FOREIGN DATA WRAPPER w TO bob, grp WITH GRANT OPTION; SET ROLE bob; GRANT USAGE ON FOREIGN DATA WRAPPER w TO car; RESET ROLE; REVOKE ALL ON FOREIGN DATA WRAPPER w FROM bob; REVOKE grp FROM bob; SET ROLE ann; REVOKE ALL ON x FROM grp; RESET ROLE; REVOKE ALL ON FOREIGN DATA WRAPPER w FROM grp; SET search_path = evil, public, pg_catalog");
    let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tools/damaged-tables.sql")).unwrap();
    let rights = script.split("\\if :{?rights}").next().unwrap();
    let mut listed = || -> Vec<String> {
        let r = c.simple_query(rights).unwrap();
        let rows = r.iter().flat_map(|e| match e {
            Event::Result { rows, .. } => rows.clone(),
            e => panic!("{e:?}"),
        });
        rows.filter_map(|r| r[3].clone()).collect()
    };
    let found = listed();
    let what: Vec<&str> = found.iter().map(|l| l.split(": ").next().unwrap()).collect();
    assert_eq!(what, [
        "SELECT on COLUMN public.x (\"b c\") for bob, dan, granted by bob",
        "SELECT on COLUMN public.x (a) for dan, granted by bob",
        "SELECT on TABLE public.x for bob, car, dan, granted by bob (with it go 2 more)",
        "UPDATE on TABLE public.x for car, granted by bob (with it go 1 more)",
        "USAGE on FOREIGN DATA WRAPPER w for car, granted by bob",
    ]);
    let ends: Vec<String> = found.iter().map(|l| l.split_once(": ").unwrap().1.to_string()).collect();
    let mut c2 = srv.connect("postgres");
    for sql in &ends {
        run(&mut c2, sql);
    }
    assert_eq!(listed(), Vec::<String>::new());
    assert_eq!(ask(&mut c2, "SELECT relacl, (SELECT count(attacl) FROM pg_attribute WHERE attrelid = c.oid) FROM pg_class c WHERE relname = 'x'"), "{ann=arwdDxtm/ann,bob=w/ann}|0", "bob keeps what the owner gave");
    // The rest of it (indexes made on an empty table: a build has only pg_catalog on its path): a function that finds another by the caller's search_path only is no error, nor a broken one, and the
    // indexes after it are looked at.
    run(&mut c2, "CREATE FUNCTION public.g(int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT $1 + 1'");
    for (f, body) in [("f", "g($1)"), ("bad", "$1")] {
        run(&mut c2, &format!("CREATE FUNCTION public.{f}(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS 'BEGIN RETURN {body}; END'"));
    }
    run(&mut c2, "CREATE TABLE z(a int, s int GENERATED ALWAYS AS (f(a)) STORED); CREATE INDEX z1 ON z(f(a)); CREATE UNIQUE INDEX z2 ON z(a) WHERE f(a) > 3; CREATE INDEX z0 ON z(bad(a)); INSERT INTO z SELECT generate_series(1, 50)");
    run(&mut c2, "CREATE OR REPLACE FUNCTION public.bad(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS 'BEGIN RETURN nope($1); END'");
    run(&mut c2, "VACUUM z");
    let whole: Vec<&str> = script.lines().filter(|l| !l.trim_start().starts_with('\\')).collect();
    let said: Vec<String> = c2.simple_query(&whole.join("\n")).unwrap().into_iter().filter_map(|e| match e {
        Event::Error(f) | Event::Notice(f) => Some(f.message),
        Event::Result { .. } => None,
    }).collect();
    assert_eq!(said, ["entries: public.z0 of public.z: function nope(integer) does not exist"]);
    drop((c, c2));
    engine.shutdown();
}

/// Rights on an object beside a change of who may grant them: whichever session commits last, whatever its transaction did
/// in between, each right left comes from the owner, through whomever, and the new owner's REVOKE takes all.
/// A new owner and the old one's GRANT or REVOKE go together, a database's and a tablespace's too, from another database.
/// (They kept the old owner as grantor, or one who had just lost the option; two REVOKEs left two who each had it from the other.)
#[test]
fn rights_have_a_grantor_who_may_grant_them() {
    const KINDS: &[(&str, &str, &str)] = &[
        ("CREATE SCHEMA x", "SCHEMA x", "USAGE"),
        ("CREATE FUNCTION x() RETURNS int LANGUAGE sql AS 'SELECT 1'", "FUNCTION x()", "EXECUTE"),
        ("CREATE TYPE x AS ENUM ('a')", "TYPE x", "USAGE"),
        ("CREATE DOMAIN x AS int", "TYPE x", "USAGE"),
        ("CREATE SERVER x FOREIGN DATA WRAPPER w", "FOREIGN SERVER x", "USAGE"),
        ("CREATE TABLE x(a int)", "TABLE x", "SELECT"),
        ("CREATE DATABASE x OWNER ann", "DATABASE x", "CREATE"),
        ("CREATE TABLESPACE x LOCATION ''", "TABLESPACE x", "CREATE"),
    ];
    const LEFT: &str = "WITH RECURSIVE o(id, owner, acl) AS (SELECT 1, nspowner, nspacl FROM pg_namespace WHERE nspname = 'x' UNION ALL SELECT 2, proowner, proacl FROM pg_proc WHERE proname = 'x'
          UNION ALL SELECT 3, typowner, typacl FROM pg_type WHERE typname = 'x' UNION ALL SELECT 4, srvowner, srvacl FROM pg_foreign_server UNION ALL SELECT 5, relowner, relacl FROM pg_class WHERE relname = 'x'
          UNION ALL SELECT 6, datdba, datacl FROM pg_database WHERE datname = 'x' UNION ALL SELECT 7, spcowner, spcacl FROM pg_tablespace WHERE spcname = 'x'),
        a AS (SELECT id, owner, a.* FROM o, aclexplode(acl) a),
        based(id, priv, who) AS (SELECT id, privilege_type, owner FROM a UNION SELECT a.id, priv, grantee FROM based b JOIN a ON a.id = b.id AND privilege_type = priv AND grantor = who AND is_grantable)
        SELECT count(*) FROM a WHERE ";
    let loose = format!("{LEFT} NOT EXISTS (SELECT FROM based b WHERE b.id = a.id AND priv = privilege_type AND who = grantor)");
    let others = format!("{LEFT} grantee IN (0, 'ann'::regrole, 'vow'::regrole) AND owner = 'bob'::regrole");
    let everybodys = format!("{LEFT} (grantee = 0 OR grantor <> owner) AND owner IN ('ann'::regrole, 'bob'::regrole)");
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = open(dir.path());
    let mut ctl = srv.connect("postgres");
    // (CREATE DATABASE isn't one of several. With OWNER, no catalog here has its owner until one sets it.)
    let each = |c: &mut PgClient, all: &str| all.split("; ").for_each(|sql| run(c, sql));
    each(&mut ctl, "CREATE ROLE ann; CREATE ROLE bob; CREATE ROLE vow; CREATE ROLE car; CREATE ROLE dan; CREATE FOREIGN DATA WRAPPER w; GRANT CREATE ON SCHEMA public TO ann, bob, vow, dan; CREATE DATABASE two; SET allow_in_place_tablespaces = on");
    let mut failed = Vec::new();
    for (made, name, right) in KINDS {
        let alter = name.trim_start_matches("FOREIGN ");
        let own = format!("ALTER {alter} OWNER TO");
        // (What one does, and what the other does as a role.)
        let pairs = [
            (format!("{own} bob"), format!("SET ROLE ann; GRANT {right} ON {name} TO vow")),
            (format!("{own} bob"), format!("SET ROLE ann; REVOKE ALL ON {name} FROM PUBLIC, vow")),
            (format!("REVOKE GRANT OPTION FOR {right} ON {name} FROM vow"), format!("SET ROLE vow; GRANT {right} ON {name} TO bob")),
            // (The option goes and the owner changes, or changes twice, in one transaction.)
            (format!("REVOKE ALL ON {name} FROM vow CASCADE; {own} dan"), format!("SET ROLE vow; GRANT {right} ON {name} TO car")),
            (format!("{own} dan; REVOKE ALL ON {name} FROM vow CASCADE"), format!("SET ROLE vow; GRANT {right} ON {name} TO car WITH GRANT OPTION")),
            (format!("{own} vow; {own} dan"), format!("SET ROLE vow; GRANT {right} ON {name} TO car")),
            // (Each of the two has the option from the other too.)
            (format!("SET ROLE ann; REVOKE ALL ON {name} FROM vow CASCADE"), format!("SET ROLE ann; REVOKE ALL ON {name} FROM bob CASCADE")),
        ];
        for (one, other) in &pairs {
            for first in [true, false] {
                for between in ["", "SELECT 1", "CREATE TABLE zz(a int)", "COMMIT PREPARED 'r'"] {
                    each(&mut ctl, &format!("{made}; {own} ann; GRANT {right} ON {name} TO vow WITH GRANT OPTION"));
                    if other.ends_with("bob CASCADE") {
                        each(&mut ctl, &format!("GRANT {right} ON {name} TO bob WITH GRANT OPTION; SET ROLE vow; GRANT {right} ON {name} TO bob WITH GRANT OPTION; SET ROLE bob; GRANT {right} ON {name} TO vow WITH GRANT OPTION; RESET ROLE"));
                    }
                    let shared = name.starts_with("DATABASE") || name.starts_with("TABLESPACE");
                    let (mut a, mut b) = (srv.connect("postgres"), srv.connect(if shared && between != "SELECT 1" { "two" } else { "postgres" }));
                    let (held, beside) = if first { (one, other) } else { (other, one) };
                    run(&mut a, "BEGIN");
                    for sql in held.split("; ") {
                        run(&mut a, sql);
                    }
                    let prepared = between.starts_with("COMMIT");
                    if prepared {
                        run(&mut a, "PREPARE TRANSACTION 'r'");
                    }
                    run(&mut b, "SET lock_timeout = '100ms'");
                    let mut said: Vec<String> = beside.split("; ").map(|sql| ask(&mut b, sql)).collect();
                    said.extend([between, "COMMIT"].iter().filter(|s| !s.is_empty()).map(|sql| ask(&mut a, sql)));
                    let _ = ask(&mut a, "ROLLBACK PREPARED 'r'");
                    // (A table's owner changes under its lock.)
                    let refused = said.iter().any(|r| r.contains("ERR"));
                    if refused && one.contains("OWNER TO bob") && !name.starts_with("TABLE") {
                        failed.push(format!("{held} // {beside} // {between}: not both: {said:?}"));
                    }
                    let left = ask(&mut ctl, &loose);
                    let bob = one.contains("OWNER TO bob") && !ask(&mut ctl, &format!("SET ROLE bob; REVOKE ALL ON {name} FROM PUBLIC, ann, vow; RESET ROLE")).contains("ERR");
                    let rest = ask(&mut ctl, &others);
                    if left != "0" || bob && rest != "0" {
                        failed.push(format!("{held} // {beside} // {between}: {left} without a grantor who may, {rest} after bob's REVOKE; {said:?}"));
                    }
                    drop((a, b));
                    each(&mut ctl, &format!("DROP {alter}; DROP TABLE IF EXISTS zz"));
                }
            }
        }
    }
    // An object nobody has granted anything on yet: what everybody has by default is revoked by one of them.
    for (made, name, right) in KINDS.iter().filter(|k| k.1.starts_with("FUNCTION") || k.1.starts_with("TYPE")) {
        let grant = format!("GRANT {right} ON {name} TO vow");
        for held in [format!("ALTER {name} OWNER TO bob; {grant}"), format!("ALTER {name} OWNER TO bob"), grant.clone()] {
            for (first, second) in [(held.as_str(), "REVOKE ALL ON {} FROM PUBLIC"), ("REVOKE ALL ON {} FROM PUBLIC", held.as_str())] {
                run(&mut ctl, &format!("{made}; ALTER {name} OWNER TO ann"));
                let (mut a, mut b) = (srv.connect("postgres"), srv.connect("postgres"));
                run(&mut a, "BEGIN");
                run(&mut a, &first.replace("{}", name));
                run(&mut b, "SET lock_timeout = '100ms'");
                let said = [ask(&mut b, &second.replace("{}", name)), ask(&mut a, "SELECT 1"), ask(&mut a, "COMMIT")];
                let public = ask(&mut ctl, &everybodys);
                let refused = said.iter().any(|r| r.contains("ERR"));
                if !refused && public != "0" {
                    failed.push(format!("{first} // {second} of {name}: {public} of everybody's rights, or the old owner's, are left; {said:?}"));
                }
                drop((a, b));
                run(&mut ctl, &format!("DROP {name}"));
            }
        }
    }
    assert!(failed.is_empty(), "{} left broken:\n{}", failed.len(), failed.join("\n"));
    drop(ctl);
    engine.shutdown();
}

/// What refers to a role in a prepared transaction keeps it from being dropped, after a restart too.
/// (One prepared by a build without locks on roles, whose role is gone: `SharedCatalog::merged`'s test.)
#[test]
fn a_prepared_reference_to_a_role_keeps_it_over_a_restart() {
    const REFS: &[&str] = &[
        "ALTER DATABASE one OWNER TO y",
        "ALTER TABLESPACE s1 OWNER TO y",
        "GRANT y TO z",
        "GRANT z TO y",
        "ALTER ROLE y SET work_mem = '1MB'",
        "GRANT CREATE ON DATABASE two TO y",
        "GRANT SET ON PARAMETER log_statement TO y",
    ];
    let dir = tempfile::tempdir().unwrap();
    for (i, sql) in REFS.iter().enumerate() {
        let (engine, srv) = open(dir.path());
        let mut c = srv.connect("postgres");
        if i == 0 {
            for sql in ["SET allow_in_place_tablespaces = on", "CREATE TABLESPACE s1 LOCATION ''", "CREATE DATABASE one", "CREATE DATABASE two", "CREATE ROLE z"] {
                run(&mut c, sql);
            }
        }
        run(&mut c, "CREATE ROLE y; SET lock_timeout = '100ms'");
        run(&mut c, "BEGIN");
        run(&mut c, sql);
        run(&mut c, "PREPARE TRANSACTION 'p'");
        let before = ask(&mut c, "DROP ROLE y");
        drop(c);
        engine.shutdown();
        drop((engine, srv));
        let (engine, srv) = open(dir.path());
        let mut c = srv.connect("postgres");
        run(&mut c, "SET lock_timeout = '100ms'");
        let after = ask(&mut c, "DROP ROLE y");
        assert!([before, after].iter().all(|r| r.contains("lock timeout")), "{sql}");
        run(&mut c, "COMMIT PREPARED 'p'");
        run(&mut c, "ALTER DATABASE one OWNER TO postgres; ALTER TABLESPACE s1 OWNER TO postgres; REVOKE ALL ON DATABASE two FROM y; REVOKE ALL ON PARAMETER log_statement FROM y; DROP ROLE y");
        drop(c);
        engine.shutdown();
    }
}

/// What another session commits while CREATE EXTENSION, or ALTER EXTENSION ... UPDATE, runs isn't the extension's, and what
/// the script makes is. (The transaction's catalog takes in others' commits, and all that came was a member: DROP EXTENSION
/// dropped other sessions' tables with their rows.) An event trigger holds a statement of the script on an advisory lock;
/// what it makes there is the extension's, as in PostgreSQL. Then tools/extension-members.sql: it finds what an earlier build
/// recorded, and its statements let it go.
#[test]
fn an_extension_has_only_what_its_script_made() {
    const MEMBERS: &str = "SELECT count(*) FROM pg_depend WHERE refclassid = 'pg_extension'::regclass AND deptype = 'e' AND refobjid = (SELECT oid FROM pg_extension WHERE extname = 'hstore')";
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = open(dir.path());
    let mut c = srv.connect("postgres");
    run(&mut c, "CREATE EXTENSION hstore VERSION '1.4'");
    let old = ask(&mut c, MEMBERS);
    run(&mut c, "ALTER EXTENSION hstore UPDATE");
    let new = ask(&mut c, MEMBERS);
    assert_ne!(old, new, "an update's own objects are members");
    run(&mut c, "DROP EXTENSION hstore; CREATE SCHEMA s; CREATE FUNCTION s.hold() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN
         IF current_setting('x.hold', true) = tg_tag THEN PERFORM set_config('x.hold', '', false); PERFORM pg_advisory_lock(375); EXECUTE format('CREATE TABLE s.%I()', current_setting('x.inside')); END IF; END $$;
         CREATE EVENT TRIGGER hold ON ddl_command_start EXECUTE FUNCTION s.hold()");
    let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tools/extension-members.sql")).unwrap();
    let script = script.lines().filter(|l| !l.trim_start().starts_with('\\')).collect::<Vec<_>>().join("\n");
    let listed = |c: &mut PgClient, all: &str| ask(c, &script.replace(":all", all));
    let runs = [
        ("CREATE EXTENSION hstore", "CREATE CAST", "one", new.trim()),
        ("DROP EXTENSION hstore; CREATE EXTENSION hstore VERSION '1.4'", "", "", old.trim()),
        ("ALTER EXTENSION hstore UPDATE", "CREATE FUNCTION", "two", new.trim()),
    ];
    for (sql, tag, inside, members) in runs {
        run(&mut c, "SELECT pg_advisory_lock(375)");
        let mut b = srv.connect("postgres");
        run(&mut b, &format!("SET x.hold = '{tag}'; SET x.inside = '{inside}'"));
        let other = std::thread::spawn(move || ask(&mut b, sql));
        if !tag.is_empty() {
            let t0 = Instant::now();
            while ask(&mut c, "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted") != "1" {
                assert!(t0.elapsed() < Duration::from_secs(60) && !other.is_finished(), "{sql} didn't wait");
                std::thread::sleep(Duration::from_millis(20));
            }
            for made in ["TABLE s.t$(a serial PRIMARY KEY)", "FUNCTION s.f$() RETURNS int LANGUAGE sql AS 'SELECT 1'", "TYPE s.e$ AS ENUM ('a')", "VIEW public.v$ AS SELECT 1 a", "SCHEMA sch$", "TABLE public.t$(a int)"] {
                run(&mut c, &format!("CREATE {}", made.replace('$', inside)));
            }
            run(&mut c, &format!("INSERT INTO s.t{inside} DEFAULT VALUES; INSERT INTO public.t{inside} VALUES (1)"));
        }
        run(&mut c, "SELECT pg_advisory_unlock(375)");
        assert_eq!(other.join().unwrap(), "", "{sql}");
        let all = members.parse::<u32>().unwrap() + u32::from(!tag.is_empty());
        assert_eq!(ask(&mut c, MEMBERS), all.to_string(), "{sql}: the script's own, and what the trigger made in it");
        if !tag.is_empty() {
            assert_eq!(listed(&mut c, "0"), format!("hstore|TABLE s.{inside}|ALTER EXTENSION hstore DROP TABLE s.{inside};"));
        }
    }
    // As an earlier build left it.
    for o in ["TABLE s.tone", "SEQUENCE s.tone_a_seq", "FUNCTION s.fone()", "TYPE s.eone", "VIEW v_one", "TABLE public.tone", "SCHEMA schone"] {
        run(&mut c, &format!("ALTER EXTENSION hstore ADD {}", o.replace("v_one", "public.vone")));
    }
    let found = listed(&mut c, "0");
    let ends: Vec<&str> = found.lines().map(|l| l.rsplit('|').next().unwrap()).collect();
    assert_eq!(ends.len(), 7, "all but the view, which is where the extension's could be: {found}");
    assert!(listed(&mut c, "1").contains("VIEW public.vone"));
    for sql in ends {
        run(&mut c, sql);
    }
    assert_eq!(listed(&mut c, "0"), "");
    // Another role's is listed wherever it is; the extension's own never.
    run(&mut c, "ALTER EXTENSION hstore DROP VIEW public.vone; CREATE ROLE other; ALTER VIEW public.vone OWNER TO other; ALTER EXTENSION hstore ADD VIEW public.vone");
    assert_eq!(listed(&mut c, "0"), "hstore|VIEW public.vone|ALTER EXTENSION hstore DROP VIEW public.vone;");
    run(&mut c, "ALTER EXTENSION hstore DROP VIEW public.vone; ALTER VIEW public.vone OWNER TO postgres; DROP EXTENSION hstore");
    assert_eq!(ask(&mut c, "SELECT (SELECT count(*) FROM s.tone), (SELECT count(*) FROM s.ttwo), (SELECT count(*) FROM tone), (SELECT a FROM vone), s.fone(), 'a'::s.eone, (SELECT count(*) FROM s.two)"), "1|1|1|1|1|a|0");
    drop(c);
    engine.shutdown();
}

/// A session's temporary objects go without the extension they are members of (PERFORM_DELETION_SKIP_EXTENSIONS): at its end,
/// and by DISCARD. (What a killed server left: tests/temp_objects.rs. A temporary table's row type took the extension along,
/// and that the columns of its types in everybody's tables, without a word.) ON COMMIT DROP does take it, as in PostgreSQL.
#[test]
fn a_sessions_end_leaves_the_extension_its_temporary_objects_are_in() {
    const LEFT: &str = "SELECT (SELECT count(*) FROM pg_class WHERE relname = 'tt') + (SELECT count(*) FROM pg_type WHERE typname IN ('tt', '_tt')) + (SELECT count(*) FROM pg_proc WHERE proname = 'tt')";
    const KEPT: &str = "SELECT (SELECT count(*) FROM pg_extension WHERE extname = 'hstore'), (SELECT string_agg(attname, ',' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'keep'::regclass AND attnum > 0 AND NOT attisdropped), (SELECT count(*) FROM keep k WHERE k::text LIKE '(1,%1%')";
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = open(dir.path());
    let mut c = srv.connect("postgres");
    let fresh = |c: &mut PgClient| run(c, "DROP TABLE IF EXISTS keep; DROP EXTENSION IF EXISTS hstore CASCADE; CREATE EXTENSION hstore; CREATE TABLE keep(a int, h hstore); INSERT INTO keep VALUES (1, 'x=>1')");
    let objects = [
        ("CREATE TEMP TABLE tt(a int)", "TYPE pg_temp.tt"),
        ("CREATE TEMP TABLE tt(a int)", "TABLE pg_temp.tt"),
        ("CREATE TEMP VIEW tt AS SELECT 1 a", "TYPE pg_temp.tt"),
        ("CREATE TEMP VIEW tt AS SELECT 1 a", "VIEW pg_temp.tt"),
        ("CREATE TEMP SEQUENCE tt", "SEQUENCE pg_temp.tt"),
        ("CREATE TYPE pg_temp.tt AS ENUM ('a')", "TYPE pg_temp.tt"),
        ("CREATE FUNCTION pg_temp.tt() RETURNS int LANGUAGE sql AS 'SELECT 1'", "FUNCTION pg_temp.tt()"),
    ];
    for (make, member) in objects {
        for end in ["DISCARD TEMP", "DISCARD ALL", ""] {
            fresh(&mut c);
            let mut b = srv.connect("postgres");
            let pid = ask(&mut b, "SELECT pg_backend_pid()");
            run(&mut b, &format!("{make}; ALTER EXTENSION hstore ADD {member}"));
            // (What isn't temporary still needs its extension while one of these is there.)
            assert!(ask(&mut b, "DROP FUNCTION akeys(hstore) CASCADE").contains("ERR 2BP01"));
            if !end.is_empty() {
                assert_eq!(ask(&mut b, end), "", "{end}, {member}");
            }
            drop(b);
            let t0 = Instant::now();
            // (Until it has gone, whatever it made: the next DROP EXTENSION beside its removal of a member would fail.)
            while ask(&mut c, &format!("SELECT count(*) FROM pg_stat_activity WHERE pid = {pid}")) != "0" {
                assert!(t0.elapsed() < Duration::from_secs(30), "{end}, {member}: still there");
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(ask(&mut c, LEFT), "0", "{end}, {member}: left behind");
            assert_eq!(ask(&mut c, KEPT), "1|a,h|1", "{end}, {member}");
        }
    }
    fresh(&mut c);
    run(&mut c, "BEGIN; CREATE TEMP TABLE tt(a int) ON COMMIT DROP; ALTER EXTENSION hstore ADD TYPE pg_temp.tt; COMMIT");
    assert_eq!(ask(&mut c, KEPT), "0|a|0", "ON COMMIT DROP");
    drop(c);
    engine.shutdown();
}

/// The server's own drops of temporary objects aren't commands (`ddl::temp`): at a session's end, by DISCARD and ON COMMIT DROP every
/// kind goes, whatever an event trigger says, from a read-only transaction too, and as a step of the transaction it is in.
/// (They were DROP commands: a trigger that refused kept them there after the session, or failed the COMMIT of a transaction with
/// an ON COMMIT DROP table; kinds without such a command there stayed, and DISCARD TEMP committed what was before it in its string.)
#[test]
fn temporary_objects_go_whatever_their_kind_and_whatever_event_triggers_say() {
    const LEFT: &str = "SELECT string_agg(pg_describe_object(d.classid, d.objid, 0), ', ' ORDER BY d.objid) FROM pg_depend d WHERE d.refclassid = 'pg_namespace'::regclass AND d.refobjid::regnamespace::text LIKE 'pg_temp%'";
    const KINDS: &[&str] = &[
        "CREATE TEMP TABLE x(a serial PRIMARY KEY, b text)",
        "CREATE TEMP TABLE x(a int) PARTITION BY LIST (a); CREATE TEMP TABLE x1 PARTITION OF x DEFAULT; CREATE INDEX ON x(a)",
        "CREATE TEMP TABLE x(a int GENERATED ALWAYS AS IDENTITY); CREATE TEMP VIEW v AS SELECT * FROM x; CREATE FUNCTION pg_temp.f(x) RETURNS int LANGUAGE sql AS 'SELECT 1'",
        "CREATE TEMP SEQUENCE x; CREATE PROCEDURE pg_temp.p() LANGUAGE sql AS 'SELECT 1'; CREATE AGGREGATE pg_temp.a(int) (sfunc = int4pl, stype = int)",
        "CREATE TYPE pg_temp.e AS ENUM ('a'); CREATE DOMAIN pg_temp.x AS pg_temp.e; CREATE DOMAIN pg_temp.x1 AS pg_temp.x; CREATE TYPE pg_temp.c AS (a pg_temp.x1)",
        "CREATE TYPE pg_temp.x AS RANGE (subtype = int)",
        "CREATE TYPE pg_temp.x",
        "CREATE TYPE pg_temp.x; CREATE FUNCTION pg_temp.xi(cstring) RETURNS pg_temp.x LANGUAGE internal STRICT IMMUTABLE AS 'int4in'; CREATE FUNCTION pg_temp.xo(pg_temp.x) RETURNS cstring LANGUAGE internal STRICT IMMUTABLE AS 'int4out'; CREATE TYPE pg_temp.x (input = pg_temp.xi, output = pg_temp.xo, like = int4)",
        "CREATE OPERATOR pg_temp.### (function = int4pl, leftarg = int, rightarg = int)",
        "CREATE OPERATOR CLASS pg_temp.x FOR TYPE int USING btree AS FUNCTION 1 btint4cmp(int, int); CREATE OPERATOR FAMILY pg_temp.y USING btree",
        "CREATE COLLATION pg_temp.x FROM \"C\"; CREATE CONVERSION pg_temp.x FOR 'LATIN1' TO 'UTF8' FROM iso8859_1_to_utf8; CREATE STATISTICS pg_temp.x ON a, b FROM perm",
        "CREATE TEXT SEARCH DICTIONARY pg_temp.x (template = simple); CREATE TEXT SEARCH CONFIGURATION pg_temp.x (copy = pg_catalog.simple); CREATE TEXT SEARCH TEMPLATE pg_temp.x (lexize = dsimple_lexize); CREATE TEXT SEARCH PARSER pg_temp.x (start = prsd_start, gettoken = prsd_nexttoken, end = prsd_end, lextypes = prsd_lextype)",
        "CREATE TYPE pg_temp.x AS ENUM ('a'); CREATE TABLE permc(a int, b pg_temp.x)",
    ];
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = open(dir.path());
    let mut c = srv.connect("postgres");
    run(&mut c, "CREATE TABLE perm(a int, b int); CREATE FUNCTION refuse() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN IF tg_tag LIKE 'DROP%' THEN RAISE EXCEPTION 'refused'; END IF; END $$");
    let ended = |c: &mut PgClient, pid: &str| {
        let t0 = Instant::now();
        while ask(c, &format!("SELECT count(*) FROM pg_stat_activity WHERE pid = {pid}")) != "0" {
            assert!(t0.elapsed() < Duration::from_secs(30), "session {pid} is still there");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    for event in ["", "sql_drop", "ddl_command_start", "ddl_command_end"] {
        for make in KINDS {
            for end in ["DISCARD TEMP", "DISCARD ALL", "SET default_transaction_read_only = on", ""] {
                let mut b = srv.connect("postgres");
                let pid = ask(&mut b, "SELECT pg_backend_pid()");
                run(&mut b, make);
                if !event.is_empty() {
                    run(&mut c, &format!("CREATE EVENT TRIGGER refuses ON {event} EXECUTE FUNCTION refuse()"));
                }
                if !end.is_empty() {
                    assert_eq!(ask(&mut b, end), "", "{end}, {event}: {make}");
                }
                if end.starts_with("DISCARD") {
                    assert_eq!(ask(&mut c, LEFT), "NULL", "{end}, {event}: {make}");
                }
                drop(b);
                ended(&mut c, &pid);
                assert_eq!(ask(&mut c, LEFT), "NULL", "the session's end after {end:?}, {event}: {make}");
                assert_eq!(ask(&mut c, "SELECT count(*) FROM pg_attribute WHERE attrelid = to_regclass('permc') AND attnum > 0 AND NOT attisdropped"), if make.contains("permc") { "1" } else { "0" });
                run(&mut c, "SET event_triggers = off; DROP EVENT TRIGGER IF EXISTS refuses; DROP TABLE IF EXISTS permc; RESET event_triggers");
            }
        }
    }
    // A step of its transaction, which goes on; and what the trigger says of ON COMMIT DROP doesn't matter.
    run(&mut c, "CREATE EVENT TRIGGER refuses ON sql_drop EXECUTE FUNCTION refuse()");
    let mut b = srv.connect("postgres");
    run(&mut b, "BEGIN; CREATE TEMP TABLE x(a int) ON COMMIT DROP; INSERT INTO perm VALUES (1, 1); COMMIT");
    assert_eq!(ask(&mut b, "SELECT (SELECT count(*) FROM perm), to_regclass('pg_temp.x')"), "1|NULL");
    for sql in ["CREATE TEMP TABLE x(a int)", "BEGIN; DISCARD TEMP; ROLLBACK", "BEGIN READ ONLY; SAVEPOINT s; DISCARD TEMP; ROLLBACK TO s; COMMIT", "INSERT INTO x VALUES (1)"] {
        run(&mut b, sql);
    }
    assert_eq!(ask(&mut b, "INSERT INTO perm VALUES (2, 2); DISCARD TEMP; SELECT 1 / 0"), "ERR 22012 division by zero");
    assert_eq!(ask(&mut b, "SELECT (SELECT count(*) FROM perm), (SELECT count(*) FROM x)"), "1|1", "the whole string is undone");
    run(&mut b, "BEGIN READ ONLY; DISCARD TEMP; COMMIT");
    assert_eq!(ask(&mut b, "SELECT to_regclass('pg_temp.x')"), "NULL");
    // (A read-only transaction still is one afterwards.)
    assert!(ask(&mut b, "BEGIN READ ONLY; DISCARD TEMP; INSERT INTO perm VALUES (3, 3)").contains("ERR 25006"));
    drop((b, c));
    engine.shutdown();
}

/// A session's end waits for whoever has a lock on what depends on its temporary objects, as long as it takes: its settings, a
/// cancel and pg_terminate_backend don't end that. (It gave up, and the slot's next session read the rows.) The server's end does.
#[test]
fn a_sessions_end_is_not_stopped_while_it_waits() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = open(dir.path());
    let mut c = srv.connect("postgres");
    let there = |c: &mut PgClient, pid: &str| ask(c, &format!("SELECT (SELECT count(*) FROM pg_stat_activity WHERE pid = {pid}), (SELECT count(*) FROM pg_class WHERE relname = 'secret')"));
    let begin = |c: &mut PgClient| {
        run(c, "DROP TABLE IF EXISTS shop");
        let mut b = srv.connect("postgres");
        run(&mut b, "CREATE TEMP TABLE secret(s text); INSERT INTO secret VALUES ('row'); CREATE TYPE pg_temp.e AS ENUM ('a'); CREATE TABLE shop(a int, b pg_temp.e); INSERT INTO shop VALUES (1, 'a')");
        run(&mut b, "SET lock_timeout = 1; SET default_transaction_read_only = on");
        b
    };
    let mut b = begin(&mut c);
    let pid = ask(&mut b, "SELECT pg_backend_pid()");
    let mut reader = srv.connect("postgres");
    run(&mut reader, "BEGIN; SELECT a FROM shop");
    drop(b);
    for how in ["cancel", "terminate", "cancel", "terminate"] {
        std::thread::sleep(Duration::from_millis(300));
        run(&mut c, &format!("SELECT pg_{how}_backend({pid})"));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(there(&mut c, &pid), "1|1", "{how}");
    }
    // (Logins don't wait for it, and find nothing.)
    let t0 = Instant::now();
    for _ in 0..20 {
        assert!(ask(&mut srv.connect("postgres"), "SELECT * FROM secret").contains("ERR 42P01"));
    }
    assert!(t0.elapsed() < Duration::from_secs(4), "20 logins took {:?}", t0.elapsed());
    run(&mut reader, "COMMIT");
    let t0 = Instant::now();
    while there(&mut c, &pid) != "0|0" {
        assert!(t0.elapsed() < Duration::from_secs(30), "{}", there(&mut c, &pid));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(ask(&mut c, "SELECT * FROM shop"), "1", "its row, without the column");
    // A prepared transaction has the lock as the server stops.
    let b = begin(&mut c);
    run(&mut reader, "BEGIN; SELECT a FROM shop");
    run(&mut reader, "PREPARE TRANSACTION 'reader'");
    drop(b);
    std::thread::sleep(Duration::from_millis(500));
    drop((c, reader));
    let t0 = Instant::now();
    engine.shutdown();
    assert!(t0.elapsed() < Duration::from_secs(20), "the server took {:?} to stop", t0.elapsed());
}

/// DISCARD TEMP's transaction can't be prepared once a temporary relation went (it would have the session's schema until it ends),
/// and a COMMIT holds or closes its cursors before its ON COMMIT tables go.
#[test]
fn commit_and_prepare_beside_temporary_tables() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, srv) = open(dir.path());
    let mut c = srv.connect("postgres");
    for make in ["TABLE x(a int)", "VIEW x AS SELECT 1 a", "SEQUENCE x"] {
        run(&mut c, &format!("CREATE TEMP {make}"));
        run(&mut c, "BEGIN; DISCARD TEMP");
        assert!(ask(&mut c, "PREPARE TRANSACTION 'p'").contains("ERR 0A000 cannot PREPARE a transaction that has operated on temporary objects"), "{make}");
        run(&mut c, "DISCARD TEMP");
    }
    run(&mut c, "CREATE TABLE kept(a int)");
    run(&mut c, "BEGIN; CREATE TEMP TABLE od(a int) ON COMMIT DROP; INSERT INTO od VALUES (1), (2), (3); INSERT INTO kept VALUES (1); DECLARE p CURSOR FOR SELECT * FROM od; DECLARE h CURSOR WITH HOLD FOR SELECT * FROM od");
    run(&mut c, "FETCH 1 FROM p");
    run(&mut c, "FETCH 1 FROM h");
    run(&mut c, "COMMIT");
    assert_eq!(ask(&mut c, "FETCH ALL FROM h").replace("\n    ", ","), "2,3");
    run(&mut c, "CLOSE h; CREATE TEMP TABLE dl(a int) ON COMMIT DELETE ROWS");
    run(&mut c, "BEGIN; INSERT INTO dl VALUES (1), (2); INSERT INTO kept VALUES (2); DECLARE p CURSOR FOR SELECT * FROM dl");
    run(&mut c, "FETCH 1 FROM p");
    run(&mut c, "COMMIT");
    assert_eq!(ask(&mut c, "SELECT (SELECT count(*) FROM kept), (SELECT count(*) FROM dl), to_regclass('pg_temp.od')"), "2|0|NULL");
    drop(c);
    engine.shutdown();
}

/// Two sessions change a table of the same name, each its own in a schema of its own, with a definition of every kind over it: neither
/// changes anything of the other's. (A rule that had the word was stored anew by any rename: 40001 for the other.)
#[test]
fn changes_of_tables_that_share_only_a_name_go_together() {
    let dir = tempfile::tempdir().unwrap();
    let (_engine, srv) = open(dir.path());
    let mut both = [srv.connect("postgres"), srv.connect("postgres")];
    for (c, s) in both.iter_mut().zip(["one", "two"]) {
        for sql in [
            &format!("create schema {s}") as &str,
            &format!("set search_path = {s}"),
            "create table t(a int primary key, b text default length('t')::text, check (a > 0)); create table u(a int); create table p(a int)",
            "create view v as select a, b from t",
            "alter view v alter a set default length('t')",
            "create rule r as on delete to u do also delete from t where a = old.a",
            "create policy p on p using (exists (select from t where t.a = p.a))",
            "create statistics st on (a + 1), (b || 't') from t",
            "create domain d as text default 't' check (value <> 't')",
            "create index on t ((b || 't')) where a > 1",
            "create function f() returns bigint begin atomic select count(*) from t; end",
            "create function tg() returns trigger language plpgsql as 'begin return new; end'",
            "create trigger tr before insert on t for each row when (new.b <> 't') execute function tg()",
        ] {
            run(c, sql);
        }
    }
    for change in [
        ["alter table t rename to t9", "alter table t9 rename to t"],
        ["alter table t rename a to a9", "alter table t rename a9 to a"],
        ["alter function f() rename to t", "alter function t() rename to f"],
        ["create rule r2 as on insert to u do also nothing", "drop rule r2 on u"],
    ] {
        for sql in change {
            for c in &mut both {
                run(c, "begin");
                run(c, sql);
            }
            for c in &mut both {
                run(c, "commit");
            }
        }
    }
    for c in &mut both {
        run(c, "insert into t values (1, 'x'); insert into u values (1); delete from u");
        run(c, "do $$ begin if exists (select from t) then raise 'the rule left the row'; end if; end $$");
    }
}

/// While ALTER TABLE .. DETACH PARTITION .. CONCURRENTLY waits for an old reader, statements read a catalog without the partition, made
/// for them. Each one made was of a new version: a command that looks again until the catalog stands still never ended where sessions
/// had begun over different catalogs. DROP did that by calling itself, until the thread's stack was full and the server gone.
#[test]
fn ddl_beside_a_pending_detach_ends() {
    let dir = tempfile::tempdir().unwrap();
    let (_engine, srv) = open(dir.path());
    let mut ctl = srv.connect("postgres");
    run(&mut ctl, "CREATE TABLE pd (k int) PARTITION BY LIST (k); CREATE TABLE pd1 PARTITION OF pd FOR VALUES IN (1); CREATE TABLE pd2 PARTITION OF pd FOR VALUES IN (2)");
    let mut reader = srv.connect("postgres");
    run(&mut reader, "BEGIN; SELECT * FROM pd");
    let mut detaches = srv.connect("postgres");
    let detach = std::thread::spawn(move || ask(&mut detaches, "ALTER TABLE pd DETACH PARTITION pd1 CONCURRENTLY"));
    let begun = Instant::now();
    while ask(&mut ctl, "SELECT count(*) FROM pg_inherits WHERE inhdetachpending") != "1" {
        assert!(begun.elapsed() < Duration::from_secs(20), "the detach isn't pending");
        std::thread::sleep(Duration::from_millis(5));
    }
    // (Each in a transaction of its own, with a catalog of its own then, and all drop at once.)
    let together = std::sync::Barrier::new(8);
    std::thread::scope(|s| {
        for i in 0..8 {
            let (mut c, together) = (srv.connect("postgres"), &together);
            s.spawn(move || {
                run(&mut c, "BEGIN");
                for _ in 0..20 {
                    run(&mut c, &format!("CREATE SCHEMA s{i}"));
                    for t in 0..5 {
                        run(&mut c, &format!("CREATE TABLE s{i}.a{t} (x int); CREATE VIEW s{i}.v{t} AS SELECT x FROM s{i}.a{t}"));
                    }
                    together.wait();
                    run(&mut c, &format!("DROP SCHEMA s{i} CASCADE"));
                }
                run(&mut c, "COMMIT");
            });
        }
    });
    run(&mut reader, "COMMIT");
    assert_eq!(detach.join().unwrap(), "");
    assert_eq!(ask(&mut ctl, "SELECT (SELECT count(*) FROM pg_namespace WHERE nspname ~ '^s[0-9]'), (SELECT count(*) FROM pg_inherits)"), "0|1");
}

/// What that hung on, for the sessions above meet only sometimes: a catalog without the same partitions has the same version
/// each time it is made, and no other has it.
#[test]
fn a_catalog_without_the_same_partitions_has_the_same_version() {
    let mut base = pg_engine::catalog::Catalog::bootstrap("postgres");
    base.freeze();
    let base = std::sync::Arc::new(base);
    let made = |cat: &std::sync::Arc<pg_engine::catalog::Catalog>, omitted: &[(u32, u32)], full| cat.detach_view(omitted.to_vec(), full).version;
    let mut other = (*base).clone();
    other.bump();
    let other = std::sync::Arc::new(other);
    let each = || [made(&base, &[(1, 2)], false), made(&base, &[(1, 2)], true), made(&base, &[(1, 2), (1, 3)], false), made(&other, &[(1, 2)], false)];
    let first = each();
    assert_eq!(first, each());
    let versions: std::collections::HashSet<u64> = first.into_iter().chain([base.version, other.version]).collect();
    assert_eq!(versions.len(), 6);
}

/// A superuser's bound SELECT over an aggregate whose final function its weaker owner has made SECURITY DEFINER since: the new body never runs
/// with the superuser's rights. (18.6 runs the old one, as the transaction has taken no lock since the Bind.)
#[test]
fn an_aggregates_new_definer_function_never_runs_as_a_stronger_caller() {
    let dir = tempfile::tempdir().unwrap();
    let (_engine, srv) = open(dir.path());
    let (mut a, mut b) = (srv.connect("postgres"), srv.connect("postgres"));
    let fin = |tag: &str, more: &str| format!("CREATE OR REPLACE FUNCTION fin(bigint) RETURNS text LANGUAGE plpgsql {more} AS 'BEGIN RETURN ''{tag} '' || current_user; END'");
    run(&mut b, "CREATE ROLE weaker; CREATE TABLE rows (k int); INSERT INTO rows VALUES (1), (2)");
    run(&mut b, &fin("old", ""));
    run(&mut b, "ALTER FUNCTION fin(bigint) OWNER TO weaker; CREATE AGGREGATE tot(int) (SFUNC = int4_sum, STYPE = bigint, INITCOND = 0, FINALFUNC = fin)");
    let step = |a: &mut PgClient, s: &str| {
        a.send_step(s).unwrap();
        line(&a.results().unwrap())
    };
    assert_eq!(step(&mut a, "\\parse s SELECT tot(k) FROM rows"), "");
    run(&mut a, "BEGIN");
    assert_eq!(step(&mut a, "\\bind s p"), "");
    assert_eq!(step(&mut a, "\\sync"), "");
    run(&mut b, &fin("new", "SECURITY DEFINER"));
    let said = step(&mut a, "\\execute p");
    assert!(["old postgres", "new weaker"].contains(&said.as_str()), "the final function said {said:?}");
    assert_eq!(step(&mut a, "\\sync"), "");
    run(&mut a, "COMMIT");
    assert_eq!(ask(&mut a, "SELECT tot(k) FROM rows"), "new weaker");
}

/// A bound UPDATE is planned again at its Execute, for a partition that another session has attached since, and waits for that one's
/// lock: a function that is given a SET clause meanwhile runs under the settings of the call, as the plan's other calls do.
#[test]
fn a_plan_made_anew_keeps_its_calls_while_it_waits() {
    let dir = tempfile::tempdir().unwrap();
    let (_engine, srv) = open(dir.path());
    let (mut a, mut b, mut c) = (srv.connect("postgres"), srv.connect("postgres"), srv.connect("postgres"));
    run(&mut c, "CREATE TABLE pt (k int, v text) PARTITION BY LIST (k); CREATE TABLE p1 PARTITION OF pt FOR VALUES IN (1); CREATE TABLE p2 (k int, v text); INSERT INTO pt VALUES (1, 'was')");
    run(&mut c, "CREATE FUNCTION who() RETURNS text LANGUAGE plpgsql AS 'BEGIN RETURN current_setting(''work_mem''); END'");
    run(&mut a, "SET work_mem = '4MB'");
    let step = |a: &mut PgClient, s: &str| {
        a.send_step(s).unwrap();
        line(&a.results().unwrap())
    };
    assert_eq!(step(&mut a, "\\parse s UPDATE pt SET v = who() RETURNING v"), "");
    run(&mut a, "BEGIN");
    assert_eq!(step(&mut a, "\\bind s p"), "");
    assert_eq!(step(&mut a, "\\sync"), "");
    run(&mut b, "ALTER TABLE pt ATTACH PARTITION p2 FOR VALUES IN (2)");
    run(&mut c, "BEGIN; LOCK TABLE p2 IN ACCESS EXCLUSIVE MODE; ALTER FUNCTION who() SET work_mem = '3MB'");
    a.send_step("\\execute p").unwrap();
    assert!(!a.readable_within(Duration::from_millis(300)).unwrap(), "the Execute waits for the new partition");
    run(&mut c, "COMMIT");
    assert_eq!(line(&a.results().unwrap()), "4MB");
    assert_eq!(step(&mut a, "\\sync"), "");
    run(&mut a, "COMMIT");
    assert_eq!(ask(&mut a, "UPDATE pt SET v = who() RETURNING v"), "3MB");
}
