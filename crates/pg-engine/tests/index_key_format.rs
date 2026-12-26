//! Indexes whose NULLS FIRST / LAST isn't their direction's default changed their key
//! encoding (index key format 1): a database from before is brought up to date when it is
//! first opened, its affected indexes rebuilt.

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
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: Vec::new(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        settings: Vec::new(),
    })
    .unwrap()
}

fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    let r = s.query(sql).unwrap();
    r.last()
        .unwrap()
        .rows
        .iter()
        .map(|row| format!("{:?}", row[0]))
        .collect()
}

const ORDERED: [(&str, &str); 2] = [
    ("SELECT f1 FROM t ORDER BY f1 DESC NULLS LAST", "desc"),
    ("SELECT f1 FROM t ORDER BY f1 NULLS FIRST", "asc"),
];

fn ordered(s: &mut Session) -> Vec<Vec<String>> {
    s.query("SET enable_seqscan = off; SET enable_sort = off; SET enable_bitmapscan = off")
        .unwrap();
    ORDERED.iter().map(|(q, _)| rows(s, q)).collect()
}

#[test]
fn null_ordering_index_keys_are_upgraded() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let expected = {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE t (f1 int); \
             INSERT INTO t VALUES (42), (3), (NULL), (10), (NULL), (1); \
             CREATE INDEX t_desc ON t (f1 DESC NULLS LAST); \
             CREATE INDEX t_asc ON t (f1 ASC NULLS FIRST)",
        )
        .unwrap();
        // The scans use the indexes.
        let plan = rows(&mut s, "SET enable_seqscan = off; SET enable_sort = off; EXPLAIN (COSTS OFF) SELECT f1 FROM t ORDER BY f1 DESC NULLS LAST");
        assert!(plan.iter().any(|l| l.contains("Index Only Scan")), "{plan:?}");
        ordered(&mut s)
    };
    assert_eq!(expected[0].last().unwrap(), "Null");
    assert_eq!(expected[1].first().unwrap(), "Null");
    assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), pg_engine::storage::keys::INDEX_KEY_FORMAT);

    // As a database written by a build from before the format: legacy keys, format 0.
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), 0);
    engine.shutdown();
    drop(engine);

    // Opened again: the first session upgrades it.
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), pg_engine::storage::keys::INDEX_KEY_FORMAT);
    assert_eq!(ordered(&mut s), expected);
    // Writes after the upgrade keep the order.
    s.query("INSERT INTO t VALUES (NULL), (7)").unwrap();
    let after = ordered(&mut s);
    assert_eq!(after[0].last().unwrap(), "Null");
    assert_eq!(after[1].first().unwrap(), "Null");
    assert_eq!(after[0].len(), 8);
}

#[test]
fn legacy_keys_misorder_nulls() {
    // The legacy encoding (what the upgrade repairs) puts the NULLs on the wrong end.
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    pg_engine::storage::keys::with_legacy_index_keys(|| {
        s.query(
            "CREATE TABLE t (f1 int); \
             INSERT INTO t VALUES (42), (NULL), (1); \
             CREATE INDEX t_desc ON t (f1 DESC NULLS LAST)",
        )
        .unwrap();
    });
    s.query("SET enable_seqscan = off; SET enable_sort = off; SET enable_bitmapscan = off")
        .unwrap();
    let q = "SELECT f1 FROM t ORDER BY f1 DESC NULLS LAST";
    // (A checked build stops at rows that aren't in the order their scan claims, `exec/widths.rs`.)
    if cfg!(debug_assertions) {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rows(&mut s, q)));
        let e = r.expect_err("rows out of order pass the check");
        let e = e.downcast_ref::<String>().expect("a message");
        assert!(e.starts_with("a node's rows aren't in the order it claims"), "{e}");
        return;
    }
    let r = rows(&mut s, q);
    assert_eq!(r.first().unwrap(), "Null", "{r:?}");
}

/// Format 2: an index on a column under a collation that doesn't sort by bytes (ICU) is
/// keyed by its sort keys, in the collation's order; one written in byte order is rebuilt.
#[test]
fn collated_index_keys_are_upgraded() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let q = "SELECT s FROM c ORDER BY s";
    let unique = "INSERT INTO n VALUES ('ABC')";
    let off = "SET enable_seqscan = off; SET enable_sort = off; SET enable_bitmapscan = off";
    let expected = {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE c (s text COLLATE \"en-x-icu\"); \
             INSERT INTO c VALUES ('b'), ('A'), ('a'), ('B'), ('_'), ('é'), ('e'); \
             CREATE INDEX c_s ON c (s); \
             CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
             CREATE TABLE n (s text COLLATE ci UNIQUE); \
             INSERT INTO n VALUES ('abc')",
        )
        .unwrap();
        s.query(off).unwrap();
        let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {q}"));
        assert!(plan.iter().any(|l| l.contains("Index Only Scan")), "{plan:?}");
        let r = rows(&mut s, q);
        assert_eq!(
            r.join(" "),
            r#"Text("_") Text("a") Text("A") Text("b") Text("B") Text("e") Text("é")"#
        );
        assert!(s.query(unique).is_err());
        r
    };
    // Written by a build from before: byte-order keys, format 0.
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!(
        engine.index_key_format_for_test("postgres").unwrap(),
        pg_engine::storage::keys::INDEX_KEY_FORMAT
    );
    s.query(off).unwrap();
    assert_eq!(rows(&mut s, q), expected);
    assert!(s.query(unique).is_err());
}

/// Format 3: an index on a composite column whose fields are under collations that don't
/// sort by bytes keys each field by its collation's sort keys, in record_cmp's order; one
/// written in byte order is rebuilt when the database is first opened.
#[test]
fn composite_index_keys_are_upgraded() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let ordered = "SELECT id FROM t ORDER BY c";
    let range = "SELECT id FROM t WHERE c < ROW('b', 0)::ct ORDER BY id";
    let unique = "INSERT INTO n VALUES (ROW('ABC', 1))";
    let off = "SET enable_seqscan = off; SET enable_sort = off; SET enable_bitmapscan = off";
    let ids = |s: &mut Session, q: &str| rows(s, q).join(" ");
    let expected = {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TYPE ct AS (a text COLLATE \"en-x-icu\", b int); \
             CREATE TABLE t (id int, c ct); \
             INSERT INTO t VALUES (1, ROW('b', 1)), (2, ROW('A', 1)), (3, ROW('a', 2)), (4, ROW('B', 0)), (5, ROW(NULL, 1)); \
             CREATE INDEX t_c ON t (c); \
             CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
             CREATE TYPE cn AS (a text COLLATE ci, b int); \
             CREATE TABLE n (c cn UNIQUE); \
             INSERT INTO n VALUES (ROW('abc', 1))",
        )
        .unwrap();
        s.query(off).unwrap();
        let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {ordered}"));
        assert!(plan.iter().any(|l| l.contains("Index Scan using t_c")), "{plan:?}");
        let r = (ids(&mut s, ordered), ids(&mut s, range));
        // (en-x-icu: a < A < b < B; a NULL field after a value.)
        assert_eq!(r.0, "Int4(3) Int4(2) Int4(1) Int4(4) Int4(5)");
        assert_eq!(r.1, "Int4(2) Int4(3)");
        assert!(s.query(unique).is_err());
        r
    };
    // Written by a build from before: byte-order keys, format 0.
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!(
        engine.index_key_format_for_test("postgres").unwrap(),
        pg_engine::storage::keys::INDEX_KEY_FORMAT
    );
    s.query(off).unwrap();
    assert_eq!((ids(&mut s, ordered), ids(&mut s, range)), expected);
    assert!(s.query(unique).is_err());
}

/// Format 4: a bpchar key under a collation that sorts by bytes is keyed without its trailing
/// spaces (bpcharcmp's equality): a unique index refuses 'ab  ' beside 'ab', a lookup of 'ab'
/// finds both of a plain index's, a char(n)'s index-only scan gives its value padded. One
/// written before is rebuilt when the database is first opened; a unique one that holds keys
/// equal so (a build before accepted them) is left INVALID on the keys before, still kept up
/// on them, and a REINDEX of it fails naming the key until the rows are fixed.
#[test]
fn bpchar_index_keys_are_upgraded() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let off = "SET enable_seqscan = off; SET enable_sort = off; SET enable_bitmapscan = off";
    let looked_up = "SELECT id FROM w WHERE b = 'ab' ORDER BY id";
    {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TABLE u (id int, b bpchar); CREATE UNIQUE INDEX u_b ON u (b); \
             CREATE TABLE w (id int, b bpchar, c char(5)); CREATE INDEX w_b ON w (b); CREATE UNIQUE INDEX w_c ON w (c); \
             INSERT INTO u VALUES (1, 'ab'), (2, 'cd'); \
             INSERT INTO w VALUES (1, 'ab', 'x'), (2, 'ab  ', 'y'), (3, 'ab ', 'z')",
        )
        .unwrap();
        let e = s.query("INSERT INTO u VALUES (3, 'ab  ')").unwrap_err();
        assert_eq!(e.code, "23505", "{e:?}");
        s.query(off).unwrap();
        assert_eq!(rows(&mut s, looked_up).join(" "), "Int4(1) Int4(2) Int4(3)");
        // (A row a unique index accepted under the keys before format 4.)
        pg_engine::storage::keys::with_legacy_index_keys(|| s.query("INSERT INTO u VALUES (3, 'ab  ')").unwrap());
    }
    // Written by a build from before: keys with their trailing spaces, format 0. (No session
    // until it is opened again: the first one upgrades it.)
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(3, "postgres", "postgres", "t").unwrap();
    assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), pg_engine::storage::keys::INDEX_KEY_FORMAT);
    s.query(off).unwrap();
    // The plain index and char(n)'s are rebuilt.
    assert_eq!(rows(&mut s, looked_up).join(" "), "Int4(1) Int4(2) Int4(3)");
    let ios = "SELECT c FROM w WHERE c = 'y'";
    let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {ios}"));
    assert!(plan.iter().any(|l| l.contains("Index Only Scan using w_c")), "{plan:?}");
    assert_eq!(rows(&mut s, ios), [r#"Text("y    ")"#]);
    assert_eq!(s.query("INSERT INTO w VALUES (4, 'q', 'x  ')").unwrap_err().code, "23505");
    // The unique one holding 'ab' and 'ab  ': INVALID, still kept up on the keys before (ready).
    let valid = "SELECT indisvalid FROM pg_index WHERE indexrelid = 'u_b'::regclass";
    assert_eq!(rows(&mut s, valid), ["Bool(false)"]);
    assert_eq!(rows(&mut s, "SELECT indisready FROM pg_index WHERE indexrelid = 'u_b'::regclass"), ["Bool(true)"]);
    assert_eq!(s.query("INSERT INTO u VALUES (4, 'cd')").unwrap_err().code, "23505");
    // Its REINDEX fails naming the key until the rows are fixed.
    let e = s.query("REINDEX INDEX u_b").unwrap_err();
    assert_eq!((e.code, e.message.as_str()), ("23505", "could not create unique index \"u_b\""), "{e:?}");
    assert!(e.detail.as_deref().is_some_and(|d| d.starts_with("Key (b)=(ab")), "{e:?}");
    assert_eq!(rows(&mut s, valid), ["Bool(false)"]);
    s.query("DELETE FROM u WHERE id = 3").unwrap();
    s.query("REINDEX INDEX u_b").unwrap();
    assert_eq!(rows(&mut s, valid), ["Bool(true)"]);
    assert_eq!(s.query("INSERT INTO u VALUES (5, 'ab   ')").unwrap_err().code, "23505");
    assert_eq!(rows(&mut s, "SELECT id FROM u WHERE b = 'ab '"), ["Int4(1)"]);
}

#[test]
fn a_bpchar_columns_planner_end_is_read_from_its_index() {
    // A bound past the statistics has the planner read the column's actual end
    // (get_actual_variable_range): from a format-4 index's end for bpchar, as for text, not
    // from every row. So of any type whose keys are in its order. (A column no index is on is
    // never asked for; jsonb's, keyed by its text, is still read from every row: that the count
    // sees those reads.)
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE e (k char(10), b bpchar, t time, u uuid, i inet, j jsonb); \
         INSERT INTO e SELECT 'k' || lpad(g::text, 4, '0'), 'k' || g || repeat(' ', g % 3), '00:00'::time + g * interval '1 second', \
             lpad(g::text, 32, '0')::uuid, '10.0.0.0'::inet + g, to_jsonb(1000 + g) \
           FROM generate_series(1, 1000) g; \
         ANALYZE e; \
         INSERT INTO e SELECT 'm' || g, 'm' || g, '01:00'::time + g * interval '1 second', lpad((g + 5000)::text, 32, '0')::uuid, '11.0.0.0'::inet + g, to_jsonb(5000 + g) \
           FROM generate_series(1, 100) g; \
         CREATE INDEX e_k ON e (k); CREATE INDEX e_b ON e (b DESC); CREATE INDEX e_t ON e (t); \
         CREATE INDEX e_u ON e (u); CREATE INDEX e_i ON e (i); CREATE INDEX e_j ON e (j)",
    )
    .unwrap();
    let by_rows = |s: &mut Session, conds: &[&str]| {
        let at = pg_engine::exec::scan::column_ends_by_rows_for_test();
        for q in conds {
            s.query(&format!("EXPLAIN SELECT * FROM e WHERE {q}")).unwrap();
        }
        pg_engine::exec::scan::column_ends_by_rows_for_test() - at
    };
    assert_eq!(by_rows(&mut s, &["k > 'k1000'", "k < 'k0001'", "b > 'k999'", "b < 'k1'"]), 0);
    let ends = ["t > '00:16:40'", "t < '00:00:01'", "u > '00000000000000000000000000001000'", "i > '10.0.3.232'"];
    assert_eq!(by_rows(&mut s, &ends), 0);
    assert!(by_rows(&mut s, &["j > '2000'"]) > 0);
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

/// Any format's upgrade: a unique index holding rows its rebuilt keys find equal (here strings
/// equal under a nondeterministic ICU collation, written in byte order by a build from before
/// format 2) doesn't keep the database from opening: the index is left INVALID with a warning
/// naming it, and not ready (writers don't keep up entries on the keys before: a row equal to
/// one it holds goes in), and a REINDEX of it succeeds once the duplicates are gone.
#[test]
fn a_unique_index_its_new_keys_find_duplicates_in_is_left_invalid() {
    let log = logged();
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
             CREATE TABLE n (id int, s text COLLATE ci); CREATE UNIQUE INDEX n_s ON n (s); \
             INSERT INTO n VALUES (1, 'abc')",
        )
        .unwrap();
        // (A row the index accepted under byte-order keys, before format 2.)
        pg_engine::storage::keys::with_legacy_index_keys(|| s.query("INSERT INTO n VALUES (2, 'ABC')").unwrap());
    }
    // (No session until it is opened again: the first one upgrades it.)
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(3, "postgres", "postgres", "t").unwrap();
    assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), pg_engine::storage::keys::INDEX_KEY_FORMAT);
    let valid = "SELECT indisvalid FROM pg_index WHERE indexrelid = 'n_s'::regclass";
    assert_eq!(rows(&mut s, valid), ["Bool(false)"]);
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    assert!(text.lines().any(|l| l.contains("WARN") && l.contains("index left INVALID") && l.contains("n_s")), "{text}");
    assert_eq!(rows(&mut s, "SELECT indisready FROM pg_index WHERE indexrelid = 'n_s'::regclass"), ["Bool(false)"]);
    s.query("INSERT INTO n VALUES (4, 'Abc')").unwrap();
    let e = s.query("REINDEX INDEX n_s").unwrap_err();
    assert_eq!(e.code, "23505", "{e:?}");
    s.query("DELETE FROM n WHERE id IN (2, 4)").unwrap();
    s.query("REINDEX INDEX n_s").unwrap();
    assert_eq!(rows(&mut s, valid), ["Bool(true)"]);
    assert_eq!(s.query("INSERT INTO n VALUES (3, 'Abc')").unwrap_err().code, "23505");
}
