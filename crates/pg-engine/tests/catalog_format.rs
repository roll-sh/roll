//! Catalog format 2 (round 19, agent 76): comments are a record per object instead of a list
//! in the catalog header. A database stored in format 1 is rewritten when it is first opened,
//! its comments unchanged and in pg_description's order; `Engine::downgrade_catalogs`
//! (`roll-engine --downgrade-catalog`) stores it as format 1 again; and a DDL commit writes
//! the comments of the objects it changed, not every comment.
//!
//! Catalog format 3 (round 21, agent 92): a record leaves out the fields at their default
//! values; a downgrade stores every field again, and the next open rewrites the records.

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use std::time::Duration;

fn open(dir: &std::path::Path) -> std::sync::Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 4 << 20,
        memtable_bytes: 1 << 20,
        sync: false,
        idle_close: Duration::from_secs(60),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: Vec::new(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        settings: Vec::new(),
        server_programs: false,
    })
    .unwrap()
}

fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    r.last().unwrap().rows.iter().map(|row| format!("{row:?}")).collect()
}

fn run(s: &mut Session, sql: &str) {
    for stmt in sql.split(";\n").map(str::trim).filter(|q| !q.is_empty()) {
        s.query(stmt).unwrap_or_else(|e| panic!("{stmt}: {e:?}"));
    }
}

/// Comments of every kind: tables, columns, constraints, indexes, functions, a role (shared),
/// a built-in object's hidden by an empty one, set again (a new row at the end), removed.
const SETUP: &str = "
    CREATE ROLE cr1;
    CREATE TABLE t1 (id int PRIMARY KEY, a text CHECK (a <> ''));
    CREATE TABLE t2 (id int);
    CREATE INDEX t2_id ON t2 (id);
    CREATE FUNCTION f1() RETURNS int LANGUAGE sql AS 'SELECT 1';
    COMMENT ON TABLE t1 IS 'one';
    COMMENT ON COLUMN t1.a IS 'col a';
    COMMENT ON TABLE t2 IS 'two';
    COMMENT ON INDEX t2_id IS 'index';
    COMMENT ON FUNCTION f1() IS 'fn';
    COMMENT ON ROLE cr1 IS 'a role';
    COMMENT ON FUNCTION pg_catalog.now() IS '';
    COMMENT ON TABLE t1 IS 'one again';
    COMMENT ON CONSTRAINT t1_a_check ON t1 IS 'check';
    COMMENT ON TABLE t2 IS NULL";

/// What reads comments: pg_description's user rows in their order (an index scan has them in
/// its index's, as 18.6: none here), the description functions, pg_shdescription.
fn comments(s: &mut Session) -> Vec<Vec<String>> {
    run(s, "SET enable_indexscan = off;\nSET enable_bitmapscan = off");
    vec![
        rows(s, "SELECT objoid::regclass::text, objsubid, description FROM pg_description WHERE objoid >= 16384 AND classoid = 'pg_class'::regclass"),
        rows(s, "SELECT classoid::regclass, objsubid, description FROM pg_description WHERE objoid >= 16384"),
        rows(s, "SELECT obj_description('t1'::regclass, 'pg_class'), col_description('t1'::regclass, 2), obj_description('t2'::regclass), obj_description('now()'::regprocedure::oid, 'pg_proc')"),
        rows(s, "SELECT description FROM pg_shdescription d JOIN pg_roles r ON r.oid = d.objoid WHERE r.rolname = 'cr1'"),
        rows(s, "SELECT count(*) FROM pg_description WHERE objoid = 'now()'::regprocedure"),
    ]
}

/// `Engine::downgrade_catalogs`: refused, with nothing written, while an index is in key format 5, which
/// no older build reads; here put back in the format before first.
fn downgraded(engine: &Engine) -> Vec<String> {
    let before = engine.catalog_format_for_test("postgres").unwrap();
    let e = engine.downgrade_catalogs().unwrap_err();
    assert!(e.code == "55000" && e.message.contains("\"postgres\"") && e.message.contains("pg_dumpall"), "{e:?}");
    assert_eq!(engine.catalog_format_for_test("postgres").unwrap(), before);
    for db in ["postgres", "template1", "template0"] {
        engine.downgrade_index_keys_for_test(db).unwrap();
    }
    engine.downgrade_catalogs().unwrap()
}

#[test]
fn comments_upgrade_from_header_and_downgrade() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let expected = {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, SETUP);
        comments(&mut s)
    };
    assert_eq!(expected[0], [r#"[Text("t1"), Int4(2), Text("col a")]"#, r#"[Text("t2_id"), Int4(0), Text("index")]"#, r#"[Text("t1"), Int4(0), Text("one again")]"#]);
    assert_eq!(expected[4], ["[Int8(0)]"]);
    let records = engine.catalog_records_for_test("postgres").unwrap();
    // Stored as format 1 had it: the comments in the header, none as records.
    assert!(downgraded(&engine).iter().any(|d| d == "postgres"));
    let downgraded = engine.catalog_records_for_test("postgres").unwrap();
    assert!(downgraded < records, "{downgraded} records after the downgrade, {records} before");
    engine.shutdown();
    drop(engine);

    // Opened again: rewritten in format 2, comments alike and in their order.
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!(comments(&mut s), expected);
    assert_eq!(engine.catalog_records_for_test("postgres").unwrap(), records);
    // A comment set after the upgrade is a new row at the end; one removed goes.
    run(&mut s, "COMMENT ON TABLE t2 IS 'two again';\nCOMMENT ON COLUMN t1.a IS NULL");
    assert_eq!(
        rows(&mut s, "SELECT objoid::regclass::text, objsubid, description FROM pg_description WHERE objoid >= 16384 AND classoid = 'pg_class'::regclass"),
        [r#"[Text("t2_id"), Int4(0), Text("index")]"#, r#"[Text("t1"), Int4(0), Text("one again")]"#, r#"[Text("t2"), Int4(0), Text("two again")]"#]
    );
    let after = comments(&mut s);
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(3, "postgres", "postgres", "t").unwrap();
    assert_eq!(comments(&mut s), after);
    engine.shutdown();
}

/// A COMMENT's commit writes that object's record (and the header), whatever the number of
/// other comments.
#[test]
fn comment_writes_dont_grow_with_the_comments() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let written = |s: &mut Session, q: &str| {
        let before = pg_engine::catalog::persist::bytes_written();
        run(s, q);
        pg_engine::catalog::persist::bytes_written() - before
    };
    let add = |s: &mut Session, from: usize, to: usize| {
        for i in from..to {
            run(s, &format!("CREATE TABLE c{i} (a int);\nCOMMENT ON TABLE c{i} IS 'a fairly long comment on table number {i}'"));
        }
    };
    add(&mut s, 0, 5);
    let small = written(&mut s, "COMMENT ON TABLE c1 IS 'changed'");
    add(&mut s, 5, 300);
    let large = written(&mut s, "COMMENT ON TABLE c2 IS 'changed'");
    assert!(large <= small + 64, "{small} catalog bytes written with 5 comments, {large} with 300");
    engine.shutdown();
}

/// The stored record of table `name` (its JSON), and the bytes of all the objects' records
/// (format 4's index records, tags from 128 on, which a downgrade deletes, left out).
fn table_record(engine: &Engine, name: &str) -> (String, usize) {
    let all = engine.catalog_record_bytes_for_test("postgres").unwrap();
    let all: Vec<_> = all.into_iter().filter(|(k, _)| k.get(8).is_some_and(|t| *t < 128)).collect();
    let bytes = all.iter().map(|(k, v)| k.len() + v.len()).sum();
    let needle = format!("\"name\":\"{name}\"");
    let rec = all
        .iter()
        .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
        .find(|v| v.contains(&needle) && v.contains("\"columns\""))
        .unwrap();
    (rec, bytes)
}

/// Format 3 records leave default values out; `downgrade_catalogs` stores every field (what
/// a format 2 or older build requires), and opening the database again stores it compactly
/// once more, the catalog alike throughout.
#[test]
fn records_leave_defaults_out_and_downgrade_whole() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let what = "SELECT a.attname, format_type(a.atttypid, a.atttypmod), a.attnotnull, a.attislocal, a.attinhcount, pg_get_expr(d.adbin, d.adrelid) FROM pg_attribute a LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum WHERE a.attrelid IN ('wide'::regclass, 'kid'::regclass) AND a.attnum > 0 ORDER BY a.attrelid, a.attnum";
    let cons = "SELECT conname, contype, convalidated, conislocal, coninhcount, condeferrable FROM pg_constraint WHERE conrelid IN ('wide'::regclass, 'kid'::regclass) ORDER BY conname";
    let expected = {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, SETUP);
        run(&mut s, "CREATE TABLE wide (a int PRIMARY KEY, b text DEFAULT 'x' COLLATE \"C\", c numeric(5,2) NOT NULL, d int[], e int UNIQUE DEFERRABLE);\nCREATE TABLE kid (f int) INHERITS (wide);\nCREATE INDEX wide_bc ON wide (b DESC NULLS LAST, c) WHERE c > 0");
        (rows(&mut s, what), rows(&mut s, cons), comments(&mut s))
    };
    let (rec, compact) = table_record(&engine, "wide");
    assert!(!rec.contains("\"dropped\"") && !rec.contains("\"identity\""), "{rec}");
    assert!(rec.contains("\"collation\":\"C\""), "{rec}");
    assert!(downgraded(&engine).iter().any(|d| d == "postgres"));
    let (rec, whole) = table_record(&engine, "wide");
    assert!(rec.contains("\"dropped\":false") && rec.contains("\"islocal\":true"), "{rec}");
    assert!(whole > compact * 3 / 2, "{whole} bytes whole, {compact} compact");
    engine.shutdown();
    drop(engine);

    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!((rows(&mut s, what), rows(&mut s, cons), comments(&mut s)), expected);
    let (rec, again) = table_record(&engine, "wide");
    assert!(!rec.contains("\"dropped\""), "{rec}");
    // (But for the sizes the indexes' rebuild wrote anew.)
    assert!(again.abs_diff(compact) < 64, "{again} bytes again, {compact} before");
    engine.shutdown();
}

/// Catalog format 4 (round 24, agent 146): a data directory a format-3 build made and
/// stopped (`tests/data/catalog_format3.tar.gz`: tables with defaults, checks, inheritance,
/// partitions, a foreign key, an expression index, a view, a materialized view, a sequence,
/// a function, a composite type and its users, row security, comments, statistics, a
/// truncated partition's file number, and 300 more tables, enough for the tables' and
/// indexes' maps to be read on demand once upgraded) opens; its catalog is rewritten with its
/// indexes, and opened again it reads alike, through DDL and more opens.
#[test]
fn a_format_3_data_directory_opens_and_upgrades() {
    let dir = tempfile::tempdir().unwrap();
    let tgz = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/catalog_format3.tar.gz");
    let st = std::process::Command::new("tar").arg("xzf").arg(tgz).arg("-C").arg(dir.path()).status().unwrap();
    assert!(st.success());
    let reads = [
        "SELECT relkind, count(*) FROM pg_class WHERE relnamespace = 's1'::regnamespace GROUP BY 1 ORDER BY 1",
        "SELECT * FROM s1.parent ORDER BY id",
        "SELECT * FROM s1.v ORDER BY id",
        "SELECT * FROM s1.mv ORDER BY id",
        "SELECT * FROM s1.part ORDER BY k",
        "SELECT p, length(big) FROM s1.ref",
        "SELECT s1.f(41), last_value FROM s1.seq",
        "SELECT inhrelid::regclass::text FROM pg_inherits WHERE inhparent IN ('s1.parent'::regclass, 's1.part'::regclass) ORDER BY 1",
        "SELECT conname, contype, pg_get_constraintdef(oid) FROM pg_constraint WHERE connamespace = 's1'::regnamespace AND conrelid IN ('s1.parent'::regclass, 's1.ref'::regclass, 's1.child'::regclass) ORDER BY 1, 3",
        "SELECT pg_get_indexdef('s1.ref_lower'::regclass), pg_get_viewdef('s1.v'::regclass)",
        "SELECT obj_description('s1.parent'::regclass, 'pg_class'), col_description('s1.parent'::regclass, 2)",
        "SELECT polname, pg_get_expr(polqual, polrelid) FROM pg_policy WHERE polrelid = 's1.ref'::regclass",
        "SELECT a.attname, pg_get_expr(d.adbin, d.adrelid) FROM pg_attribute a JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum WHERE a.attrelid = 's1.t150'::regclass",
        "SELECT count(*), count(DISTINCT c.reltype), sum(c.relnatts) FROM pg_class c WHERE c.relnamespace = 's1'::regnamespace",
        "SELECT attrelid::regclass::text, attname FROM pg_attribute WHERE atttypid = 's1.pair'::regtype OR atttypid = 's1.pair[]'::regtype ORDER BY 1, 2",
        "SELECT pg_relation_filenode('s1.part1') <> 's1.part1'::regclass::oid",
    ];
    let read_all = |s: &mut Session| reads.iter().map(|q| rows(s, q)).collect::<Vec<_>>();
    let engine = open(dir.path());
    let first = {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        read_all(&mut s)
    };
    assert_eq!(first[0].len(), 7, "{:?}", first[0]);
    assert!(first[0][5].contains("305"), "{:?}", first[0]);
    assert_eq!(first[1].len(), 3, "{:?}", first[1]);
    assert!(first[12][0].contains("d150"), "{:?}", first[12]);
    engine.shutdown();
    drop(engine);

    // Opened in format 4: the same, then DDL over relations read on demand.
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!(read_all(&mut s), first);
    run(&mut s, "CREATE TABLE s1.t301 (id int PRIMARY KEY);\nDROP TABLE s1.t7;\nALTER TABLE s1.t8 RENAME TO t8r;\nCREATE TABLE s1.child2 () INHERITS (s1.parent);\nINSERT INTO s1.child2 VALUES (4, 'd', 4.5)");
    let names = "SELECT to_regclass('s1.t7') IS NULL, to_regclass('s1.t8r') IS NOT NULL, to_regclass('s1.t8') IS NULL, (SELECT count(*) FROM s1.parent), (SELECT count(*) FROM pg_inherits WHERE inhparent = 's1.parent'::regclass)";
    let after = (read_all(&mut s), rows(&mut s, names));
    assert_eq!(after.1, ["[Bool(true), Bool(true), Bool(true), Int8(4), Int8(2)]"]);
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(3, "postgres", "postgres", "t").unwrap();
    assert_eq!((read_all(&mut s), rows(&mut s, names)), after);
    // A plain DETACH of a partition written in format 3 (its parent's column NOT NULL): the
    // match of the parent's constraints with the partition's (`detach_unmatched`) finds them.
    run(&mut s, "ALTER TABLE s1.part DETACH PARTITION s1.part1");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM pg_inherits WHERE inhrelid = 's1.part1'::regclass"), ["[Int8(0)]"]);
    engine.shutdown();
}

/// A composite type's attribute numbers and its dropped attributes (`CompositeType::attnums`,
/// `dropped`; agent 363): a type a format-3 build stored, which has neither, reads 1 to n as
/// before; an attribute dropped and one added, pg_attribute shows the dropped one under its
/// number, the others keep theirs and the new one takes the next, and the catalog, the comment
/// of the attribute that stayed and the values of the type's users read the same once the
/// database is opened again.
#[test]
fn composite_attribute_numbers_are_kept_across_opens() {
    let dir = tempfile::tempdir().unwrap();
    let tgz = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/catalog_format3.tar.gz");
    let st = std::process::Command::new("tar").arg("xzf").arg(tgz).arg("-C").arg(dir.path()).status().unwrap();
    assert!(st.success());
    let reads = [
        "SELECT attnum, attname, atttypid::regtype::text, attisdropped, col_description(attrelid, attnum) FROM pg_attribute WHERE attrelid = 's1.pair'::regclass ORDER BY attnum",
        "SELECT relnatts FROM pg_class WHERE oid = 's1.pair'::regclass",
        "SELECT objsubid, refobjid::regtype::text FROM pg_depend WHERE classid = 'pg_class'::regclass AND objid = 's1.pair'::regclass AND objsubid > 0 ORDER BY 1",
        "SELECT p::text, ps::text FROM s1.uses ORDER BY 1",
    ];
    let read_all = |s: &mut Session| reads.iter().map(|q| rows(s, q)).collect::<Vec<_>>();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let stored = read_all(&mut s);
    assert_eq!(
        stored[0],
        [r#"[Int2(1), Text("a"), Text("integer"), Bool(false), Null]"#, r#"[Int2(2), Text("b"), Text("text"), Bool(false), Null]"#],
        "a type stored without numbers"
    );
    assert_eq!(stored[1], ["[Int2(2)]"]);
    run(
        &mut s,
        "COMMENT ON COLUMN s1.pair.b IS 'the b';\nCREATE DOMAIN s1.dn AS int;\nALTER TYPE s1.pair DROP ATTRIBUTE a;\nALTER TYPE s1.pair ADD ATTRIBUTE c s1.dn;\nINSERT INTO s1.uses VALUES (ROW('new', 7), ARRAY[ROW('x', 8)::s1.pair])",
    );
    let changed = read_all(&mut s);
    assert_eq!(
        changed[0],
        [
            r#"[Int2(1), Text("........pg.dropped.1........"), Text("-"), Bool(true), Null]"#,
            r#"[Int2(2), Text("b"), Text("text"), Bool(false), Text("the b")]"#,
            r#"[Int2(3), Text("c"), Text("s1.dn"), Bool(false), Null]"#,
        ]
    );
    assert_eq!((&changed[1], &changed[2]), (&vec!["[Int2(3)]".to_string()], &vec![r#"[Int4(3), Text("s1.dn")]"#.to_string()]));
    assert!(changed[3].iter().any(|r| r.contains("(new,7)") && r.contains("(x,8)")), "{:?}", changed[3]);
    drop(s);
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!(read_all(&mut s), changed, "after the database is opened again");
    // (And the numbering goes on from there.)
    run(&mut s, "ALTER TYPE s1.pair ADD ATTRIBUTE d int");
    assert_eq!(rows(&mut s, "SELECT attnum FROM pg_attribute WHERE attrelid = 's1.pair'::regclass AND attname = 'd'"), ["[Int2(4)]"]);
    drop(s);
    engine.shutdown();
}

/// The one text value `sql` returns.
fn text(s: &mut Session, sql: &str) -> String {
    let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    let v = &r.last().unwrap().rows[0][0];
    v.as_str().unwrap_or_else(|| panic!("{sql}: {v:?}")).to_string()
}

/// Catalog format 5 (round 26, agent 173): a data directory a format-4 build made and
/// stopped (`tests/data/catalog_format4.tar.gz`, from `catalog_format4.sql`: every kind of
/// relation, with the options, row security, replica identity, persistence, partitions,
/// triggers and rules pg_class shows, and 300 more tables) opens; each relation's directory
/// record is made once and stored, and pg_class and the statistics views read as the format-4
/// build showed them (`catalog_format4.pgclass`), then alike through DDL and more opens.
/// (Debug builds check every directory record read against its entry: `reldir::check`.)
#[test]
fn a_format_4_data_directory_opens_and_upgrades() {
    let dir = tempfile::tempdir().unwrap();
    let tgz = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/catalog_format4.tar.gz");
    let st = std::process::Command::new("tar").arg("xzf").arg(tgz).arg("-C").arg(dir.path()).status().unwrap();
    assert!(st.success());
    let class = "SELECT string_agg(c::text, E'\\n' ORDER BY c.oid) FROM pg_class c WHERE c.oid >= 16384";
    let stats = "SELECT string_agg(format('%s %s %s', relid, schemaname, relname), E'\\n' ORDER BY relid) FROM pg_stat_user_tables";
    let dt = "SELECT string_agg(c.relname || ' ' || c.relkind::text, ',' ORDER BY c.relname) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r', 'p', 'v', 'm', 'S', 'i', 'I', 't') AND n.nspname = 's1'";
    // (`ref_lower`, a partial index on an expression, is rebuilt at the first login for index key
    // format 5: its file is another.)
    let same_file = |rows: &str| -> String {
        rows.lines()
            .map(|l| match l.contains(",ref_lower,") {
                true => l.split(',').enumerate().map(|(i, f)| if i == 7 { "-" } else { f }).collect::<Vec<_>>().join(",") + "\n",
                false => format!("{l}\n"),
            })
            .collect()
    };
    let want = same_file(include_str!("data/catalog_format4.pgclass"));
    let reads = |s: &mut Session| [text(s, class), text(s, stats), text(s, dt)];
    let engine = open(dir.path());
    let first = {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        // (The statistics view first: its directory read comes before pg_class's rows.)
        let st = text(&mut s, stats);
        let mut r = reads(&mut s);
        assert_eq!(r[1], st);
        assert_eq!(same_file(&r[0]), want);
        r[0].clear();
        r
    };
    engine.shutdown();
    drop(engine);

    // Opened in format 5: alike, then DDL over the stored records.
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    let mut again = reads(&mut s);
    assert_eq!(same_file(&again[0]), want);
    again[0].clear();
    assert_eq!(again, first);
    run(
        &mut s,
        "CREATE TABLE s1.t301 (id int PRIMARY KEY, x text);\nDROP TABLE s1.t7;\nALTER TABLE s1.t8 RENAME TO t8r;\nALTER TABLE s1.t9 SET UNLOGGED;\nALTER TABLE s1.t10 ENABLE ROW LEVEL SECURITY;\nALTER TABLE s1.t11 ADD CONSTRAINT c11 CHECK (id > 0);\nALTER INDEX s1.ref_lower SET (fillfactor = 90);\nALTER VIEW s1.plain RENAME TO plain2;\nALTER MATERIALIZED VIEW s1.mv SET SCHEMA public;\nCREATE INDEX t12_a ON s1.t12 (a)",
    );
    let after = reads(&mut s);
    assert!(after[2].contains("t8r r") && !after[2].contains(",t7 r,") && after[2].contains("t301_pkey i"), "{}", after[2]);
    assert!(after[0].contains("plain2") && after[1].contains(" public mv\n") && !after[1].contains(" s1 mv\n"), "{}", after[1]);
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(3, "postgres", "postgres", "t").unwrap();
    // (Its statistics view first again, then the rows: both from the stored records.)
    assert_eq!(text(&mut s, stats), after[1]);
    assert_eq!(reads(&mut s), after);
    engine.shutdown();
}

/// A build from before tables were partitioned by the hash of ranges, or by a class whose function is in C, looks
/// for their rows elsewhere: the catalog is stored in a format it refuses while there is such a table, and only then.
#[test]
fn a_table_an_older_build_would_misread_raises_the_format() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE EXTENSION citext");
    let format = |e: &Engine| e.catalog_format_for_test("postgres").unwrap();
    let base = format(&engine);
    run(&mut s, "CREATE TABLE a (k int) PARTITION BY HASH (k);\nCREATE TABLE b (k citext) PARTITION BY RANGE (k);\nCREATE TABLE c (k citext) PARTITION BY LIST (k citext_ops);\nCREATE TABLE d (k text, n numeric) PARTITION BY HASH (k, n)");
    run(&mut s, "BEGIN;\nCREATE TABLE r (k int4range) PARTITION BY HASH (k);\nROLLBACK");
    assert_eq!(format(&engine), base);
    let higher = [
        "CREATE TABLE x (k int4range) PARTITION BY HASH (k)", "CREATE TABLE x (n int, k citext) PARTITION BY HASH (n, k)", "CREATE TABLE x (k numrange[]) PARTITION BY HASH (k)",
        "CREATE TABLE x (k text COLLATE \"en-x-icu\") PARTITION BY RANGE (k text_pattern_ops)", "CREATE TABLE x (n int, k char(3)) PARTITION BY RANGE (n, k COLLATE \"en-x-icu\" bpchar_pattern_ops)",
    ];
    // (By bytes before too, or no row elsewhere for it.)
    run(&mut s, "CREATE TABLE o (k text) PARTITION BY RANGE (k text_pattern_ops);\nCREATE TABLE p (k text COLLATE \"en-x-icu\") PARTITION BY LIST (k text_pattern_ops);\nCREATE TABLE q (k varchar(5) COLLATE \"en-x-icu\") PARTITION BY HASH (k varchar_pattern_ops)");
    assert_eq!(format(&engine), base);
    // (In a database that sorts by bytes that class orders as the type does.)
    let pattern = "CREATE TABLE x (n int, k citext) PARTITION BY RANGE (n, k citext_pattern_ops)";
    run(&mut s, &format!("{pattern};\nDROP TABLE x;\nCREATE DATABASE icu LOCALE_PROVIDER icu ICU_LOCALE 'en-US' TEMPLATE template0"));
    run(&mut s, pattern);
    assert_eq!(format(&engine), base);
    run(&mut s, "DROP TABLE x");
    {
        let mut i = engine.connect(2, "icu", "postgres", "t").unwrap();
        run(&mut i, &format!("CREATE EXTENSION citext;\n{pattern}"));
        assert_eq!(engine.catalog_format_for_test("icu").unwrap(), pg_engine::catalog::persist::PLACES_FORMAT);
        // One from a build that put rows there and didn't say so is named at the first login.
        drop(i);
        engine.forget_new_places_for_test("icu").unwrap();
        engine.forget_new_places_for_test("postgres").unwrap();
        assert_eq!((engine.catalog_format_for_test("icu").unwrap(), format(&engine)), (base, base));
        let mut i = engine.connect(2, "icu", "postgres", "t").unwrap();
        drop(engine.connect(3, "postgres", "postgres", "t").unwrap());
        assert_eq!((engine.catalog_format_for_test("icu").unwrap(), format(&engine)), (pg_engine::catalog::persist::PLACES_FORMAT, base));
        run(&mut i, "DROP TABLE x");
        assert_eq!(engine.catalog_format_for_test("icu").unwrap(), base);
    }
    for (i, make) in higher.iter().enumerate() {
        run(&mut s, make);
        assert_eq!(format(&engine), pg_engine::catalog::persist::PLACES_FORMAT, "{make}");
        assert_eq!(engine.real_catalog_format_for_test("postgres").unwrap(), base, "{make}");
        // Kept across a start and other changes, and gone with the table.
        if i % 2 == 0 {
            drop(s);
            engine.shutdown();
            drop(engine);
            engine = open(dir.path());
            s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        }
        run(&mut s, "CREATE TABLE y (k int);\nDROP TABLE y");
        assert_eq!(format(&engine), pg_engine::catalog::persist::PLACES_FORMAT, "{make}");
        run(&mut s, "DROP TABLE x");
        assert_eq!(format(&engine), base, "{make}");
    }
}

/// Transactions a build prepared that named no such tables: this one's first login names those there are, and that isn't
/// another's change of a table the transaction drops or changes. No mark stays behind, and the table it made has its own.
#[test]
fn what_an_older_build_prepared_commits_after_the_tables_are_named() {
    let dir = tempfile::tempdir().unwrap();
    let open = || Engine::open(EngineOptions { data_dir: dir.path().into(), max_prepared_transactions: 5, ..Default::default() }).unwrap();
    let mut engine = open();
    let base = engine.catalog_format_for_test("postgres").unwrap();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let make = |t: &str| format!("CREATE TABLE {t} (k int4range) PARTITION BY HASH (k);\nCREATE TABLE {t}_0 PARTITION OF {t} FOR VALUES WITH (MODULUS 1, REMAINDER 0)");
    run(&mut s, &["a", "b", "c", "d"].map(make).join(";\n"));
    // (And one whose class is found by its name.)
    run(&mut s, "CREATE FUNCTION c_cmp(int, int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT btint4cmp($1, $2)';\nCREATE OPERATOR CLASS c_ops FOR TYPE int USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 c_cmp(int, int);\nCREATE TABLE e (k int) PARTITION BY RANGE (k c_ops);\nCREATE TABLE f (k int) PARTITION BY RANGE (k c_ops)");
    engine.forget_new_places_for_test("postgres").unwrap();
    for (gid, sql) in [("first", "DROP TABLE d, f"), ("drop", "DROP TABLE a, e"), ("alter","ALTER TABLE b ADD COLUMN n int"), ("undone", "DROP TABLE c")] {
        run(&mut s, &format!("BEGIN;\n{sql};\nPREPARE TRANSACTION '{gid}'"));
    }
    assert_eq!(engine.catalog_format_for_test("postgres").unwrap(), base);
    // (Twice: the tables are named by then as the transactions are read back.)
    for restart in 0..2 {
        drop(s);
        engine.shutdown();
        drop(engine);
        engine = open();
        s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        assert_eq!(engine.catalog_format_for_test("postgres").unwrap(), pg_engine::catalog::persist::PLACES_FORMAT);
        if restart == 0 {
            run(&mut s, "COMMIT PREPARED 'first'");
        }
    }
    run(&mut s, "COMMIT PREPARED 'drop';\nCOMMIT PREPARED 'alter';\nROLLBACK PREPARED 'undone';\nINSERT INTO b VALUES ('[1,2)', 1)");
    assert_eq!(rows(&mut s, "SELECT relname::text FROM pg_class WHERE relkind = 'p' ORDER BY 1"), [r#"[Text("b")]"#, r#"[Text("c")]"#]);
    run(&mut s, "DROP TABLE b");
    assert_eq!(engine.catalog_format_for_test("postgres").unwrap(), pg_engine::catalog::persist::PLACES_FORMAT);
    run(&mut s, "DROP TABLE c");
    assert_eq!(engine.catalog_format_for_test("postgres").unwrap(), base);
}

/// A directory of catalog format 6 with a table whose rows its build put where older ones don't look (`tests/data/new_places6.tar.gz` from
/// `new_places6.sql`), whose first login is cut off after each step of the upgrade: the next one does the rest. The number that makes older
/// builds refuse it never stands for the format it is in.
#[test]
fn an_upgrade_cut_off_goes_on_beside_the_refusal() {
    use pg_engine::catalog::persist::{CATALOG_FORMAT, PLACES_FORMAT};
    let tgz = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/new_places6.tar.gz");
    let formats = |e: &Engine| (e.catalog_format_for_test("postgres").unwrap(), e.real_catalog_format_for_test("postgres").unwrap());
    // (After the names, the index keys, the places.)
    for steps in [0, 1, 2] {
        let dir = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new("tar").arg("xzf").arg(tgz).arg("-C").arg(dir.path()).status().unwrap().success());
        let engine = open(dir.path());
        assert_eq!(formats(&engine), (6, 6));
        engine.upgrade_steps.store(steps, std::sync::atomic::Ordering::Relaxed);
        let cut = engine.connect(1, "postgres", "postgres", "t").err().map(|e| e.message.clone());
        assert_eq!(cut.as_deref(), Some("the upgrade was stopped"), "{steps}");
        // (The step of the names stores the table again, and names it in the same commit.)
        assert_eq!(formats(&engine), (PLACES_FORMAT, CATALOG_FORMAT), "{steps}");
        drop(engine);
        for _ in 0..2 {
            let engine = open(dir.path());
            let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
            assert_eq!(formats(&engine), (PLACES_FORMAT, CATALOG_FORMAT), "{steps}");
            let one = |s: &mut Session, q: &str| rows(s, q).join(" ");
            assert_eq!(one(&mut s, "SELECT count(*)::int, sum((SELECT count(*) FROM r b WHERE b.k = a.k))::int FROM r a"), "[Int4(30), Int4(30)]");
            assert_eq!(one(&mut s, "SELECT count(*)::int, sum(m)::int FROM v"), "[Int4(4), Int4(14)]");
            assert_eq!(one(&mut s, "SELECT n FROM r WHERE f(n) = 8"), "[Int4(7)]");
        }
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "DROP TABLE r CASCADE");
        assert_eq!(formats(&engine), (CATALOG_FORMAT, CATALOG_FORMAT), "{steps}");
    }
}
