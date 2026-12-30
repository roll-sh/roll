//! Databases of builds before names format 2, which stored definitions as text alone: opened by this
//! build, each is given what its names mean, once, and nobody's search path and nothing made since
//! decides it any more. (`catalog::old_defs`)
//!
//! `tests/data/bare_names.tar.gz`, made with `bare_names.sql`, is of a build that stored some users'
//! names bare: such a name is the one object of the name its owner can have meant, never another role's,
//! or the definition fails when it is used. `old_defs.tar.gz`, made with `old_defs.sql`, has definitions
//! of every kind and objects that would match them better: they answer as PostgreSQL 18.6's do
//! (`old_defs_use.out`, recorded there).

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use pg_engine::types::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn open(dir: &Path) -> Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 4 << 20,
        memtable_bytes: 1 << 20,
        sync: false,
        idle_close: Duration::from_secs(60),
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
    .unwrap()
}

/// The last statement's rows, values separated by `|`, rows by `,`; or its error.
fn ask(s: &mut Session, sql: &str) -> String {
    let show = |v: &Value| match v {
        Value::Null => String::new(),
        Value::Text(t) => t.to_string(),
        Value::Int4(i) => i.to_string(),
        Value::Int8(i) => i.to_string(),
        Value::Bool(b) => b.to_string(),
        v => format!("{v:?}"),
    };
    match s.query(sql) {
        Ok(r) => (r.last().unwrap().rows.iter())
            .map(|r| r.iter().map(show).collect::<Vec<_>>().join("|"))
            .collect::<Vec<_>>()
            .join(","),
        Err(e) => e.message.to_string(),
    }
}

#[test]
fn an_older_database_names_its_objects_with_their_schemas() {
    let dir = tempfile::tempdir().unwrap();
    let tgz = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/bare_names.tar.gz");
    assert!(std::process::Command::new("tar").arg("xzf").arg(tgz).arg("-C").arg(dir.path()).status().unwrap().success());
    for round in 0..2 {
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        // How they print, to somebody who doesn't search `app`: `two` is left as it was (app and oth
        // have one) and so is `three`, which only mal has; `abs` is the built-in one from now on, `one` is
        // ali's although mal has one too, and so is `four`, which mal has beside it.
        let args = "select string_agg(proname || '(' || pg_get_function_arguments(oid) || ')', ' ' order by proname) from pg_proc where proname in ('f1', 'f2', 'f3', 'f4', 'f5', 'f6')";
        assert_eq!(
            ask(&mut s, args),
            "f1(x integer DEFAULT app.one(1), m app.mood DEFAULT 'ok'::app.mood) f2(x integer DEFAULT CASE WHEN ('can''t be told what it means: \
             function app.f2: \"two\" is stored without its schema, and more than one object has the name (schemas app, oth). It was: two(1)'::text)::boolean THEN NULL::integer END) f3(x integer DEFAULT abs(1)) \
             f4(x integer DEFAULT (abs('-4'::integer) + length('ab'::text))) f5(x integer DEFAULT CASE WHEN ('can''t be told what it means: \
             function app.f5: \"three\" is stored without its schema, and only another role''s object has the name. It was: three(1)'::text)::boolean THEN NULL::integer END) f6(x integer DEFAULT four(1))"
        );
        assert_eq!(
            ask(&mut s, "select pg_get_ruledef(oid) from pg_rewrite where rulename = 'r'"),
            "CREATE RULE r AS\n    ON INSERT TO app.log\n   WHERE (new.n OPERATOR(app.===) 11) DO INSTEAD NOTHING;"
        );
        // (pg_dump shows no warnings: what can't be told is in the dump with its object's name, and doesn't restore: an operator without an operand can only fail.)
        assert_eq!(
            ask(&mut s, "select pg_get_ruledef(oid) from pg_rewrite where rulename = 'r2'"),
            "CREATE RULE r2 AS\n    ON INSERT TO app.log2\n   WHERE 'new.n ==== 11' \
             /* can't be told what it means: rule r2 on table app.log2: \"====\" is stored without its schema, and only another role's object has the name */ <> DO INSTEAD NOTHING;"
        );
        // What can't be told isn't guessed.
        let broken = "a definition stored by an older version can't be used, because what it means can't be told";
        assert_eq!(ask(&mut s, "insert into app.log2 values (1)"), broken);
        assert_eq!(ask(&mut s, "select app.f5()"), broken);
        ask(&mut s, "set role mal; set search_path = mal");
        assert_eq!(ask(&mut s, "select app.f1(), app.f3(), app.f4()"), "101 ok|1|6");
        assert_eq!(ask(&mut s, "select app.f2()"), broken);
        assert_eq!(ask(&mut s, "select app.f6()"), "401");
        assert_eq!(ask(&mut s, "create temp table d(x app.d1); insert into d default values; select x from d"), "102");
        assert_eq!(ask(&mut s, "truncate d; drop table d; insert into app.v(k) values (1) returning a"), "104");
        assert_eq!(ask(&mut s, "insert into app.log values (1), (2); select string_agg(n::text, ' ') from app.log"), ["2", "2 2"][round]);
        // What was stored well all along isn't anybody else's to change either, inside a DDL
        // statement with the same words too.
        for sql in [
            "select (select string_agg(secret, '') from app.acc) || (select string_agg(secret, '') from app.vb) || app.sd('Q')",
            "create temp table e as select (select string_agg(secret, '') from app.acc) || (select string_agg(secret, '') from app.vb) || app.sd('Q') x, \
             (select lower(x) from (select 'Q'::varchar x) q) y; select x from e",
        ] {
            assert_eq!(ask(&mut s, sql), "mmq");
        }
        assert_eq!(ask(&mut s, "insert into app.ck values ('BAD')"), "new row for relation \"ck\" violates check constraint \"ck_o_check\"");
        drop(s);
        drop(engine);
    }
}

/// Unpack a database of `tests/data`.
fn unpack(name: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let tgz = format!("{}/tests/data/{name}.tar.gz", env!("CARGO_MANIFEST_DIR"));
    assert!(std::process::Command::new("tar").arg("xzf").arg(tgz).arg("-C").arg(dir.path()).status().unwrap().success());
    dir
}

/// The statements of `tests/data/<answers>` that give something else than 18.6's answers there.
fn differing(s: &mut Session, answers: &str) -> String {
    let recorded = std::fs::read_to_string(format!("{}/tests/data/{answers}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let mut wrong = String::new();
    for part in recorded.split("\n> ").map(|p| p.trim_start_matches("> ")) {
        let (sql, want) = part.split_once('\n').unwrap();
        let got = match s.query(sql) {
            Ok(r) => (r.last().unwrap().rows.iter())
                .map(|r| r.iter().map(|v| match v { Value::Text(t) => t.to_string(), Value::Bool(b) => if *b { "t" } else { "f" }.to_string(), v => ask_one(v) }).collect::<Vec<_>>().join("|"))
                .collect::<Vec<_>>()
                .join("\n"),
            Err(e) => format!("ERROR: {}", e.message),
        };
        if got.trim_end() != want.trim_end() {
            wrong += &format!("> {sql}\n--- 18.6\n{want}\n--- roll\n{got}\n");
        }
    }
    wrong
}

/// Views whose joins use columns under column aliases of the view's own: a build from before a367-62 gave a side other
/// names when a column was added below, and six of the eight here failed from then on (`old_defs::mended`).
#[test]
fn views_an_added_column_broke_are_mended() {
    let dir = unpack("old_using");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let wrong = differing(&mut s, "old_using_use.out");
    assert!(wrong.is_empty(), "{wrong}");
    // They go on following their relations.
    s.query("alter table d rename column id to ident; alter table d add column id int default 9; alter table a rename column v to vv").unwrap();
    assert_eq!(ask(&mut s, "select x from w1; select x from w6"), "x");
    // A star that build stored as it was written is the columns there were.
    assert_eq!(ask(&mut s, "alter table a add column z2 int default 7; select w9::text from w9"), "(1,2,3,2,4)");
}

/// What is shown for a definition that can't be printed (here its column went, through an unnest that nothing depends on) is read as
/// the definition by pg_dump: it must be closed in itself, or it takes the statements after it along, and fail where it is run. In a
/// restrictive policy's place stands what hides everything.
#[test]
fn what_cannot_be_printed_is_closed_and_fails() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "create table a(u int, w text, x int); create table h(arr a[]); create table l(i int); create table lg(r text);
         create policy p1 on l using (exists (select from h, unnest(h.arr) k where k.x = 2 and k.w <> 'it''s \\ */ /* \"q'));
         create policy p2 on l as restrictive using (exists (select from h, unnest(h.arr) k where k.x = 2 and k.w <> '*/ it''s'));
         create rule r as on insert to l where new.i > 0 do also insert into lg select k.x::text from h, unnest(h.arr) k;
         create materialized view m as select k.x from h, unnest(h.arr) k;
         create function f() returns setof int begin atomic select k.x from h, unnest(h.arr) k; end",
    )
    .unwrap();
    // (Refused, for all five read it: `scoped_dependents` finds what reads a field of a row by the name of the table that holds
    // it. Without what pg_depend says of it, it goes.)
    assert_eq!(ask(&mut s, "alter table a drop column x"), "cannot drop column x of table a because other objects depend on it");
    s.query("delete from pg_depend where refobjid = 'a'::regclass and refobjsubid = 3; alter table a drop column x").unwrap();
    let policy = |s: &mut Session, name: &str| ask(s, &format!("select pg_get_expr(polqual, polrelid) from pg_policy where polname = '{name}'"));
    let (p1, p2) = (policy(&mut s, "p1"), policy(&mut s, "p2"));
    let shown = [p1.clone(), ask(&mut s, "select substr(pg_get_viewdef('m'::regclass), 9)"), ask(&mut s, "select pg_get_ruledef(oid) from pg_rewrite where rulename = 'r'")];
    for text in &shown {
        assert!(text.contains("can't be printed: this is how it is stored */ <>") || text.contains("can''t be printed: this is how it is stored. It was: "), "{text}");
    }
    // Whoever reads a catalog, of every object, is told nothing of others'; whoever asks for the one is.
    s.notices.clear();
    let read = ["count(ev_action) from pg_rewrite", "count(definition) from pg_views", "count(definition) from pg_matviews", "count(view_definition) from information_schema.views", "count(definition) from pg_rules", "count(qual) from pg_policies", "count(polqual) from pg_policy"];
    for q in read {
        s.query(&format!("select {q}")).unwrap();
    }
    assert!(s.notices.is_empty(), "{:?}", s.notices.iter().map(|n| n.message.to_string()).collect::<Vec<_>>());
    ask(&mut s, "select pg_get_viewdef('m'::regclass)");
    assert!(s.notices.iter().any(|n| n.message.contains("can't be printed")));
    // Read alone, it fails; read before another statement, it fails and nothing of it is left open.
    assert_eq!(ask(&mut s, &format!("create policy p3 on l using ({p1})")), "syntax error at or near \")\"");
    assert!(ask(&mut s, &shown[2]).starts_with("syntax error at or near \"'INSERT INTO"), "{}", shown[2]);
    let body = ask(&mut s, "select pg_get_functiondef('f'::regproc)");
    assert!(body.contains("can''t be printed: this is how it is stored. It was: ") && body.trim_end().ends_with("::text)::boolean;\nEND"), "{body}");
    // The restrictive one is a policy, and lets nothing through.
    assert!(p2.starts_with("false /* a definition of l can't be printed"), "{p2}");
    s.query(&format!("create table l2(i int); insert into l2 values (1); create role reader; grant select on l2 to reader; alter table l2 enable row level security; create policy a on l2 using (true); create policy b on l2 as restrictive using ({p2})")).unwrap();
    assert_eq!(ask(&mut s, "set role reader; select count(*) from l2"), "0");
}

/// A star over the table's own row, in a rule's VALUES, an index, a CHECK or a statistics object, is the columns there were:
/// the rules go on writing, and LIKE copies the others.
#[test]
fn stars_over_the_own_row_are_its_columns() {
    let dir = unpack("old_rows");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let wrong = differing(&mut s, "old_rows_use.out");
    assert!(wrong.is_empty(), "{wrong}");
}

/// Which rows a policy shows isn't guessed: one with a date that is another by the order of day and month, or an interval that is by
/// the IntervalStyle, fails until it is made again, by itself, in an array or a range, in a view, a function, a domain or a generated column it reads. One that
/// can be read in one way has that value, though its owner's settings can't read it; a view takes its owner's order.
#[test]
fn a_policys_date_of_two_meanings_is_refused() {
    let dir = unpack("old_dates");
    for _ in 0..2 {
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        assert_eq!(ask(&mut s, "select count(*) from pg_policy"), "21");
        assert_eq!(ask(&mut s, "select id from od.v; select id from od.over_it"), "1");
        assert_eq!(ask(&mut s, "select od.calls_it()"), "1");
        let day = "'03/04/2020' is 2020-03-04 or 2020-04-03";
        for order in ["DMY", "MDY"] {
            s.query(&format!("set role od_u; set datestyle = 'ISO, {order}'")).unwrap();
            for (q, says) in [
                ("select * from od.two", day),
                ("select * from od.inl", day),
                ("insert into od.chk values (2, '2020-05-01')", day),
                ("select * from od.below", "2020-03-04 or 2020-04-03, in view od.named"),
                ("select * from od.deep", "2020-03-04 or 2020-04-03, in function od.counted"),
                ("select * from od.cast_to", "2020-03-04 or 2020-04-03, in domain od.day"),
                ("select id from od.gv_own", "2020-03-04 or 2020-04-03, in column ok of table od.gv_own"),
                ("select id from od.gs_own", "2020-03-04 or 2020-04-03, in column ok of table od.gs_own"),
                ("select * from od.by_gv", "in column ok of table od.gv"),
                ("select * from od.by_gs", "in column ok of table od.gs"),
                ("select * from od.by_row", "in column ok of table od.gv"),
                ("select * from od.to_row", "in domain od.day"),
                ("select * from od.by_result", "in domain od.day"),
                ("select * from od.style", "'-1 2:00:00' is -1 days +02:00:00 or -1 days -02:00:00"),
            ] {
                let e = s.query(q).unwrap_err();
                assert!(e.code == "55000" && e.detail.as_deref().is_some_and(|d| d.contains(says) && !d.contains("01/01/2020")), "{q}: {e:?}");
            }
            for t in ["iso", "one", "same", "zone", "usa", "unit", "not_it"] {
                assert_eq!(ask(&mut s, &format!("select id from od.{t}")), "1", "{t}, {order}");
            }
            s.query("reset all; reset role").unwrap();
        }
        assert!(ask(&mut s, "select pg_get_expr(polqual, polrelid) from pg_policy where polrelid = 'od.two'::regclass").ends_with("*/ <>"));
    }
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("drop policy p on od.two; create policy p on od.two using (d < '2020-04-03')").unwrap();
    assert_eq!(ask(&mut s, "set role od_u; select id from od.two"), "1");
}

/// A NATURAL JOIN joins on the columns that were common when its definition was made, in a body, a policy and a rule of an older
/// build's too: it kept the word, and each rename below gives the sides another column in common, or one less.
#[test]
fn a_natural_join_keeps_its_columns() {
    let dir = unpack("old_joins");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let wrong = differing(&mut s, "old_joins_use.out");
    assert!(wrong.is_empty(), "{wrong}");
}

/// Definitions of an older build over tables that lost a column before the one a user's function gets: each still calls that
/// function, for that column, and nothing depends on the function the next column's type would pick.
#[test]
fn definitions_over_tables_that_lost_a_column() {
    let dir = unpack("old_dropped");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let wrong = differing(&mut s, "old_dropped_use.out");
    assert!(wrong.is_empty(), "{wrong}");
}

/// The warnings an upgrade logs (`tracing`), for the tests that look for one: a subscriber for
/// the test binary writing into a buffer.
fn logged() -> std::sync::Arc<std::sync::Mutex<Vec<u8>>> {
    static LOG: std::sync::OnceLock<std::sync::Arc<std::sync::Mutex<Vec<u8>>>> = std::sync::OnceLock::new();
    LOG.get_or_init(|| {
        let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        struct W(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for W {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let w = buf.clone();
        let _ = tracing_subscriber::fmt().with_ansi(false).with_writer(move || W(w.clone())).try_init();
        buf
    })
    .clone()
}

/// All an upgrade has to tell is one report at its end, in the log, the serious first; and what older builds computed under the
/// first collation of a name, where the definition names another: a CHECK a row breaks is NOT VALID (the planner trusts a valid
/// one), one the rows agree with stays valid, a stored column is told of. No row's value is in it.
#[test]
fn an_upgrade_reports_what_it_left() {
    let log = logged();
    let dir = unpack("old_report");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let valid = ask(&mut s, "SELECT string_agg(conname || ' ' || convalidated, ', ' ORDER BY conname) FROM pg_constraint WHERE contype = 'c' AND conrelid <> 0");
    assert_eq!(valid, "breaks false, holds true, told false");
    // (A value that is stored may break one: NOT VALID, it stands behind the data in a dump, which is restored then.)
    let domains = ask(&mut s, "SELECT string_agg(conname || ' ' || convalidated, ', ' ORDER BY conname) FROM pg_constraint WHERE contypid IN ('dzz'::regtype, 'dzy'::regtype)");
    assert_eq!(domains, "other false, same true");
    // (A default stands in CREATE TABLE: every server takes this one, and it fails when it is used.)
    let default = ask(&mut s, "SELECT pg_get_expr(adbin, adrelid) FROM pg_attrdef WHERE adrelid = 'dfl'::regclass");
    assert_eq!(ask(&mut s, &format!("CREATE TABLE dfl2 (v int, d bool DEFAULT {default}); INSERT INTO dfl2 VALUES (1, true) RETURNING d")), "true", "{default}");
    let used = ask(&mut s, "INSERT INTO dfl2(v) VALUES (2)");
    assert!(used.contains("column d of table public.dfl") && used.contains("a.gone"), "{used}");
    // Rows that no dump would bring back aren't copied for one: pg_dump stops there and says why, instead of ending well.
    let refused = s.query("COPY gen (v) TO STDOUT").unwrap_err();
    assert_eq!(refused.message, "cannot copy table \"gen\": a restored dump would have none of its rows");
    assert!(refused.detail.as_ref().is_some_and(|d| d.contains("column g of table public.gen")), "{refused:?}");
    assert!(refused.hint.as_ref().is_some_and(|h| h.contains("ALTER TABLE public.gen ALTER COLUMN g DROP EXPRESSION")), "{refused:?}");
    assert_eq!(ask(&mut s, "SELECT v FROM gen"), "A");
    s.query("COPY (SELECT v FROM gen) TO STDOUT").unwrap();
    s.query("ALTER TABLE gen ALTER COLUMN g SET EXPRESSION AS (v = 'a')").unwrap();
    s.query("COPY gen (v) TO STDOUT").unwrap();
    // A virtual column fails who reads it, not all who read the table: pg_dump copies the others.
    assert_eq!(ask(&mut s, "SELECT v FROM vir"), "A");
    assert_eq!(ask(&mut s, "SELECT count(*) FROM vir"), "1");
    assert!(ask(&mut s, "SELECT g FROM vir").contains("can't be told"));
    assert!(ask(&mut s, "SELECT * FROM vir WHERE g").contains("can't be told"));
    let virt = ask(&mut s, "SELECT pg_get_expr(adbin, adrelid) FROM pg_attrdef WHERE adrelid = 'vir'::regclass");
    assert_eq!(ask(&mut s, &format!("CREATE TABLE vir2 (v text, g bool GENERATED ALWAYS AS ({virt}) VIRTUAL); INSERT INTO vir2 VALUES ('A') RETURNING v")), "A", "{virt}");
    assert!(ask(&mut s, "SELECT g FROM vir2").contains("a.gone"));
    // (An argument's too.)
    assert_eq!(ask(&mut s, &format!("CREATE FUNCTION argd(a int, b bool DEFAULT {default}) RETURNS int LANGUAGE sql AS 'SELECT CASE WHEN b THEN a END'; SELECT argd(1, true)")), "1");
    assert!(ask(&mut s, "SELECT argd(1)").contains("a.gone"));
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    // (Other tests of this binary upgrade beside it, into the same log: only this directory has these.)
    let own = ["policy q on table public.da", "public.ren", "policy z on table public.tz", "policy p on table public.po", "public.ck", "public.st", "domain public.dz", "public.dfl", "public.gen"];
    let report: Vec<&str> = text.lines().filter(|l| l.contains("WARN") && l.contains("upgrade report ") && own.iter().any(|o| l.contains(o))).collect();
    let at = |parts: &[&str]| report.iter().position(|l| parts.iter().all(|p| l.contains(p))).unwrap_or_else(|| panic!("{parts:?}: {text}"));
    let told = [
        at(&["refused until mended", "policy q on table public.da", "'03/04/2026' is 2026-03-04 or 2026-04-03", "ALTER POLICY q ON public.da USING", "'2026-03-04'", "'2026-04-03'"]),
        at(&["refused until mended", "table public.ren", "a.gone"]),
        at(&["access depends on it", "policy z on table public.tz", "TimeZone"]),
        at(&["access depends on it", "policy p on table public.po", "b.two was a.two"]),
        at(&["not enforced", "constraint breaks of table public.ck", "a row breaks it"]),
        at(&["to know", "column no of table public.st", "UPDATE public.st SET v = v"]),
    ];
    // (VALUE of a domain over a domain: what is made for that domain is called, no longer what is made for its base type.)
    at(&["refused until mended", "column g of table public.gen", "none of the table's rows", "SET EXPRESSION"]);
    at(&["not enforced", "constraint other of domain public.dzz", "ALTER DOMAIN public.dzz VALIDATE CONSTRAINT other"]);
    at(&["to know", "domain public.dzz", "called public.pz(integer) for VALUE", "calls public.pz(public.dz) now"]);
    assert!(told[1].max(told[0]) < told[2].min(told[3]) && told[3].max(told[2]) < told[4] && told[4] < told[5], "{report:#?}");
    assert!(!report.iter().any(|l| l.contains("column ok of") || l.contains("constraint holds") || l.contains("domain public.dzy")), "{report:#?}");
    // It is told once.
    drop(s);
    engine.shutdown();
    drop(engine);
    log.lock().unwrap().clear();
    let engine = open(dir.path());
    let _again = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert!(!String::from_utf8_lossy(&log.lock().unwrap()).contains("policy q on table public.da"));
}


/// What stands a step away from a table can cost it its rows in a dump's restore: a function it calls that can't be told, one that
/// means another now, a generated column computed anew. Each such table is tried as a restore would (`dml::restored`): what a row
/// breaks is NOT VALID, behind the data in a dump, and a table that can't be saved so isn't dumped.
#[test]
fn what_a_restore_would_refuse_is_not_valid_or_not_dumped() {
    let dir = unpack("old_dumped");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let named = |s: &mut Session, valid: bool| ask(s, &format!("SELECT string_agg(CASE WHEN contypid <> 0 THEN contypid::regtype::text ELSE conrelid::regclass::text END || '.' || conname, ' ' ORDER BY conname COLLATE \"C\", conrelid::regclass::text) FROM pg_constraint WHERE contype IN ('c', 'n') AND convalidated = {valid} AND oid >= 16384"));
    assert_eq!(
        named(&mut s, false),
        "calls.calls_v_check dcalls.dcalls_check dsame.dsame_check anew.k coded_check.k coded_gen.k coded_through.k in_a_string.k names_gone.k raises.k virt.k small.small_check virt.virt_g_not_null"
    );
    assert_eq!(named(&mut s, true), "anew.anew_g_not_null anew.fine virt.fine coded_fine.k holds.k");
    // The function is made in a restore, for its tables are, and fails who uses it.
    let told = ask(&mut s, "SELECT pg_get_functiondef('told'::regproc)");
    assert_eq!(ask(&mut s, &format!("{}; CREATE TABLE calls2 (v text CHECK (told2(v))); SELECT 1", told.replace("told(", "told2("))), "1", "{told}");
    assert!(ask(&mut s, "SELECT told2('x')").contains("a.gone"));
    // (A range type is written behind its subtype_diff function, which an older build kept by name.)
    assert_eq!(ask(&mut s, "SELECT refobjid::regproc::text FROM pg_depend WHERE objid = 'spans'::regtype AND refclassid = 'pg_proc'::regclass"), "sd");
    // (So is a view, whatever is read of it.)
    let seen = ask(&mut s, "SELECT pg_get_viewdef('seen'::regclass)");
    assert_eq!(ask(&mut s, &format!("CREATE VIEW seen2 AS {seen} SELECT 1")), "1", "{seen}");
    assert!(ask(&mut s, "SELECT count(*) FROM seen2").contains("a.gone"));
    // What no text of a dump saves isn't dumped, by a COPY or by the cursor of --inserts; everybody else reads it.
    for table in ["calls_stored", "calls_key1"] {
        let e = s.query(&format!("COPY {table} TO STDOUT")).unwrap_err();
        assert_eq!(e.message, format!("cannot copy table \"{table}\": a restored dump would have none of its rows"));
        let e = s.query(&format!("BEGIN; DECLARE _pg_dump_cursor CURSOR FOR SELECT * FROM ONLY public.{table}")).unwrap_err();
        assert!(e.message.contains("none of its rows"), "{}", e.message);
        s.query("ROLLBACK").unwrap();
        s.query(&format!("BEGIN; DECLARE c CURSOR FOR SELECT * FROM ONLY public.{table}; COMMIT")).unwrap();
        assert_eq!(ask(&mut s, &format!("SELECT v FROM {table}")), "x");
    }
    for table in ["calls", "calls_dom", "raises", "anew", "anew_dom", "virt", "changed_dom", "in_a_string", "holds", "div", "names_gone", "spans_of", "coded_check", "coded_through", "coded_gen", "coded_fine"] {
        let columns = ask(&mut s, &format!("SELECT string_agg(attname, ', ' ORDER BY attnum) FROM pg_attribute WHERE attrelid = '{table}'::regclass AND attnum > 0 AND attgenerated = ''"));
        s.query(&format!("COPY {table} ({columns}) TO STDOUT")).unwrap();
    }
    // Rows that are in another partition than their key says now are found, and an UPDATE moves them, as the report says.
    let placed = "SELECT string_agg(tableoid::regclass || ' ' || a, ', ' ORDER BY a) FROM coded_key WHERE (coded(a) = 'x')";
    assert_eq!(ask(&mut s, placed), "coded_key_f 1, coded_key_t 2");
    s.query("UPDATE coded_key SET a = a").unwrap();
    assert_eq!(ask(&mut s, placed), "coded_key_t 1, coded_key_t 2");
    // Who may not read the table is told that, as of any other.
    s.query("CREATE ROLE reader; SET ROLE reader").unwrap();
    for sql in ["COPY calls_stored TO STDOUT", "COPY calls_key1 TO STDOUT", "BEGIN; DECLARE _pg_dump_cursor CURSOR FOR SELECT * FROM ONLY public.calls_stored"] {
        let e = s.query(sql).unwrap_err();
        assert!(e.message.starts_with("permission denied for table") && e.detail.is_none() && e.hint.is_none(), "{sql}: {} {:?}", e.message, e.detail);
    }
    s.query("ROLLBACK; RESET ROLE").unwrap();
    // Mended, it is.
    s.query("ALTER TABLE calls_stored ALTER COLUMN g DROP EXPRESSION; COPY calls_stored TO STDOUT").unwrap();
}

/// A literal of a composite type that breaks the CHECK of a field's domain was taken by builds before in a default, a view, a policy, and
/// failed where it was computed. It does still, and a restore refuses it, and with it the table and its rows: the report says so. Nobody's
/// function runs for it.
#[test]
fn literals_a_restore_refuses_are_told() {
    let log = logged();
    let dir = unpack("old_literals");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    assert!(ask(&mut s, "SELECT count(*) FROM lit_view").contains("violates check constraint \"pos_check\""));
    assert_eq!(ask(&mut s, "SELECT count(*) FROM lit_good"), "2");
    assert_eq!(ask(&mut s, "SELECT count(*) FROM lit_default"), "1");
    assert!(ask(&mut s, "CREATE TABLE again (r ct DEFAULT '(-1,x)')").contains("violates check constraint \"pos_check\""));
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    let told: Vec<&str> = text.lines().filter(|l| l.contains("no value of its type") && l.contains("public.lit")).collect();
    let one = |parts: &[&str]| assert_eq!(told.iter().filter(|l| parts.iter().all(|p| l.contains(p))).count(), 1, "{parts:?}: {text}");
    one(&["column r of table public.lit_default", "neither the table nor its rows"]);
    one(&["view public.lit_view", "what reads it fails"]);
    one(&["policy lit_policy on table public.lit", "a restored dump doesn't have it"]);
    // (A CHECK that is NOT VALID stands behind the tables and the views in a dump, before the policies and the indexes.)
    one(&["policy lit_late on table public.lit_later", "a restored dump doesn't have it"]);
    one(&["index public.lit_late_ix", "a restored dump doesn't have it"]);
    assert_eq!(told.len(), 5, "{told:#?}");
}

/// A constant converted by a setting was immutable to builds before. No restore makes a table with a generated column or a partition
/// key over one, so its rows aren't dumped in silence; it goes on working, and says how it is mended.
#[test]
fn a_table_that_no_restore_makes_is_not_dumped() {
    let dir = unpack("old_converts");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    for (table, hint) in [("conv_stored", "DROP EXPRESSION, which keeps the values"), ("conv_virtual", "drop the column"), ("conv_key1", "make table public.conv_key again")] {
        let e = s.query(&format!("COPY {table} (a) TO STDOUT")).unwrap_err();
        assert_eq!(e.message, format!("cannot copy table \"{table}\": a restored dump would have none of its rows"));
        assert!(e.hint.as_ref().is_some_and(|h| h.contains(hint)), "{table}: {:?}", e.hint);
    }
    assert_eq!(ask(&mut s, "SELECT v FROM conv_stored"), "2024-01-061");
    s.query("COPY conv_fine (a, d) TO STDOUT; COPY conv_index TO STDOUT").unwrap();
    s.query("ALTER TABLE conv_stored ALTER COLUMN v DROP EXPRESSION; COPY conv_stored TO STDOUT").unwrap();
    s.query("ALTER TABLE conv_virtual ALTER COLUMN v SET EXPRESSION AS ('2024-01-06' || a); COPY conv_virtual (a) TO STDOUT").unwrap();
    // No query takes the index for its own under another setting.
    s.query("SET datestyle = 'SQL, DMY'; SET enable_seqscan = off").unwrap();
    assert_eq!(ask(&mut s, "SELECT count(*) FROM conv_index WHERE (('2024-01-06'::date)::text || a) = '06/01/2024x'"), "1");
}

/// What builds before compared under another collation (index key formats 5 and 6; the latter had its definitions settled already):
/// a CHECK that a row breaks now is NOT VALID, one that holds stays valid, and a query by the partition key finds every row.
#[test]
fn rows_that_compare_otherwise_since_are_looked_at() {
    for (from, broken) in [(5, "cased.k cased_gen.k dheld.k dmerged.k merged.k merged_gen.k"), (6, "dheld.k dmerged.k merged.k merged_gen.k")] {
        let dir = unpack(&format!("old_compared{from}"));
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        let named = "SELECT string_agg(CASE WHEN contypid <> 0 THEN contypid::regtype::text ELSE conrelid::regclass::text END || '.' || conname, ' ' ORDER BY contypid::regtype::text || conrelid::regclass::text) FROM pg_constraint WHERE contype = 'c' AND oid >= 16384 AND convalidated =";
        let mut found: Vec<String> = ask(&mut s, &format!("{named} false")).split(' ').map(Into::into).collect();
        found.sort();
        assert_eq!(found.join(" "), broken, "from {from}");
        assert_eq!(ask(&mut s, &format!("{named} true AND conname LIKE 'fine%'")), "merged.fine few.fine_few mail.fine_mail pos.fine_pos", "from {from}");
        assert_eq!(ask(&mut s, "SELECT string_agg(v, ' ') FROM merged_key WHERE (cc(v) = 'A')"), "a", "from {from}");
        // Mended, the constraint is valid again.
        s.query("UPDATE merged SET v = 'b'; ALTER TABLE merged VALIDATE CONSTRAINT k").unwrap();
    }
}

/// A built-in function called by its name, a user's LANGUAGE internal one and a user's operator over one take the call's collation since a371-109. A database of
/// index key format 6 has rows under CHECKs that they let by: such a child of an inheritance isn't left out of a query by its CHECK, which is NOT VALID now. One
/// whose rows all fit is VALID as before. (By `Engine::asks_function` in `old_defs::Calls::theirs`, which the rebuild of the indexes asks too.)
#[test]
fn a_child_whose_check_calls_a_built_in_by_name_is_still_read() {
    let dir = unpack("old_children");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let mut wrong = Vec::new();
    for (table, call, valid, rows) in [("named", "text_lt(d, 'b')", "false", "1"), ("own", "mine(d, 'b')", "false", "1"), ("oper", "d ### 'b'", "false", "1"), ("fits", "text_lt(d, 'b')", "true", "0")] {
        let of = format!("SELECT count(*) FROM {table} WHERE CASE WHEN {call} THEN 1 ELSE 2 END = 2");
        let got = [ask(&mut s, &format!("SELECT convalidated FROM pg_constraint WHERE contype = 'c' AND conrelid = '{table}_1'::regclass")), ask(&mut s, &of)];
        s.query("SET constraint_exclusion = off").unwrap();
        let all = ask(&mut s, &of);
        s.query("RESET constraint_exclusion").unwrap();
        if got != [valid, rows] || all != rows {
            wrong.push(format!("{table}: valid {}, {} rows found, {all} with every child read", got[0], got[1]));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Whatever compares otherwise since index key format 6: no constraint is VALID over a row that breaks it, no domain refuses a value
/// that is stored under it, and a query by a partition key finds what a look at every partition finds. (By a built-in function that is
/// called by its name, as a user's own, or by a user's operator. It holds while those compare as they did, too: what changes that has
/// to be doubted by the upgrade, `old_defs::Calls::theirs`.)
#[test]
fn no_constraint_stays_valid_over_a_row_that_breaks_it() {
    let dir = unpack("old_called");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let mut wrong = Vec::new();
    for (table, check) in [("named", "text_lt(d, 'b')"), ("own", "mine(d, 'b')"), ("oper", "d ### 'b'"), ("gen", "case when text_lt(d, 'b') then 1 else 2 end = 1")] {
        let valid = ask(&mut s, &format!("SELECT convalidated FROM pg_constraint WHERE conname = 'k' AND conrelid = '{table}'::regclass"));
        let breaking = ask(&mut s, &format!("SELECT count(*) FROM {table} WHERE NOT ({check})"));
        if valid == "true" && breaking != "0" {
            wrong.push(format!("{table}: VALID, {breaking} rows break it"));
        }
    }
    if ask(&mut s, "SELECT convalidated FROM pg_constraint WHERE conname = 'kd'") == "true" {
        for value in ["Z", "a"] {
            if ask(&mut s, &format!("SELECT '{value}'::text::dn IS NOT NULL")) != "true" {
                wrong.push(format!("domain dn: VALID, refuses {value}"));
            }
        }
    }
    let by_key = "SELECT count(*) FROM keyed WHERE NOT text_lt(d, 'b')";
    let pruned = ask(&mut s, by_key);
    s.query("SET enable_partition_pruning = off").unwrap();
    let all = ask(&mut s, by_key);
    if pruned != all {
        wrong.push(format!("keyed: {pruned} rows by the key, {all} in all partitions"));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Older builds called what fits best at each use, also what was made after the definition. Each means what it was made with
/// again, and what the other computed is not taken for its: indexes and partitions find the rows, a unique index refuses a
/// duplicate, and a CHECK that a row breaks is NOT VALID.
#[test]
fn what_was_called_since_a_definition_was_made_is_looked_at() {
    let dir = unpack("old_later");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let wrong = differing(&mut s, "old_later_use.out");
    assert!(wrong.is_empty(), "{wrong}");
    let valid = "SELECT string_agg(conname || ' ' || convalidated, ', ' ORDER BY conname) FROM pg_constraint WHERE contype = 'c' AND conrelid <> 0";
    assert_eq!(ask(&mut s, valid), "breaks false, holds true");
}

/// The same when what a definition was made with is gone, dropped or under another name: it means the newer function, and what
/// is stored may still be the older one's.
#[test]
fn what_was_replaced_since_a_definition_was_made_is_looked_at() {
    let dir = unpack("old_replaced");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let wrong = differing(&mut s, "old_replaced_use.out");
    assert!(wrong.is_empty(), "{wrong}");
}

/// Two collations of one name, which older builds took for the first of them: each definition means its own, and what was
/// computed under the other is looked at: a CHECK that a row breaks is NOT VALID, those that hold stay valid.
#[test]
fn collations_of_one_name_are_each_its_own() {
    let dir = unpack("old_namesakes");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let wrong = differing(&mut s, "old_namesakes_use.out");
    assert!(wrong.is_empty(), "{wrong}");
    let valid = "SELECT string_agg(conname || ' ' || convalidated, ', ' ORDER BY conname) FROM pg_constraint WHERE contype = 'c' AND conrelid <> 0";
    assert_eq!(ask(&mut s, valid), "breaks false, first true, holds true");
}

/// Older builds stored a user's aggregate by its bare name and found it by the path of whoever used the view: citext's `max`,
/// one on its owner's path, and, in a superuser's view, another role's in `public` (made after it). The first two stay.
#[test]
fn users_aggregates_are_found_on_the_owners_path() {
    let dir = unpack("old_aggregates");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let wrong = differing(&mut s, "old_aggregates_use.out");
    assert!(wrong.is_empty(), "{wrong}");
}

/// The process `half_an_upgrade` starts: it dies after two indexes of the upgrade of the directory in the environment.
#[test]
fn dies_half_way_through_an_upgrade() {
    let Ok(dir) = std::env::var("ROLL_TEST_HALF_UPGRADE") else { return };
    let engine = open(dir.as_ref());
    pg_engine::engine::INDEX_UPGRADE_STOP.store(2, std::sync::atomic::Ordering::Relaxed);
    if engine.connect(2, "postgres", "postgres", "t").err().is_some_and(|e| e.message == "the index key upgrade was stopped") {
        std::process::abort();
    }
}

/// Whether the upgrade of `dir` was killed half way (false: it got to the end).
fn half_an_upgrade(dir: &Path) -> bool {
    let me = std::env::current_exe().unwrap();
    let out = std::process::Command::new(me).args(["dies_half_way_through_an_upgrade", "--exact"]).env("ROLL_TEST_HALF_UPGRADE", dir).output().unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert!(out.status.signal() == Some(6) || out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    !out.status.success()
}

/// Older builds kept a collation by its bare name, in columns, keys, domains and attributes (`old_collations`). It is what
/// they took the name for, whatever is renamed or moved from then on, and what was built in the order of another collation
/// is built again: also when the first upgrade was killed after two indexes.
#[test]
fn collations_kept_by_name_are_themselves() {
    for killed in [0, 1, 3] {
        let dir = unpack("old_collations");
        for _ in 0..killed {
            assert!(half_an_upgrade(dir.path()));
        }
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        // `c` was y.c for the last build (x.c is called c2 since), `r` nobody's: the default one. An index finds what the table has.
        assert_eq!(ask(&mut s, "select string_agg(a.attrelid::regclass::text || ' ' || coalesce(c.collnamespace::regnamespace || '.' || c.collname, '-'), ', ' order by a.attrelid::regclass::text, attnum) \
            from pg_attribute a left join pg_collation c on c.oid = a.attcollation where a.attrelid in ('u'::regclass, 'w'::regclass, 'rp'::regclass) and a.attcollation <> 0"), "rp y.c, u y.c, u pg_catalog.default, w y.c");
        assert_eq!(ask(&mut s, "select indexrelid::regclass::text from pg_index where not indisvalid"), "");
        for (q, want) in [("w where k = 'b1'", "0"), ("w where k = 'B1'", "3"), ("w where k > 'm'", "210"), ("u where k = 'b'", "0"), ("rp where k = 'A'", "1"), ("rp where k > 'm'", "2")] {
            for off in ["enable_seqscan", "enable_indexscan, enable_indexonlyscan, enable_bitmapscan"] {
                for x in off.split(", ") {
                    s.query(&format!("set {x} = off")).unwrap();
                }
                assert_eq!(ask(&mut s, &format!("select count(*)::text from {q}")), want, "{q} without {off}");
                s.query("reset all").unwrap();
            }
        }
        assert_eq!(ask(&mut s, "insert into u values (4, 'a', 'x')"), "duplicate key value violates unique constraint \"u_pkey\"");
        let wrong = differing(&mut s, "old_collations_use.out");
        assert!(wrong.is_empty(), "killed {killed} times: {wrong}");
    }
}

/// What depended on the sessions of an older build: an aggregate of another role's that is the only one of its name goes on
/// being used; an index or a partition key over a literal that every session read in its own time zone is built again, or
/// its rows looked at; bodies whose DELETE, UPDATE or MERGE has a NATURAL join print; one that nobody can tell the meaning of
/// is printed within its frame, or a dump's restore would run its statements.
#[test]
fn what_older_sessions_decided_is_settled_once() {
    let dir = unpack("old_sessions");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("set timezone = 'America/New_York'; set datestyle = 'ISO, DMY'").unwrap();
    assert_eq!(ask(&mut s, "select indexrelid::regclass::text from pg_index where not indisvalid"), "");
    for q in ["t where ts > '2026-05-31 21:00'::timestamptz and id > 0", "t where d >= '05/03/2026'::date and id > 0", "t where ts - '2026-06-01 00:00'::timestamptz = interval '3 hours'", "pl where ts > '2026-05-31 21:00'::timestamptz"] {
        let mut found = Vec::new();
        for off in ["enable_seqscan", "enable_indexscan", "enable_partition_pruning"] {
            s.query(&format!("set {off} = off")).unwrap();
            if off == "enable_indexscan" {
                s.query("set enable_bitmapscan = off; set enable_indexonlyscan = off").unwrap();
            }
            found.push(ask(&mut s, &format!("select count(*)::text from {q}")));
            s.query("reset enable_seqscan; reset enable_indexscan; reset enable_bitmapscan; reset enable_indexonlyscan; reset enable_partition_pruning").unwrap();
        }
        assert!(found.iter().all(|n| *n == found[0]) && found[0] != "0", "{q}: {found:?}");
    }
    let body = ask(&mut s, "select pg_get_function_sqlbody('f2'::regproc)");
    assert!(body.starts_with("BEGIN ATOMIC\n") && body.ends_with(";\nEND") && body.contains("can''t be told what it means"), "{body}");
    let wrong = differing(&mut s, "old_sessions_use.out");
    assert!(wrong.is_empty(), "{wrong}");
}

/// Whose object a stored name means when another role has put one that fits better beside it: its owner's or a superuser's
/// first, of several of those the one that fits best; another role's if there is no other; one of two other roles' is nobody's
/// to choose. What an older build read from the clock at each use goes on doing so. A CHECK over a literal that the sessions
/// took otherwise is valid again only if the rows agree.
#[test]
fn an_owners_objects_come_before_what_fits_better() {
    let dir = unpack("old_choices");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let wrong = differing(&mut s, "old_choices_use.out");
    assert!(wrong.is_empty(), "{wrong}");
    // Nobody gets rows by a policy whose meaning is open, and nobody none in silence.
    for q in ["select count(*) from app.p4", "delete from app.p4", "insert into app.p4 values (3, 'oc_u', 'x')", "select * from app.v4"] {
        let e = s.query(&format!("set role oc_u; {q}")).unwrap_err();
        assert!(e.code == "55000" && e.detail.as_deref().is_some_and(|d| d.contains("oc_x") && d.contains("oc_y") && d.contains("OWNER TO")), "{q}: {e:?}");
    }
    s.query("reset role; set search_path = app, public").unwrap();
    let shown = ask(&mut s, "select string_agg(attname || ' ' || pg_get_expr(adbin, adrelid), ', ' order by attnum) from pg_attrdef join pg_attribute on attrelid = adrelid and attnum = adnum where adrelid = 'n'::regclass");
    assert_eq!(shown, "a now(), b CURRENT_DATE, c ((CURRENT_DATE - 1))::timestamp without time zone, e ('tomorrow 08:00'::text)::timestamp with time zone, w 'now'::text");
    s.query("begin; insert into n (id) values (2)").unwrap();
    assert_eq!(ask(&mut s, "select a = now() and b = current_date and c = current_date - 1 and e = (current_date + 1) + time '08:00' and w = 'now' from n where id = 2"), "true");
    assert_eq!(ask(&mut s, "select a = now() and b = current_date and w = 'now' from nv"), "true");
    assert_eq!(ask(&mut s, "select nf() = current_date + 1 and current_date::nd = current_date"), "true");
    s.query("rollback").unwrap();
    assert_eq!(ask(&mut s, "insert into n (id, d) values (3, current_date + 2)"), "new row for relation \"n\" violates check constraint \"n_d_check\"");
    assert_eq!(ask(&mut s, "select conname::text, convalidated from pg_constraint where conname in ('wide', 'fits', 'n_d_check') order by 1"), "fits|true,n_d_check|true,wide|false");
}

/// An index or a view whose meaning is gone, or a rule a body can't write past, takes nothing else with it: once it is
/// made again, all that stood beside it is as it was.
#[test]
fn what_cannot_be_told_takes_nothing_else_with_it() {
    let dir = unpack("old_neighbours");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    // Nothing of a role's ran with the rights of the engine's own session: not a CHECK's function, nor a domain's of a literal.
    // (The owner's did, for a CHECK that is looked at.)
    assert_eq!(ask(&mut s, "select bool_or(super), count(*) > 0 from ya.ran"), "false|true");
    let wrong = differing(&mut s, "old_neighbours_use.out");
    assert!(wrong.is_empty(), "{wrong}");
    // A CHECK computed with a function, or a virtual column, whose literal the sessions took otherwise: valid if its rows agree.
    assert_eq!(ask(&mut s, "select conname::text, convalidated from pg_constraint where conname in ('lc_not', 'lf_fits', 'lv_not', 'wt_who') order by 1"), "lc_not|false,lf_fits|true,lv_not|false,wt_who|true");
    // psql ends a body where it has counted as many ends as begins and cases, names or not, and sends what follows by itself:
    // one nobody can tell the meaning of has nothing in it to count, or to send.
    // A word stays one, the time beside it is that of each use.
    assert_eq!(ask(&mut s, "insert into nwd default values returning a, b = now(), c"), "now|true|now|t");
    assert_eq!(ask(&mut s, "insert into cw (id) values (2) returning lower(r) = now(), a[1] = now(), (c).a = now()"), "true|true|true");
    // What its owner made since isn't taken in silence for another role's that was there first.
    let e = s.query("select * from ya.vy").unwrap_err();
    assert!(e.code == "55000" && e.detail.as_deref().is_some_and(|d| d.contains("nb_x") && d.contains("since")), "{e:?}");
    // (In this directory as in any other: the views over its built-in domains.)
    let views = ask(&mut s, "select string_agg(viewname, ' ') from pg_views where schemaname = 'information_schema'");
    let refused: Vec<&str> = views.split(' ').filter(|v| s.query(&format!("table information_schema.{v}")).is_err()).collect();
    assert!(views.split(' ').count() > 50 && refused.is_empty(), "{refused:?}");
    let shown = ask(&mut s, "select pg_get_function_sqlbody('hz'::regproc)");
    let text = shown.strip_prefix("BEGIN ATOMIC\n SELECT NULL::boolean WHERE (").and_then(|t| t.strip_suffix("'::text)::boolean;\nEND"));
    let text = text.map(|t| t.trim_start_matches('E').strip_prefix('\'').unwrap_or("'"));
    assert!(text.is_some_and(|t| t.contains("a()") && !t.replace("\'\'", "").contains('\'')), "{shown}");
}

#[test]
fn an_older_database_answers_as_when_its_definitions_were_made() {
    let dir = unpack("old_defs");
    let engine = open(dir.path());
    // A view a transaction prepared by the older build made: nothing would say what its names mean. That build has to
    // finish it first.
    let e = engine.connect(1, "postgres", "postgres", "t").err().unwrap();
    assert!(e.code == "55000" && e.message.contains("prepared transactions: \"late\""), "{e:?}");
    engine.rollback_prepared_for_test("postgres", "late").unwrap();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let wrong = differing(&mut s, "old_defs_use.out");
    assert!(wrong.is_empty(), "{wrong}");
    // Nothing shows how definitions are kept: no catalog has a mark of the engine's own (a NUL) or a table.
    let all = "select oid::regclass::text from pg_class where relkind in ('r', 'v') and relnamespace in ('pg_catalog'::regnamespace, 'information_schema'::regnamespace) order by 1";
    let catalogs: Vec<String> = ask(&mut s, all).split(',').map(str::to_string).collect();
    assert!(catalogs.len() > 150, "{catalogs:?}");
    for c in catalogs {
        let rows = ask(&mut s, &format!("select x::text from {c} x"));
        for mark in ["\0", "\"uses\"", "\"answers\"", "Routine {"] {
            assert!(!rows.contains(mark), "{c} shows {mark:?}: {}", rows.split(',').find(|r| r.contains(mark)).unwrap());
        }
    }
}

fn ask_one(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Int8(i) => i.to_string(),
        Value::Int4(i) => i.to_string(),
        v => format!("{v:?}"),
    }
}
