//! Indexes whose NULLS FIRST / LAST isn't their direction's default changed their key
//! encoding (index key format 1): a database from before is brought up to date when it is
//! first opened, its affected indexes rebuilt.

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use std::time::Duration;

fn open(dir: &std::path::Path) -> std::sync::Arc<Engine> {
    open_with(dir, 0, &[])
}

fn open_prepared(dir: &std::path::Path) -> std::sync::Arc<Engine> {
    open_with(dir, 5, &[])
}

fn open_set(dir: &std::path::Path, settings: &[(&str, &str)]) -> std::sync::Arc<Engine> {
    open_with(dir, 0, settings)
}

fn open_with(dir: &std::path::Path, max_prepared_transactions: usize, settings: &[(&str, &str)]) -> std::sync::Arc<Engine> {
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
        max_prepared_transactions,
        auth_files: Default::default(),
        settings: settings.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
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
/// equal so (a build before accepted them) is left INVALID but kept up, and a REINDEX of it fails
/// naming the key until the rows are fixed.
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
    // The unique one holding 'ab' and 'ab  ': INVALID, still kept up (ready).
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
    // from every row. So of any type whose keys are in its order. (An
    // oidvector's aren't, so its end is read from every row: that the count sees those reads.)
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE TABLE e (k char(10), b bpchar, t time, u uuid, i inet, j jsonb, p oidvector); \
         INSERT INTO e SELECT 'k' || lpad(g::text, 4, '0'), 'k' || g || repeat(' ', g % 3), '00:00'::time + g * interval '1 second', \
             lpad(g::text, 32, '0')::uuid, '10.0.0.0'::inet + g, to_jsonb(1000 + g), (1000 + g)::text::oidvector \
           FROM generate_series(1, 1000) g; \
         ANALYZE e; \
         INSERT INTO e SELECT 'm' || g, 'm' || g, '01:00'::time + g * interval '1 second', lpad((g + 5000)::text, 32, '0')::uuid, '11.0.0.0'::inet + g, to_jsonb(5000 + g), (5000 + g)::text::oidvector \
           FROM generate_series(1, 100) g; \
         CREATE INDEX e_k ON e (k); CREATE INDEX e_b ON e (b DESC); CREATE INDEX e_t ON e (t); \
         CREATE INDEX e_u ON e (u); CREATE INDEX e_i ON e (i); CREATE INDEX e_j ON e (j); CREATE INDEX e_p ON e (p)",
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
    let ends = ["t > '00:16:40'", "t < '00:00:01'", "u > '00000000000000000000000000001000'", "i > '10.0.3.232'", "j > '2000'"];
    assert_eq!(by_rows(&mut s, &ends), 0);
    assert!(by_rows(&mut s, &["p > '2000'"]) > 0);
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
/// naming it, but ready (no further duplicate goes in), and a REINDEX of it succeeds once the duplicates are gone.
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
    assert_eq!(rows(&mut s, "SELECT indisready FROM pg_index WHERE indexrelid = 'n_s'::regclass"), ["Bool(true)"]);
    assert_eq!(s.query("INSERT INTO n VALUES (4, 'Abc')").unwrap_err().code, "23505");
    let e = s.query("REINDEX INDEX n_s").unwrap_err();
    assert_eq!(e.code, "23505", "{e:?}");
    s.query("DELETE FROM n WHERE id = 2").unwrap();
    s.query("REINDEX INDEX n_s").unwrap();
    assert_eq!(rows(&mut s, valid), ["Bool(true)"]);
    assert_eq!(s.query("INSERT INTO n VALUES (3, 'Abc')").unwrap_err().code, "23505");
}

/// A process killed half way through an upgrade: `half_an_upgrade` below runs this test binary
/// again for this one, with the directory in the environment. It dies after three indexes, no
/// destructor run; with no more than three left it ends.
#[test]
fn dies_half_way_through_an_upgrade() {
    let Ok(dir) = std::env::var("ROLL_TEST_HALF_UPGRADE") else { return };
    let engine = open(dir.as_ref());
    pg_engine::engine::INDEX_UPGRADE_STOP.store(3, std::sync::atomic::Ordering::Relaxed);
    let stopped = engine.connect(2, "postgres", "postgres", "t").err();
    if stopped.is_some_and(|e| e.message == "the index key upgrade was stopped") {
        std::process::abort();
    }
}

/// Whether it was killed half way (false: it got to the end).
fn half_an_upgrade(dir: &std::path::Path) -> bool {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["dies_half_way_through_an_upgrade", "--exact"])
        .env("ROLL_TEST_HALF_UPGRADE", dir)
        .output()
        .unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert!(out.status.signal() == Some(6) || out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    !out.status.success()
}

/// Format 5: enum labels, bare and inside a composite, an array or a range, are keyed in the
/// type's order, bpchar values inside another type without trailing spaces, jsonb in jsonb_cmp's
/// order. The indexes with such keys, and only those, are rebuilt when the database is first
/// opened, again when that was killed half way; a value added to the type later sorts between
/// its neighbours in them as they are.
#[test]
fn enum_nested_and_jsonb_index_keys_are_upgraded() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let off = "SET enable_seqscan = off; SET enable_sort = off; SET enable_bitmapscan = off";
    let order = |s: &mut Session, k: &str| {
        let q = format!("SELECT id FROM t ORDER BY {k}, id");
        rows(s, &q).join(" ").replace("Int4(", "").replace(')', "")
    };
    let keys = ["e", "c", "a", "r", "j", "(j -> 'k')", "b"];
    let all = |s: &mut Session| keys.iter().map(|k| order(s, k)).collect::<Vec<_>>();
    let expected = {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(
            "CREATE TYPE e AS ENUM ('z', 'm', 'a'); CREATE TYPE c AS (x e, y int); \
             CREATE TYPE r AS RANGE (subtype = e); CREATE TYPE b AS (x bpchar); \
             CREATE TABLE t (id int, e e, c c, a e[], r r, j jsonb, b b, n int, s text); \
             INSERT INTO t VALUES (1, 'a', ROW('a', 1), '{a}', '[a,a]', '{\"k\": [1, 2]}', ROW('b'), 1, 'x'), \
               (2, 'z', ROW('z', 2), '{z,a}', '[z,a]', '{\"k\": \"b\"}', ROW(E'a\\t'), 2, 'y'), \
               (3, 'm', ROW('z', 1), '{z,m}', '[z,m)', '{\"k\": 10}', ROW('a '), 3, 'w'), \
               (4, 'z', ROW('m', 0), '{m}', '[m,a)', '{\"k\": 9}', ROW('c'), 4, 'v'); \
             CREATE INDEX t_e ON t (e, id); CREATE INDEX t_c ON t (c, id); CREATE INDEX t_a ON t (a, id); \
             CREATE INDEX t_r ON t (r, id); CREATE INDEX t_j ON t (j, id); CREATE INDEX t_jk ON t ((j -> 'k'), id); \
             CREATE INDEX t_b ON t (b, id); \
             CREATE INDEX t_n ON t (n); CREATE INDEX t_s ON t (s); CREATE INDEX t_hash ON t USING hash (s); \
             CREATE TABLE x (j jsonb, e e, i int4range, n int); CREATE INDEX x_text ON x ((j ->> 'k')); CREATE UNIQUE INDEX x_e ON x (e) WHERE j IS NOT NULL; \
             CREATE INDEX x_gin ON x USING gin (j) WHERE e > 'm'; CREATE INDEX x_brin ON x USING brin (n); CREATE INDEX x_gist ON x USING gist (i) WHERE ARRAY[e] > ARRAY['m'::e]; \
             CREATE TABLE y (e e, id int); INSERT INTO y SELECT e, id FROM t; CREATE INDEX y_id ON y (id); \
             CREATE INDEX y_p ON y (id) WHERE ARRAY[e] > ARRAY['m'::e]; CREATE UNIQUE INDEX y_x ON y ((ARRAY[e] > ARRAY['m'::e]), id); \
             CREATE MATERIALIZED VIEW v AS SELECT e, id FROM t; CREATE INDEX v_e ON v (e, id); CREATE INDEX v_id ON v (id)",
        )
        .unwrap();
        // (By a sort first: the order the indexes must give.)
        let sorted = all(&mut s);
        assert_eq!(sorted[0], "2 4 3 1");
        assert_eq!(sorted[1], "3 2 4 1");
        assert_eq!(sorted[2], "3 2 4 1");
        assert_eq!(sorted[3], "3 2 4 1");
        assert_eq!(sorted[5], "2 4 3 1");
        assert_eq!(sorted[6], "3 2 1 4");
        s.query(off).unwrap();
        assert_eq!(all(&mut s), sorted);
        for (k, ix) in keys.iter().zip(["t_e", "t_c", "t_a", "t_r", "t_j", "t_jk", "t_b"]) {
            let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) SELECT id FROM t ORDER BY {k}, id"));
            assert!(plan[0].contains(&format!(" using {ix} on t")), "{plan:?}");
        }
        sorted
    };
    let mut names = engine.reencoded_indexes_for_test("postgres", 4).unwrap();
    names.sort();
    assert_eq!(
        names,
        [
            "public.t_a", "public.t_b", "public.t_c", "public.t_e", "public.t_j", "public.t_jk", "public.t_r", "public.v_e",
            "public.x_e", "public.x_text", "public.y_p", "public.y_x"
        ]
    );
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    engine.shutdown();
    drop(engine);
    // Killed after three of the indexes, twice.
    assert!(half_an_upgrade(dir.path()) && half_an_upgrade(dir.path()));
    // (No way back from there: the build before would read the rebuilt ones in the order before.)
    let engine = open(dir.path());
    let e = engine.downgrade_catalogs().unwrap_err();
    assert!(e.code == "55000" && e.message.contains("\"postgres\""), "{e:?}");
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(3, "postgres", "postgres", "t").unwrap();
    assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), pg_engine::storage::keys::INDEX_KEY_FORMAT);
    let invalid = "SELECT indexrelid::regclass::text FROM pg_index WHERE NOT indisvalid OR NOT indisready";
    assert_eq!(rows(&mut s, invalid), [""; 0]);
    s.query(off).unwrap();
    assert_eq!(all(&mut s), expected);
    // (A materialized view's; a predicate and an expression that build an array of a bare column.)
    assert_eq!(rows(&mut s, "SELECT id FROM v ORDER BY e, id"), ["Int4(2)", "Int4(4)", "Int4(3)", "Int4(1)"]);
    let built = "SELECT id FROM y WHERE ARRAY[e] > ARRAY['m'::e] AND id > 0";
    assert!(rows(&mut s, &format!("EXPLAIN (COSTS OFF) {built}"))[0].contains("using y_p on y"));
    assert_eq!(rows(&mut s, built), ["Int4(1)"]);
    assert_eq!(rows(&mut s, "SELECT id FROM y WHERE (ARRAY[e] > ARRAY['m'::e]) = true AND id > 0"), ["Int4(1)"]);
    assert_eq!(s.query("INSERT INTO y VALUES ('a', 1)").unwrap_err().code, "23505");
    // A value between two others, with the indexes as they are.
    s.query("ALTER TYPE e ADD VALUE 'x' BEFORE 'm'; ALTER TYPE e ADD VALUE 'b' BEFORE 'z'").unwrap();
    s.query("INSERT INTO t (id, e, c, a, r) VALUES (5, 'x', ROW('x', 1), '{x}', '[x,m]'), (6, 'b', ROW('b', 9), '{b,a}', '[b,x]')").unwrap();
    for (k, want) in [("e", "6 2 4 5 3 1"), ("c", "6 3 2 5 4 1"), ("a", "6 3 2 5 4 1"), ("r", "6 3 2 5 4 1")] {
        assert_eq!(order(&mut s, k), want, "{k}");
    }
    assert_eq!(rows(&mut s, "SELECT id FROM t WHERE c < ROW('m', 0)::c ORDER BY c"), ["Int4(6)", "Int4(3)", "Int4(2)", "Int4(5)"]);
    // And renamed, the rows and their keys with it.
    s.query("ALTER TYPE e RENAME VALUE 'x' TO 'a_'").unwrap();
    for (k, want) in [("e", "6 2 4 5 3 1"), ("c", "6 3 2 5 4 1"), ("r", "6 3 2 5 4 1")] {
        assert_eq!(order(&mut s, k), want, "{k}");
    }
    assert_eq!(rows(&mut s, "SELECT c::text || a::text || r::text FROM t WHERE c = ROW('a_', 1)::c"), [r#"Text("(a_,1){a_}[a_,m]")"#]);
}

/// The upgrade runs outside a statement, where the database's default collation isn't the
/// thread's: in a database under ICU, an index on a composite holding a range of text is rebuilt,
/// and a partitioned table by such a range is looked at.
#[test]
fn a_databases_own_default_collation_counts() {
    let log = logged();
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    engine
        .connect(1, "postgres", "postgres", "t")
        .unwrap()
        .query("CREATE DATABASE icu TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'en-US'")
        .unwrap();
    let q = "SELECT id FROM t ORDER BY c";
    let off = "SET enable_seqscan = off; SET enable_sort = off; SET enable_bitmapscan = off";
    let expected = {
        let mut s = engine.connect(1, "icu", "postgres", "t").unwrap();
        s.query(
            "CREATE TYPE r AS RANGE (subtype = text); CREATE TYPE c AS (r r); CREATE TABLE t (id int, c c); \
             INSERT INTO t SELECT i, ROW(r(x, NULL))::c FROM unnest(ARRAY['a', 'B', 'b', 'A', 'z']) WITH ORDINALITY u (x, i); CREATE INDEX t_c ON t (c)",
        )
        .unwrap();
        pg_engine::storage::keys::with_legacy_index_keys(|| {
            s.query(
                "CREATE TABLE icu_misplaced (r r) PARTITION BY RANGE (r); CREATE TABLE ip1 PARTITION OF icu_misplaced FOR VALUES FROM ('[B,)') TO ('[a,)'); \
                 CREATE TABLE ipd PARTITION OF icu_misplaced DEFAULT; INSERT INTO icu_misplaced VALUES ('[C,)')",
            )
            .unwrap()
        });
        let sorted = rows(&mut s, q);
        s.query(off).unwrap();
        assert_eq!(rows(&mut s, q), sorted);
        assert_eq!(sorted, ["Int4(1)", "Int4(4)", "Int4(3)", "Int4(2)", "Int4(5)"]);
        sorted
    };
    // (From format 4 too, not only from 0, which rebuilds it for its fields' collations.)
    assert_eq!(engine.reencoded_indexes_for_test("icu", 4).unwrap(), ["public.t_c"]);
    engine.downgrade_index_keys_for_test("icu").unwrap();
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "icu", "postgres", "t").unwrap();
    s.query(off).unwrap();
    assert_eq!(rows(&mut s, q), expected);
    assert_eq!(rows(&mut s, "SELECT r::text FROM icu_misplaced WHERE r = '[C,)'"), [r#"Text("[C,)")"#]);
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    assert!(text.lines().any(|l| l.contains("left in the order") && l.contains("public.icu_misplaced")), "{text}");
}

/// Arrays of the same elements and other dimensions or lower bounds are other values (array_cmp
/// compares them last): each has a key of its own since format 5, in that order. (Before, a
/// unique index took one of them and refused the others.)
#[test]
fn array_shapes_are_keys_of_their_own() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE a (id int, v int[]); CREATE TYPE w AS (v int[]); CREATE TABLE b (id int, v w)").unwrap();
    // (In array_cmp's order, as 18.6 sorts them.)
    let shapes = [
        "{}", "{1,2}", "[-1:0]={1,2}", "[2:3]={1,2}", "{{1},{2}}", "{{1,2}}", "[0:0][1:2]={{1,2}}", "[1:1][3:4]={{1,2}}", "{1,2,3}",
        "{{{1},{2}},{{3},{4}}}", "{{{1,2}},{{3,4}}}", "[2:3][1:1][1:2]={{{1,2}},{{3,4}}}", "{NULL}",
    ];
    for (i, v) in shapes.iter().enumerate() {
        s.query(&format!("INSERT INTO a VALUES ({i}, '{v}'); INSERT INTO b VALUES ({i}, ROW('{v}'))")).unwrap();
    }
    let by = |s: &mut Session, t: &str| rows(s, &format!("SELECT id FROM {t} ORDER BY v"));
    let sorted = (by(&mut s, "a"), by(&mut s, "b"));
    s.query("CREATE UNIQUE INDEX a_v ON a (v); CREATE UNIQUE INDEX b_v ON b (v)").unwrap();
    s.query("SET enable_seqscan = off; SET enable_sort = off; SET enable_bitmapscan = off").unwrap();
    assert!(rows(&mut s, "EXPLAIN (COSTS OFF) SELECT id FROM a ORDER BY v")[0].contains("a_v"));
    assert_eq!((by(&mut s, "a"), by(&mut s, "b")), sorted);
    assert_eq!(sorted.0, sorted.1);
    let at = |v: &str| shapes.iter().position(|x| *x == v).unwrap();
    let order: Vec<String> = ["{}", "[-1:0]={1,2}", "{1,2}", "[2:3]={1,2}", "[0:0][1:2]={{1,2}}", "{{1,2}}", "[1:1][3:4]={{1,2}}", "{{1},{2}}", "{1,2,3}", "{{{1,2}},{{3,4}}}", "[2:3][1:1][1:2]={{{1,2}},{{3,4}}}", "{{{1},{2}},{{3},{4}}}", "{NULL}"]
        .iter().map(|v| format!("Int4({})", at(v))).collect();
    assert_eq!(sorted.0, order);
    for (i, v) in shapes.iter().enumerate() {
        assert_eq!(rows(&mut s, &format!("SELECT id FROM a WHERE v = '{v}'")), [format!("Int4({i})")], "{v}");
        assert_eq!(s.query(&format!("INSERT INTO a VALUES (99, '{v}')")).unwrap_err().code, "23505", "{v}");
    }
}

/// A rebuild that fails doesn't keep anyone out: the index is left INVALID with a warning, the
/// others are rebuilt, and a REINDEX works once what made it fail is mended.
#[test]
fn an_index_whose_rebuild_fails_is_left_invalid() {
    let log = logged();
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let f = |d: &str| format!("CREATE OR REPLACE FUNCTION f(a jsonb, b int) RETURNS jsonb LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN to_jsonb(1 / (b - {d})); END $$");
    {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(&f("0")).unwrap();
        s.query(
            "CREATE TABLE x (j jsonb, n int); INSERT INTO x VALUES ('1', 1), ('2', 2); CREATE INDEX x_f ON x (f(j, n)); CREATE INDEX x_j ON x (j); \
             CREATE TABLE z (b bpchar[] UNIQUE); ALTER ROLE postgres SET default_transaction_read_only = on",
        )
        .unwrap();
        pg_engine::storage::keys::with_legacy_index_keys(|| {
            s.query("SET default_transaction_read_only = off; INSERT INTO z VALUES ('{a}'); INSERT INTO z VALUES ('{\"a \"}')").unwrap()
        });
        s.query(&f("1")).unwrap();
        // (Its rebuild in the format before can't succeed either.)
        s.query("DROP INDEX x_f").unwrap();
        s.query(&f("0")).unwrap();
        s.query("CREATE INDEX x_f ON x (f(j, n))").unwrap();
    }
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    {
        // (No login: the function is replaced as the old build had it when it stopped.)
        engine.without_index_upgrade_for_test("postgres", &format!("SET default_transaction_read_only = off; {}", f("1"))).unwrap();
    }
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), pg_engine::storage::keys::INDEX_KEY_FORMAT);
    let invalid = "SELECT indexrelid::regclass::text FROM pg_index WHERE NOT indisvalid ORDER BY 1";
    assert_eq!(rows(&mut s, invalid), [r#"Text("x_f")"#, r#"Text("z_b_key")"#]);
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    assert!(text.lines().any(|l| l.contains("WARN") && l.contains("x_f") && l.contains("division by zero")), "{text}");
    assert!(text.lines().any(|l| l.contains("WARN") && l.contains("z_b_key") && l.contains("new duplicates are refused")), "{text}");
    s.query("SET default_transaction_read_only = off").unwrap();
    assert_eq!(s.query("REINDEX INDEX x_f").unwrap_err().code, "22012");
    s.query(&f("0")).unwrap();
    s.query("REINDEX INDEX x_f; DELETE FROM z WHERE b::text = '{a}'; REINDEX INDEX z_b_key").unwrap();
    assert_eq!(rows(&mut s, invalid), [""; 0]);
}

/// A unique index an upgrade can't make valid lets no duplicate in unseen. One whose rows hold
/// duplicates under the new keys is kept up beside them, as 18.6 has one before its validation: new
/// ones are refused, no query and no ON CONFLICT uses it, and REINDEX makes it valid once they are
/// gone. One that can't be built at all refuses the rows it would have to check, whatever writes
/// them, after a restart too, until it is rebuilt or dropped; the rest goes on. A plain index refuses nothing.
#[test]
fn a_unique_index_an_upgrade_leaves_invalid_lets_no_duplicate_in() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let f = |d: &str| format!("CREATE OR REPLACE FUNCTION f(a int, b int) RETURNS jsonb LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN to_jsonb(a + 0 / (b - {d})); END $$");
    {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(&f("0")).unwrap();
        s.query(
            "CREATE TABLE d (id int PRIMARY KEY, j jsonb UNIQUE, n int); INSERT INTO d VALUES (1, '1', 0), (2, '2', 0); \
             CREATE TABLE c (j jsonb REFERENCES d (j)); INSERT INTO c VALUES ('1'); \
             CREATE TABLE p (k int PRIMARY KEY); INSERT INTO p VALUES (1), (2); \
             CREATE TABLE x (id int PRIMARY KEY, a int REFERENCES p ON UPDATE CASCADE, b int, n int); INSERT INTO x VALUES (1, 1, 1, 0), (2, 2, 2, 0); \
             CREATE UNIQUE INDEX x_f ON x (f(a, b)); \
             CREATE TABLE y (a int, b int); INSERT INTO y VALUES (1, 1); CREATE INDEX y_f ON y (f(a, b))",
        )
        .unwrap();
        pg_engine::storage::keys::with_legacy_index_keys(|| s.query("INSERT INTO d VALUES (3, '1.0', 0)").unwrap());
    }
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    engine.without_index_upgrade_for_test("postgres", &f("1")).unwrap();
    engine.shutdown();
    drop(engine);
    let mut engine = open(dir.path());
    let invalid = "SELECT indexrelid::regclass || ' ' || indisready FROM pg_index WHERE NOT indisvalid ORDER BY 1";
    let left = [r#"Text("d_j_key true")"#, r#"Text("x_f false")"#, r#"Text("y_f false")"#];
    for round in 0..2 {
        let mut s = engine.connect(2 + round, "postgres", "postgres", "t").unwrap();
        assert_eq!(rows(&mut s, invalid), left);
        for (q, code) in [
            ("INSERT INTO d VALUES (4, '1.00', 0)", "23505"),
            ("UPDATE d SET j = '1.000' WHERE id = 2", "23505"),
            ("INSERT INTO d VALUES (4, '1.00', 0) ON CONFLICT (j) DO NOTHING", "42P10"),
            ("INSERT INTO d VALUES (4, '1.00', 0) ON CONFLICT ON CONSTRAINT d_j_key DO NOTHING", "42P10"),
            ("INSERT INTO c VALUES ('7')", "23503"),
            ("REINDEX INDEX d_j_key", "23505"),
            ("INSERT INTO x VALUES (3, 1, 5, 0)", "55000"),
            ("INSERT INTO x SELECT 3, 1, 5, 0", "55000"),
            ("INSERT INTO x SELECT g, 1, g, 0 FROM generate_series(10, 3000) g", "55000"),
            ("CREATE TABLE c2 (j jsonb REFERENCES d (j))", "42830"),
            ("INSERT INTO x VALUES (3, 1, 5, 0) ON CONFLICT DO NOTHING", "55000"),
            ("UPDATE x SET b = 7 WHERE id = 1", "55000"),
            ("UPDATE p SET k = 9 WHERE k = 1", "55000"),
            ("MERGE INTO x USING (VALUES (9)) v (i) ON id = i WHEN NOT MATCHED THEN INSERT VALUES (i, 1, 5, 0)", "55000"),
            ("REINDEX INDEX x_f", "22012"),
        ] {
            assert_eq!(s.query(q).map(drop).map_err(|e| e.code), Err(code), "{q}");
        }
        // (A rewrite checks nothing.)
        s.query("CLUSTER d USING d_pkey").unwrap();
        assert_eq!(rows(&mut s, invalid), left);
        assert_eq!(s.query("INSERT INTO d VALUES (4, '1.00', 0)").unwrap_err().code, "23505");
        let e = s.query("INSERT INTO x VALUES (3, 1, 5, 0)").unwrap_err();
        assert!(e.message.contains("\"x_f\"") && e.detail.as_deref().is_some_and(|d| d.contains("division by zero")) && e.hint.as_deref().is_some_and(|h| h.contains("REINDEX INDEX public.x_f")), "{e:?}");
        s.query("UPDATE d SET n = n + 1; UPDATE x SET n = n + 1; INSERT INTO c VALUES ('1.0'); INSERT INTO y VALUES (1, 5)").unwrap();
        assert_eq!(rows(&mut s, "SELECT string_agg(id::text, ' ' ORDER BY id) FROM d WHERE j = '1'"), [r#"Text("1 3")"#]);
        assert_eq!(rows(&mut s, "SELECT count(*) FROM x"), ["Int8(2)"]);
        drop(s);
        engine.shutdown();
        drop(engine);
        engine = open(dir.path());
    }
    let mut s = engine.connect(9, "postgres", "postgres", "t").unwrap();
    s.query("DELETE FROM d WHERE id = 3; REINDEX INDEX d_j_key; DELETE FROM x WHERE id = 1; DROP INDEX x_f; INSERT INTO x VALUES (3, 2, 5, 0)").unwrap();
    s.query(&f("0")).unwrap();
    s.query("REINDEX INDEX y_f; INSERT INTO d VALUES (5, '5', 0) ON CONFLICT (j) DO NOTHING").unwrap();
    assert_eq!(rows(&mut s, invalid), [""; 0]);
    assert_eq!(s.query("INSERT INTO d VALUES (6, '1.0', 0)").unwrap_err().code, "23505");
}

/// An index whose rebuild fails for a reason of its own is kept as it was, valid and enforcing, where
/// none of its keys changed its form: a function that finds another only by its writers' path is common,
/// and has nothing to do with the format. Where one did, or the rebuild finds duplicates, it is marked, and
/// what it reads is found whatever it is written like: the row as a whole, a name with a quote, the
/// predicate's columns. One a failed concurrent build left is nobody's concern.
#[test]
fn an_index_the_format_doesnt_touch_outlives_a_failed_rebuild() {
    let log = logged();
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let jb = "RETURNS jsonb LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN to_jsonb(plus";
    {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(&format!(
            "CREATE TYPE e AS ENUM ('z', 'a'); CREATE TYPE er AS RANGE (subtype = e); \
             CREATE FUNCTION trim_mail(t text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN btrim(t); END $$; \
             CREATE FUNCTION plus(a int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a + 1'; \
             CREATE FUNCTION norm_pl(t text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN lower(trim_mail(t)); END $$; \
             CREATE FUNCTION norm_sql(t text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT lower(public.trim_mail(t))'; \
             CREATE FUNCTION live(t text) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN trim_mail(t) = 'live'; END $$; \
             CREATE TABLE users (id int PRIMARY KEY, email text, st text, n int); \
             CREATE UNIQUE INDEX u_pl ON users (norm_pl(email)); CREATE UNIQUE INDEX u_sql ON users (norm_sql(st), n) INCLUDE (id); CREATE UNIQUE INDEX u_live ON users (n) WHERE live(st); \
             CREATE INDEX u_plain ON users (norm_pl(email), id DESC); \
             CREATE TABLE xw (a int, \"q\"\"x\" int, c int, st text, j jsonb); CREATE FUNCTION fw(r xw) {jb}(r.a + r.c)); END $$; CREATE FUNCTION fq(x int) {jb}(x)); END $$; \
             CREATE TABLE w1 (LIKE xw); CREATE UNIQUE INDEX w1_u ON w1 (fw(ROW(a, \"q\"\"x\", c, st, j)::xw)); \
             CREATE UNIQUE INDEX xw_u ON xw (fw(xw)); CREATE TABLE xq (LIKE xw); CREATE UNIQUE INDEX xq_u ON xq (fq(\"q\"\"x\")); \
             CREATE TABLE xp (LIKE xw); CREATE UNIQUE INDEX xp_u ON xp (j) WHERE live(st); \
             CREATE FUNCTION fr(x int) RETURNS er LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN CASE plus(x) WHEN 2 THEN '[z,a]' ELSE '[z,z]' END; END $$; \
             CREATE TABLE xe (LIKE xw, EXCLUDE USING gist (fr(a) WITH =)); CREATE TABLE xc (LIKE xw); INSERT INTO xc (j) VALUES ('1'), ('1'); \
             CREATE FUNCTION single() RETURNS jsonb LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN to_jsonb(plus(1)); END $$; CREATE TABLE xo (LIKE xw); CREATE UNIQUE INDEX xo_u ON xo (single()); INSERT INTO xo VALUES (1, 1, 1, 'live', '1'); \
             CREATE FUNCTION rf(x int) RETURNS record LANGUAGE plpgsql IMMUTABLE AS $$ DECLARE r record; BEGIN SELECT x, 1 INTO r; RETURN r; END $$; \
             CREATE TABLE cmp (id int, s e, b char(3), st text, k int); \
             CREATE UNIQUE INDEX c_array ON cmp (k) WHERE ARRAY[s] > ARRAY['z'::e] AND live(st); CREATE UNIQUE INDEX c_row ON cmp (k) WHERE ARRAY[b] = ARRAY['x '::char(3)] AND live(st); \
             CREATE UNIQUE INDEX c_value ON cmp ((CASE WHEN ARRAY[s] > ARRAY['z'::e] AND live(st) THEN k END)); CREATE UNIQUE INDEX c_rec ON cmp (k) WHERE rf(id) IS NOT NULL AND live(st); \
             CREATE UNIQUE INDEX c_bare ON cmp (k) WHERE s > 'z' AND b = 'x' AND live(st); CREATE UNIQUE INDEX c_list ON cmp (k) WHERE st IN ('live', 'gone') AND st = ANY ('{{live,gone}}') AND live(st); \
             INSERT INTO cmp VALUES (1, 'a', 'x', 'live', 7), (2, 'z', 'y', 'live', 8), (3, 'a', 'x', 'gone', 7); \
             CREATE OR REPLACE FUNCTION norm_sql(t text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT lower(trim_mail(t))'"
        ))
        .unwrap();
        for t in ["xw", "w1", "xq", "xp", "xe"] {
            s.query(&format!("INSERT INTO {t} VALUES (1, 1, 1, 'live', '1'), (2, 2, 2, 'live', '2')")).unwrap();
        }
        s.query("INSERT INTO users SELECT g, ' Mail' || g || ' ', CASE WHEN g % 2 = 0 THEN 'live' ELSE 'gone' END, g FROM generate_series(1, 400) g").unwrap();
    }
    // (Built in the format before by the functions as they are: with `public` in the path.)
    engine.without_index_upgrade_for_test("postgres", "ALTER FUNCTION norm_pl SET search_path = public; ALTER FUNCTION live SET search_path = public; ALTER FUNCTION fw SET search_path = public; ALTER FUNCTION fq SET search_path = public; ALTER FUNCTION fr SET search_path = public; ALTER FUNCTION norm_sql SET search_path = public; ALTER FUNCTION single SET search_path = public").unwrap();
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    engine.without_index_upgrade_for_test("postgres", "ALTER FUNCTION norm_pl RESET ALL; ALTER FUNCTION live RESET ALL; ALTER FUNCTION fw RESET ALL; ALTER FUNCTION fq RESET ALL; ALTER FUNCTION fr RESET ALL; ALTER FUNCTION norm_sql RESET ALL; ALTER FUNCTION single RESET ALL").unwrap();
    let failed = engine.without_index_upgrade_for_test("postgres", "CREATE UNIQUE INDEX CONCURRENTLY xc_u ON xc (j)").unwrap_err();
    assert_eq!(failed.code, "23505");
    // (An upgrade looks at them by their owner's path: the owner has another by then.)
    engine.without_index_upgrade_for_test("postgres", "ALTER ROLE postgres SET search_path = pg_catalog").unwrap();
    engine.set_index_key_format_for_test("postgres", 4).unwrap();
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    s.query("ALTER ROLE postgres RESET search_path; SET search_path = public").unwrap();
    let invalid = "SELECT indexrelid::regclass::text FROM pg_index WHERE NOT indisvalid ORDER BY 1";
    assert_eq!(rows(&mut s, invalid), ["c_array", "c_rec", "c_row", "c_value", "w1_u", "xc_u", "xe_fr_excl", "xo_u", "xp_u", "xq_u", "xw_u"].map(|n| format!("Text({n:?})")));
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    // (`u_sql` is valid too, built again or not.)
    for ix in ["u_pl", "u_live", "u_plain", "c_bare", "c_list"] {
        assert!(text.lines().any(|l| l.contains("index kept as it was") && l.contains(&format!("public.{ix}")) && l.contains("trim_mail")), "{ix}: {text}");
    }
    // Kept: they enforce, take new rows, and find the old ones and the new.
    for (q, code) in [
        ("INSERT INTO users VALUES (501, 'MAIL7', 'x', 501)", "23505"),
        ("INSERT INTO users VALUES (501, 'new', ' live', 8)", "23505"),
        ("UPDATE users SET st = 'live', email = 'other' WHERE id = 3; UPDATE users SET n = 4 WHERE id = 3", "23505"),
    ] {
        assert_eq!(s.query(q).map(drop).map_err(|e| e.code), Err(code), "{q}");
    }
    s.query("INSERT INTO users VALUES (500, 'New', 'live', 500); SET enable_seqscan = off; SET enable_bitmapscan = off").unwrap();
    for (q, ix) in [
        ("SELECT count(*) FROM generate_series(1, 400) g WHERE g <> 3 AND EXISTS (SELECT FROM users WHERE norm_pl(email) = 'mail' || g)", "u_pl"),
        ("SELECT count(*) FROM generate_series(1, 400) g WHERE g <> 3 AND EXISTS (SELECT FROM users WHERE norm_sql(st) = CASE WHEN g % 2 = 0 THEN 'live' ELSE 'gone' END AND n = g)", "u_sql"),
    ] {
        let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join(" ");
        assert!(plan.contains(ix) || plan.contains("u_plain"), "{plan}");
        assert_eq!(rows(&mut s, q), ["Int8(399)"], "{ix}");
    }
    // Marked: what each reads.
    for (t, refused, free) in [
        ("xw", vec!["a = 5", "c = 5", "st = 'x'"], vec![]),
        ("w1", vec!["a = 5", "\"q\"\"x\" = 5"], vec![]),
        ("xq", vec!["\"q\"\"x\" = 5"], vec!["a = 5", "c = 5"]),
        ("xp", vec!["st = 'x'", "j = '5'"], vec!["a = 5", "\"q\"\"x\" = 5"]),
        ("xe", vec!["a = 5"], vec!["c = 5"]),
        // (Reads no column that could be named: any may matter.)
        ("xo", vec!["a = 5", "st = 'x'"], vec![]),
    ] {
        s.query(&format!("CREATE TABLE src_{t} (LIKE {t}); INSERT INTO src_{t} SELECT g, g, g, 'x', '7' FROM generate_series(10, 2000) g")).unwrap();
        for q in refused.iter().map(|x| format!("UPDATE {t} SET {x} WHERE a = 1")).chain([format!("INSERT INTO {t} SELECT * FROM src_{t}"), format!("INSERT INTO {t} TABLE src_{t} LIMIT 1")]) {
            assert_eq!(s.query(&q).map(drop).map_err(|e| e.code), Err("55000"), "{q}");
        }
        for x in free {
            s.query(&format!("BEGIN; UPDATE {t} SET {x} WHERE a = 1; ROLLBACK")).unwrap();
        }
    }
    s.query("INSERT INTO xc (j) VALUES ('1')").unwrap();
    // What the kept ones compare, they compared right before: a bare enum, a bare char(n), a list.
    assert_eq!(s.query("INSERT INTO cmp VALUES (4, 'a', 'x', 'live', 7)").unwrap_err().code, "55000");
    s.query("DROP INDEX c_array, c_rec, c_row, c_value; INSERT INTO cmp VALUES (5, 'a', 'x', 'live', 9)").unwrap();
    assert_eq!(s.query("INSERT INTO cmp VALUES (4, 'a', 'x', 'live', 7)").unwrap_err().code, "23505");
    for (p, ix) in [("s > 'z' AND b = 'x' AND live(st)", "c_bare"), ("st IN ('live', 'gone') AND st = ANY ('{live,gone}') AND live(st)", "c_list")] {
        let q = format!("SELECT string_agg(id::text, ' ' ORDER BY id) FROM cmp WHERE {p} AND k > 0");
        assert!(rows(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join(" ").contains(ix), "{ix}");
        assert_eq!(rows(&mut s, &q), [if ix == "c_bare" { r#"Text("1 5")"# } else { r#"Text("1 2 5")"# }], "{ix}");
    }
}

/// From a format before 4 a string or a char(n) an expression makes may be keyed otherwise: an index
/// whose rebuild fails is never kept then. And an error a function raises while the server stops is the
/// server's: the index is dealt with at the next start.
#[test]
fn an_index_is_not_kept_from_an_old_format_nor_judged_while_the_server_stops() {
    let log = logged();
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let f = |body: &str| format!("CREATE OR REPLACE FUNCTION public.halts(a int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN {body} RETURN a; END $$");
    {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(&f("")).unwrap();
        s.query("CREATE TABLE h (a int); INSERT INTO h VALUES (1), (2); CREATE UNIQUE INDEX h_u ON h (halts(a))").unwrap();
    }
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    engine.without_index_upgrade_for_test("postgres", &f("PERFORM pg_sleep(0.6); RAISE EXCEPTION 'going' USING ERRCODE = '57P01';")).unwrap();
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    std::thread::scope(|sc| {
        let login = sc.spawn(|| engine.connect(2, "postgres", "postgres", "t").map(drop));
        std::thread::sleep(Duration::from_millis(250));
        engine.shutdown();
        assert!(login.join().unwrap().is_err());
    });
    drop(engine);
    let said = |what: &str| String::from_utf8_lossy(&log.lock().unwrap()).lines().any(|l| l.contains("public.h_u") && l.contains(what));
    assert!(!said("index left INVALID") && !said("index kept as it was"));
    let engine = open(dir.path());
    engine.without_index_upgrade_for_test("postgres", &f("RAISE EXCEPTION 'never';")).unwrap();
    let mut s = engine.connect(3, "postgres", "postgres", "t").unwrap();
    assert!(said("index left INVALID"));
    assert_eq!(s.query("INSERT INTO h VALUES (3)").unwrap_err().code, "55000");
}

/// A unique index the upgrade to format 4 left on the bpchar keys before (duplicates under the new
/// ones) stays so through this one: INVALID, enforcing on those keys, and mended by a REINDEX. A
/// partial one, rebuilt now as every one is, is built with its duplicates.
#[test]
fn an_index_left_on_the_old_bpchar_keys_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        pg_engine::storage::keys::with_legacy_index_keys(|| {
            for t in ["b1", "b2"] {
                let part = if t == "b2" { "WHERE id > 0" } else { "" };
                s.query(&format!("CREATE TABLE {t} (id int, b bpchar); CREATE UNIQUE INDEX {t}_u ON {t} (b) {part}; INSERT INTO {t} VALUES (1, 'ab'), (2, 'ab  '), (3, 'cd ')")).unwrap();
            }
        });
    }
    for ix in ["b1_u", "b2_u"] {
        engine.leave_on_bpchar_keys_for_test("postgres", ix).unwrap();
    }
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    let state = "SELECT indexrelid::regclass || ' ' || indisvalid || ' ' || indisready FROM pg_index WHERE indrelid IN ('b1'::regclass, 'b2'::regclass) ORDER BY 1";
    assert_eq!(rows(&mut s, state), [r#"Text("b1_u false true")"#, r#"Text("b2_u false true")"#]);
    assert_eq!(s.query("INSERT INTO b1 VALUES (4, 'cd ')").unwrap_err().code, "23505");
    assert_eq!(s.query("INSERT INTO b2 VALUES (4, 'cd')").unwrap_err().code, "23505");
    assert_eq!(s.query("REINDEX INDEX b1_u").unwrap_err().code, "23505");
    s.query("DELETE FROM b1 WHERE id = 2; DELETE FROM b2 WHERE id = 2; REINDEX INDEX b1_u; REINDEX INDEX b2_u").unwrap();
    assert_eq!(rows(&mut s, state), [r#"Text("b1_u true true")"#, r#"Text("b2_u true true")"#]);
    assert_eq!(s.query("INSERT INTO b1 VALUES (4, 'cd')").unwrap_err().code, "23505");
}

/// What stands around the upgrade: another role may be called `postgres` by now, the server's settings
/// may forbid writes or give a statement a millisecond, an index's own function may raise an error of
/// the server's classes (it is that index's, nobody is kept out), autovacuum leaves the database
/// alone until then, and an upgrade killed again and again goes on where it was.
#[test]
fn an_upgrade_gets_through_whatever_is_set_around_it() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open_set(dir.path(), &[("autovacuum", "off")]);
    let f = |body: &str| format!("CREATE OR REPLACE FUNCTION public.f(a int) RETURNS jsonb LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN {body} END $$");
    let raises = |code: &str| f(&format!("RAISE EXCEPTION 'no' USING ERRCODE = '{code}';"));
    {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query(&f("RETURN to_jsonb(a);")).unwrap();
        s.query(
            "CREATE TABLE t (id int, j jsonb); INSERT INTO t SELECT g, to_jsonb(g) FROM generate_series(1, 1500) g; CREATE INDEX t_f ON t (public.f(id)); \
             CREATE ROLE other SUPERUSER LOGIN",
        )
        .unwrap();
        for i in 0..7 {
            s.query(&format!("CREATE INDEX t_{i} ON t (j, (id + {i}))")).unwrap();
        }
        let mut s = engine.connect(2, "postgres", "other", "t").unwrap();
        s.query("ALTER ROLE postgres RENAME TO boss; CREATE ROLE postgres LOGIN").unwrap();
    }
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    engine.without_index_upgrade_for_test("postgres", &raises("53100")).unwrap();
    engine.shutdown();
    drop(engine);
    // Autovacuum has work here, and leaves it until the upgrade is done.
    let engine = open_set(dir.path(), &[("autovacuum_naptime", "1")]);
    drop(engine.connect(3, "template1", "other", "t").unwrap());
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), 0);
    assert_eq!(engine.autovacuum().processed.load(std::sync::atomic::Ordering::Relaxed), 0);
    engine.shutdown();
    drop(engine);
    // Eight indexes, three at a time, one of them tried again each time.
    let killed = (0..9).take_while(|_| half_an_upgrade(dir.path())).count();
    assert!((2..5).contains(&killed), "{killed}");
    engine_is_mended(dir.path(), &f("RETURN to_jsonb(a);"));
    // And every other code of the server's state, with settings that would end the rebuild.
    for code in ["40001", "57014", "58030", "55P03"] {
        let engine = open(dir.path());
        engine.downgrade_index_keys_for_test("postgres").unwrap();
        engine.without_index_upgrade_for_test("postgres", &raises(code)).unwrap();
        engine.shutdown();
        drop(engine);
        let engine = open_set(dir.path(), &[("default_transaction_read_only", "on"), ("statement_timeout", "1"), ("event_triggers", "on")]);
        drop(engine.connect(4, "postgres", "postgres", "t").unwrap());
        engine.shutdown();
        drop(engine);
        engine_is_mended(dir.path(), &f("RETURN to_jsonb(a);"));
    }
    // Autovacuum logs in as the superuser, whatever it is called by now.
    let engine = open_set(dir.path(), &[("autovacuum_naptime", "1")]);
    let mut s = engine.connect(6, "postgres", "boss", "t").unwrap();
    s.query("INSERT INTO t SELECT g, '1' FROM generate_series(2001, 5000) g; SELECT pg_stat_force_next_flush()").unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while rows(&mut s, "SELECT autoanalyze_count > 0 FROM pg_stat_user_tables WHERE relname = 't'") != ["Bool(true)"] {
        assert!(std::time::Instant::now() < until, "autovacuum never came");
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(s);
    engine.shutdown();
}

/// The upgrade above is over, but for the index whose function raised: mended, a REINDEX works.
fn engine_is_mended(dir: &std::path::Path, function: &str) {
    let engine = open(dir);
    assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), pg_engine::storage::keys::INDEX_KEY_FORMAT);
    let mut s = engine.connect(5, "postgres", "boss", "t").unwrap();
    let invalid = "SELECT indexrelid::regclass::text FROM pg_index WHERE NOT indisvalid";
    assert_eq!(rows(&mut s, invalid), [r#"Text("t_f")"#]);
    s.query(function).unwrap();
    s.query("REINDEX INDEX t_f").unwrap();
    assert_eq!(rows(&mut s, invalid), [""; 0]);
    drop(s);
    engine.shutdown();
}

/// Data directories a build of index key format 4 (e8d5686051) wrote and stopped
/// (`tests/data/index_key_format4.tar.gz` from `index_key_format4.sql`): "postgres" with
/// prepared transactions, "other" without, "clean" with one and no index to rebuild (refused only
/// while "postgres" is: the build before, which must finish those, opens both as it starts). The one's login is refused, naming the transaction,
/// at once and with nothing written (its catalog stays in the format the build before opens);
/// the other's upgrades and works, as do its later logins. Once the transaction is gone the
/// first upgrades too.
#[test]
fn a_prepared_transaction_stops_only_its_databases_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let tgz = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/index_key_format4.tar.gz");
    assert!(std::process::Command::new("tar").arg("xzf").arg(tgz).arg("-C").arg(dir.path()).status().unwrap().success());
    let engine = open_prepared(dir.path());
    let started = std::time::Instant::now();
    for _ in 0..2 {
        let e = engine.connect(1, "postgres", "postgres", "t").err().expect("refused");
        assert_eq!(e.code, "55000", "{e:?}");
        assert!(e.message.contains(r#"prepared transactions: "p1", "p2""#), "{e:?}");
        assert!(e.hint.as_deref().is_some_and(|h| h.contains("previous build")), "{e:?}");
        let e = engine.connect(1, "clean", "postgres", "t").err().expect("refused");
        assert!(e.message.contains(r#"while database "postgres" has prepared transactions: "p1", "p2""#), "{e:?}");
    }
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(engine.catalog_format_for_test("postgres").unwrap(), 5);
    assert_eq!(engine.catalog_format_for_test("clean").unwrap(), 5);
    let off = "SET enable_seqscan = off; SET enable_sort = off; SET enable_bitmapscan = off";
    let check = |s: &mut Session| {
        s.query(off).unwrap();
        assert_eq!(rows(s, "SELECT indexrelid::regclass::text FROM pg_index WHERE NOT indisvalid"), [""; 0]);
        for (q, want) in [
            ("SELECT id FROM t ORDER BY e, id", "2 5 3 1 4"), ("SELECT id FROM t ORDER BY c, id", "2 5 3 1 4"), ("SELECT id FROM t ORDER BY j, id", "2 3 1 4 5"),
            ("SELECT id FROM mv ORDER BY e, id", "2 5 3 1 4"), ("SELECT id FROM t WHERE ARRAY[e] > ARRAY['m'::e] AND id > 0 ORDER BY id", "1 4"),
            ("SELECT id FROM arr WHERE v = '[2:3]={1,2}'", ""), ("SELECT id FROM p WHERE v = 'z'", "2"),
        ] {
            assert_eq!(rows(s, q).join(" ").replace("Int4(", "").replace(')', ""), want, "{q}");
        }
        assert_eq!(s.query("INSERT INTO arr VALUES (3, '{1,2}')").unwrap_err().code, "23505");
        s.query("INSERT INTO arr VALUES (2, '[2:3]={1,2}'); DELETE FROM arr WHERE id = 2").unwrap();
    };
    {
        let mut s = engine.connect(2, "other", "postgres", "t").unwrap();
        check(&mut s);
    }
    assert_eq!(engine.catalog_format_for_test("other").unwrap(), pg_engine::catalog::persist::CATALOG_FORMAT);
    engine.drop_prepared_for_test("postgres").unwrap();
    let mut s = engine.connect(3, "postgres", "postgres", "t").unwrap();
    check(&mut s);
    assert_eq!(engine.catalog_format_for_test("postgres").unwrap(), pg_engine::catalog::persist::CATALOG_FORMAT);
    {
        let mut c = engine.connect(4, "clean", "postgres", "t").unwrap();
        assert_eq!(rows(&mut c, "SELECT count(*) FROM plain"), ["Int8(0)"]);
        c.query("COMMIT PREPARED 'c1'").unwrap();
        assert_eq!(rows(&mut c, "SELECT count(*) FROM plain"), ["Int8(1)"]);
    }
    // (The databases a server opens as it starts, for their prepared transactions: the build
    // before, which the refusal sends the user back to, wouldn't start with an upgraded one there.)
    let registry = std::fs::read_to_string(dir.path().join("databases.json")).unwrap();
    let registry: serde_json::Value = serde_json::from_str(&registry).unwrap();
    assert!(registry.get("prepared_dbs").is_none_or(|p| p.as_array().is_some_and(|p| p.len() <= 1)), "{registry}");
}

/// Before format 5 an enum partition key compared by its labels' text: rows can be in another
/// partition than the type's order says, or bounds contradict it. The upgrade finds such tables
/// and leaves them on the order before, in which every row is found and new ones are routed; the
/// others follow the type's.
#[test]
fn partitions_in_the_labels_text_order_are_found() {
    let log = logged();
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("CREATE TYPE e AS ENUM ('a', 'z', 'm')").unwrap();
        pg_engine::storage::keys::with_legacy_index_keys(|| {
            s.query(
                "CREATE TABLE misplaced (v e) PARTITION BY RANGE (v); \
                 CREATE TABLE misplaced_1 PARTITION OF misplaced FOR VALUES FROM ('a') TO ('m'); \
                 CREATE TABLE misplaced_d PARTITION OF misplaced DEFAULT; \
                 INSERT INTO misplaced VALUES ('a'), ('z'), ('m'); \
                 CREATE TABLE crossed (v e) PARTITION BY RANGE (v); \
                 CREATE TABLE crossed_1 PARTITION OF crossed FOR VALUES FROM ('m') TO ('z'); \
                 INSERT INTO crossed VALUES ('m'); \
                 CREATE TABLE fine (v e) PARTITION BY RANGE (v); \
                 CREATE TABLE fine_1 PARTITION OF fine FOR VALUES FROM ('a') TO ('m'); \
                 CREATE TABLE fine_d PARTITION OF fine DEFAULT; \
                 INSERT INTO fine VALUES ('a'), ('m')",
            )
            .unwrap();
        });
    }
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    engine.shutdown();
    drop(engine);
    // (Opened twice: what the first found is kept.)
    for _ in 0..2 {
        let engine = open(dir.path());
        let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
        let mut at = |t: &str| rows(&mut s, &format!("SELECT DISTINCT tableoid::regclass::text FROM {t} WHERE v = 'z'"));
        assert_eq!(at("misplaced"), [r#"Text("misplaced_d")"#]);
        s.query("INSERT INTO misplaced VALUES ('z'); INSERT INTO fine VALUES ('z')").unwrap();
        let mut at = |t: &str, v: &str| {
            rows(&mut s, &format!("SELECT DISTINCT tableoid::regclass::text FROM {t} WHERE {v} ORDER BY 1"))
        };
        assert_eq!(at("misplaced", "v = 'z'"), [r#"Text("misplaced_d")"#]);
        assert_eq!(at("misplaced", "v > 'a'"), [r#"Text("misplaced_d")"#]);
        assert_eq!(at("crossed", "v >= 'm'"), [r#"Text("crossed_1")"#]);
        assert_eq!(at("fine", "v = 'z'"), [r#"Text("fine_1")"#]);
        assert_eq!(at("fine", "v < 'm'"), [r#"Text("fine_1")"#]);
        // (pg_dump's question for tables whose rows it loads through the root, getPartitioningInfo.)
        let dumped = "SELECT partrelid::regclass::text FROM pg_partitioned_table WHERE (SELECT c.oid FROM pg_opclass c JOIN pg_am a ON c.opcmethod = a.oid \
             WHERE opcname = 'enum_ops' AND opcnamespace = 'pg_catalog'::regnamespace AND amname = 'hash') = ANY(partclass) ORDER BY 1";
        assert_eq!(rows(&mut s, dumped), [r#"Text("crossed")"#, r#"Text("misplaced")"#]);
        engine.shutdown();
    }
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    let warned = |t: &str| text.lines().filter(|l| l.contains("left in the order") && l.contains(t)).count();
    assert_eq!((warned("public.misplaced"), warned("public.crossed"), warned("public.fine")), (1, 1, 0), "{text}");
}

/// What an upgrade computes of a table's, it computes as the table's owner and by the owner's search_path: an index's
/// expression and a partition key's. (By that path they were computed: a REINDEX, which has none, fails where a function finds
/// its helpers by it.) Neither runs as the superuser whose session the upgrade is.
#[test]
fn an_upgrade_runs_an_owners_functions_as_the_owner() {
    let log = logged();
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let f = |name: &str, body: &str| {
        format!("CREATE OR REPLACE FUNCTION {name}(x int) RETURNS e LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN {body} RETURN CASE x WHEN 1 THEN 'a' ELSE 'm' END; END $$; ")
    };
    {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("CREATE TYPE e AS ENUM ('a', 'z', 'm'); CREATE ROLE upg_one; CREATE ROLE upg_two").unwrap();
        s.query(&(f("one", "") + &f("two", ""))).unwrap();
        pg_engine::storage::keys::with_legacy_index_keys(|| {
            s.query(
                "CREATE TABLE p (v int) PARTITION BY RANGE (one(v)); \
                 CREATE TABLE p_1 PARTITION OF p FOR VALUES FROM ('a') TO ('m') PARTITION BY RANGE (two(v)); \
                 CREATE TABLE p_1_1 PARTITION OF p_1 FOR VALUES FROM ('a') TO ('m'); \
                 CREATE TABLE p_d PARTITION OF p DEFAULT; \
                 INSERT INTO p VALUES (1), (2); \
                 CREATE TABLE q (v int); INSERT INTO q VALUES (1), (2); CREATE INDEX q_i ON q (one(v)); \
                 CREATE FUNCTION by_one(int, int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN btint4cmp($1, $2); END $$; \
                 CREATE OPERATOR CLASS one_ops FOR TYPE int USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 by_one(int, int); \
                 CREATE TABLE o (v e, n int) PARTITION BY RANGE (v, n one_ops); \
                 CREATE TABLE o_1 PARTITION OF o FOR VALUES FROM ('a', 1) TO ('a', 5); CREATE TABLE o_2 PARTITION OF o FOR VALUES FROM ('a', 5) TO ('a', 9); \
                 INSERT INTO o VALUES ('a', 1), ('a', 8); ALTER TABLE o OWNER TO upg_one; \
                 CREATE FUNCTION by_bad(int, int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN btint4cmp($1, $2); END $$; \
                 CREATE OPERATOR CLASS bad_ops FOR TYPE int USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 by_bad(int, int); \
                 CREATE TABLE bad (v e, n int) PARTITION BY RANGE (v, n bad_ops); \
                 CREATE TABLE bad_1 PARTITION OF bad FOR VALUES FROM ('a', 1) TO ('a', 5); CREATE TABLE bad_2 PARTITION OF bad FOR VALUES FROM ('a', 5) TO ('a', 9); \
                 INSERT INTO bad VALUES ('a', 1), ('a', 8); ALTER TABLE p OWNER TO upg_one; ALTER TABLE p_1 OWNER TO upg_two; ALTER TABLE q OWNER TO upg_one",
            )
            .unwrap();
        });
        // (A statement of a session's that computes them does it by restricted names, as in PostgreSQL. `by_one` below
        // tells which path the upgrade has.)
        let only = |who: &str| {
            format!("IF current_user <> '{who}' OR current_setting('search_path') NOT IN ('\"$user\", public', 'pg_catalog, pg_temp') THEN RAISE EXCEPTION 'owner function run by % with %', current_user, current_setting('search_path'); END IF;")
        };
        s.query(&(f("one", &only("upg_one")) + &f("two", &only("upg_two")))).unwrap();
        // (An operator class's function: what it says to anybody else is wrong, and its table stays in the old order.)
        s.query("CREATE OR REPLACE FUNCTION by_one(int, int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN \
                 RETURN CASE WHEN current_user = 'upg_one' AND current_setting('search_path') = '\"$user\", public' THEN btint4cmp($1, $2) ELSE btint4cmp($2, $1) END; END $$; \
                 CREATE OR REPLACE FUNCTION by_bad(int, int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RAISE EXCEPTION 'broken comparison'; END $$").unwrap();
    }
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    let wrong: Vec<&str> = text.lines().filter(|l| l.contains("owner function run by")).collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(rows(&mut s, "SELECT indisvalid FROM pg_index WHERE indexrelid = 'q_i'::regclass"), ["Bool(true)"]);
    // (All were looked at and follow the type's order, but the one whose comparison function fails: it is as it was,
    // said so, and works once that is mended.)
    let marked = "SELECT partrelid::regclass::text FROM pg_partitioned_table WHERE array_length(partclass::oid[], 1) > partnatts";
    assert_eq!(rows(&mut s, marked), [r#"Text("bad")"#]);
    assert!(text.lines().any(|l| l.contains("public.bad") && l.contains("SQLSTATE P0001")), "{text}");
    // (Read whole, it compares nothing.)
    assert_eq!(rows(&mut s, "SELECT n FROM bad WHERE v = 'a' AND n = 8"), ["Int4(8)"]);
    assert_eq!(s.query("INSERT INTO bad VALUES ('a', 3)").unwrap_err().message, "broken comparison");
    s.query("CREATE OR REPLACE FUNCTION by_bad(int, int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN btint4cmp($1, $2); END $$").unwrap();
    assert_eq!(rows(&mut s, "INSERT INTO bad VALUES ('a', 3) RETURNING tableoid::regclass::text"), [r#"Text("bad_1")"#]);
}

/// A hash partitioned table made before `partition::KEY_HASH` keeps its rows where they are: new ones
/// follow them, and one is found wherever an equal value went. A new table's go where they belong.
#[test]
fn an_older_tables_hash_partitions_are_all_looked_at() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let table = |t: &str, ty: &str, vals: &str| {
        format!(
            "CREATE TABLE {t} (k {ty}, n int) PARTITION BY HASH (k); \
             CREATE TABLE {t}0 PARTITION OF {t} FOR VALUES WITH (MODULUS 3, REMAINDER 0); \
             CREATE TABLE {t}1 PARTITION OF {t} FOR VALUES WITH (MODULUS 3, REMAINDER 1); \
             CREATE TABLE {t}2 PARTITION OF {t} FOR VALUES WITH (MODULUS 3, REMAINDER 2); \
             INSERT INTO {t} VALUES {vals}"
        )
    };
    let text = "('b', 1), ('b  ', 2), ('B', 3), ('B ', 4), ('c', 5)";
    let range = "('[1,3)', 1), ('[2,9)', 2), ('[7,)', 3), ('empty', 4)";
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE COLLATION nd (provider = icu, locale = 'und-u-ks-level1', deterministic = false)").unwrap();
    pg_engine::storage::keys::with_legacy_index_keys(|| {
        s.query(&table("old", "bpchar COLLATE nd", text)).unwrap();
        s.query(&table("oldr", "int4range", range)).unwrap();
    });
    s.query(&table("new", "bpchar COLLATE nd", text)).unwrap();
    s.query(&table("newr", "int4range", range)).unwrap();
    drop(s);
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    let mut got = |q: &str| rows(&mut s, q);
    let spread = |t: &str| format!("SELECT count(DISTINCT tableoid) FROM {t} WHERE n < 5");
    assert_eq!(got(&spread("old")), ["Int8(2)"], "equal values apart, as they were routed");
    assert_eq!(got(&spread("new")), ["Int8(1)"]);
    assert_eq!((got(&spread("oldr")), got(&spread("newr"))), (vec!["Int8(1)".to_string()], vec!["Int8(2)".to_string()]));
    // (pg_dump loads the rows of those through the root: `partitions_in_the_labels_text_order_are_found`.)
    let dumped = "SELECT string_agg(partrelid::regclass::text, ' ' ORDER BY partrelid) FROM pg_partitioned_table WHERE array_length(partclass::oid[], 1) > partnatts";
    assert_eq!(got(dumped), [r#"Text("old oldr")"#]);
    for t in ["old", "new"] {
        got(&format!("INSERT INTO {t} VALUES ('b', 6)"));
        for v in ["'b'", "'B  '", "(SELECT 'B'::bpchar)"] {
            assert_eq!(got(&format!("SELECT string_agg(n::text, ' ' ORDER BY n) FROM {t} WHERE k = {v}")), [r#"Text("1 2 3 4 6")"#], "{t} {v}");
        }
        assert_eq!(got(&format!("SELECT count(*) FROM {t} a JOIN {t} b USING (k)")), ["Int8(26)"], "{t}");
        got(&format!("DELETE FROM {t} WHERE k = 'B'"));
        assert_eq!(got(&format!("SELECT count(*) FROM {t}")), ["Int8(1)"], "{t}");
    }
    for t in ["oldr", "newr"] {
        got(&format!("INSERT INTO {t} VALUES ('[1,3)', 5)"));
        assert_eq!(got(&format!("SELECT string_agg(n::text, ' ' ORDER BY n) FROM {t} WHERE k = '(0,2]'")), [r#"Text("1 5")"#], "{t}");
    }
    drop(s);
    engine.shutdown();
}

/// What the upgrade makes of older hash partitioned tables beside their hash: one whose enum's labels the build before
/// renamed has rows where the old labels put them, so all its partitions are read; an empty one is as a new
/// one, and so is one that is truncated.
#[test]
fn an_older_hash_table_with_renamed_labels_and_empty_ones() {
    let log = logged();
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let table = |t: &str, ty: &str| {
        format!("CREATE TABLE {t} (k {ty}, n int) PARTITION BY HASH (k); ")
            + &(0..4).map(|i| format!("CREATE TABLE {t}{i} PARTITION OF {t} FOR VALUES WITH (MODULUS 4, REMAINDER {i}); ")).collect::<String>()
    };
    {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("CREATE TYPE ren AS ENUM ('a', 'b', 'c', 'd', 'e', 'f'); CREATE TYPE kept AS ENUM ('a', 'b', 'c')").unwrap();
        pg_engine::storage::keys::with_legacy_index_keys(|| {
            s.query(&(table("r", "ren") + &table("k", "kept") + &table("none", "int4range") + &table("cut", "int4range") + &table("part", "int4range"))).unwrap();
            s.query(
                "INSERT INTO r SELECT v, 1 FROM unnest(enum_range(NULL::ren)) v; INSERT INTO k SELECT v, 1 FROM unnest(enum_range(NULL::kept)) v; \
                 INSERT INTO cut SELECT int4range(g, g + 2), g FROM generate_series(1, 20) g; INSERT INTO part SELECT int4range(g, g + 2), g FROM generate_series(1, 20) g; \
                 ALTER TYPE ren RENAME VALUE 'a' TO 'u'; ALTER TYPE ren RENAME VALUE 'b' TO 'v'; ALTER TYPE ren RENAME VALUE 'c' TO 'w'; ALTER TYPE ren RENAME VALUE 'd' TO 'x'",
            )
            .unwrap();
        });
    }
    engine.downgrade_index_keys_for_test("postgres").unwrap();
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    let mut got = |q: &str| rows(&mut s, q);
    let marked = "SELECT string_agg(partrelid::regclass::text, ' ' ORDER BY partrelid) FROM pg_partitioned_table WHERE array_length(partclass::oid[], 1) > partnatts";
    assert_eq!(got(marked), [r#"Text("r cut part")"#]);
    for v in ["u", "v", "w", "x", "e", "f"] {
        assert_eq!(got(&format!("SELECT count(*) FROM r WHERE k = '{v}'")), ["Int8(1)"], "{v}");
    }
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    assert!(text.lines().any(|l| l.contains("public.r") && l.contains("were renamed")), "{text}");
    // Emptied as a whole, or not.
    got("BEGIN; TRUNCATE cut; ROLLBACK; TRUNCATE part0, part1; SELECT 1");
    assert_eq!(got(marked), [r#"Text("r cut part")"#]);
    got("TRUNCATE cut, r; INSERT INTO r VALUES ('u', 1); SELECT 1");
    assert_eq!(got(marked), [r#"Text("part")"#]);
    for t in ["none", "cut", "part"] {
        got(&format!("DELETE FROM {t}; INSERT INTO {t} SELECT int4range(g, g + 2), g FROM generate_series(1, 20) g; SELECT 1"));
        assert_eq!(got(&format!("SELECT count(DISTINCT tableoid) > 1 FROM {t}")), [if t == "part" { "Bool(false)" } else { "Bool(true)" }], "{t}");
        assert_eq!(got(&format!("SELECT n FROM {t} WHERE k = '[7,9)'")), ["Int4(7)"], "{t}");
        let scans = got(&format!("EXPLAIN (COSTS OFF) SELECT n FROM {t} WHERE k = '[7,9)'")).iter().filter(|l| l.contains("Seq Scan")).count();
        assert_eq!(scans, if t == "part" { 4 } else { 1 }, "{t}");
    }
}

/// Partitions that a build before left without a foreign key of their table's (ALTER TABLE .. ADD COLUMN .. REFERENCES gave it to
/// the table alone): the upgrade names them in the log, once, and changes nothing.
#[test]
fn partitions_an_older_build_gave_no_foreign_key_are_named() {
    let log = logged();
    let dir = tempfile::tempdir().unwrap();
    let tgz = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/old_partition_keys.tar.gz");
    assert!(std::process::Command::new("tar").arg("xzf").arg(tgz).arg("-C").arg(dir.path()).status().unwrap().success());
    for _ in 0..2 {
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        // (p2's own partition gets the key with p2's. p3 was made after the key, and has it.)
        assert_eq!(rows(&mut s, "SELECT string_agg(conrelid::regclass::text, ' ' ORDER BY conrelid) FROM pg_constraint WHERE conname = 'gap'"), [r#"Text("\"S\".p p3")"#]);
        assert_eq!(rows(&mut s, "SELECT count(*) FROM \"S\".p WHERE d = 7"), ["Int8(2)"]);
        drop(s);
        engine.shutdown();
    }
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    let said: Vec<&str> = text.lines().filter(|l| l.contains("lack it: an older version")).collect();
    // (Keys that refer to a partitioned table are whole, but one: `whole`, `later` and `own` aren't named.)
    assert_eq!(said.len(), 2, "{text}");
    for named in ["foreign key gap of table \"S\".p: its partitions public.p1, public.p2 lack it", "foreign key \"k = 1\" of table public.odd: its partitions public.odd1 lack it"] {
        assert!(said.iter().any(|l| l.contains("WARN") && l.contains(named)), "{named}: {said:?}");
    }
}

/// Format 6: what an index's expression or predicate compares inside, it compares under another collation than before where one
/// that isn't the bytes' own is in use: such an index is built again. (The function here is replaced under the indexes, which
/// then hold what the build before would have written.) A stored generated column keeps its values, whatever its expression
/// gives now, and a warning names it.
#[test]
fn an_index_that_compares_under_a_collation_is_built_again() {
    let log = logged();
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let f = |c: &str| format!("CREATE OR REPLACE FUNCTION f(text) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT CASE {c} WHEN 'A' THEN 1 ELSE 0 END $$");
    let make = "CREATE TABLE t (z text, i int, g int GENERATED ALWAYS AS (f(z)) STORED, h int GENERATED ALWAYS AS (i + 1) STORED); \
                CREATE INDEX t_f ON t (f(z)); CREATE INDEX t_p ON t (i) WHERE f(z) = 1; CREATE INDEX t_g ON t (g); INSERT INTO t VALUES ('a', 1), ('A', 2), ('b', 3)";
    engine.connect(1, "postgres", "postgres", "t").unwrap().query("CREATE DATABASE plain").unwrap();
    for db in ["postgres", "plain"] {
        let mut s = engine.connect(1, db, "postgres", "t").unwrap();
        s.query(&f("$1")).unwrap();
        s.query(make).unwrap();
        if db == "postgres" {
            s.query("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)").unwrap();
            s.query(&f("$1 COLLATE public.ci")).unwrap();
        } else {
            s.query(&f("upper($1)")).unwrap();
        }
        drop(s);
        engine.set_index_key_format_for_test(db, 5).unwrap();
    }
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut names = engine.reencoded_indexes_for_test("postgres", 5).unwrap();
    names.sort();
    assert_eq!(names, ["public.t_f", "public.t_p"]);
    // (Nothing of a database without such a collation is touched.)
    assert_eq!(engine.reencoded_indexes_for_test("plain", 5).unwrap(), [""; 0]);
    let old = ["Int4(0)", "Int4(1)", "Int4(0)"];
    let mut s = engine.connect(2, "plain", "postgres", "t").unwrap();
    assert_eq!(rows(&mut s, "SELECT g FROM t ORDER BY i"), old);
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), pg_engine::storage::keys::INDEX_KEY_FORMAT);
    assert_eq!(rows(&mut s, "SELECT g FROM t ORDER BY i"), old);
    s.query("SET enable_seqscan = off; SET enable_sort = off; SET enable_bitmapscan = off").unwrap();
    for q in ["SELECT i FROM t WHERE f(z) = 1 ORDER BY f(z), i", "SELECT i FROM t WHERE f(z) = 1 AND i > 0 ORDER BY i"] {
        assert_eq!(rows(&mut s, q), ["Int4(1)", "Int4(2)"], "{q}");
    }
    assert_eq!(rows(&mut s, "SELECT count(*) FROM pg_index WHERE NOT indisvalid"), ["Int8(0)"]);
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    let named: Vec<&str> = text.lines().filter(|l| l.contains("stored generated columns are left as they are")).collect();
    assert!(named.len() == 1 && named[0].contains("public.t") && named[0].contains("\"g\"") && !named[0].contains("\"h\""), "{text}");
}

/// An upgrade that ended half way goes on with the indexes still INVALID where this build began it. Where a build before did, for its
/// own format, what that one has made valid is in its keys, and is built again too.
#[test]
fn an_upgrade_a_build_before_began_starts_over() {
    let current = pg_engine::storage::keys::INDEX_KEY_FORMAT;
    for (to, again) in [(0, true), (current - 1, true), (current, false)] {
        let dir = tempfile::tempdir().unwrap();
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
                 CREATE FUNCTION f(text) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT CASE $1 COLLATE public.ci WHEN 'A' THEN 1 ELSE 0 END $$; \
                 CREATE TABLE t (z text, i int); CREATE INDEX t_f ON t (f(z)); CREATE INDEX t_p ON t (i) WHERE f(z) = 1; INSERT INTO t VALUES ('a', 1), ('A', 2), ('b', 3)")
            .unwrap();
        let files = |s: &mut Session| rows(s, "SELECT pg_relation_filenode('t_f') UNION ALL SELECT pg_relation_filenode('t_p')");
        let before = files(&mut s);
        drop(s);
        engine.set_index_key_format_for_test("postgres", 5).unwrap();
        engine.begin_index_upgrade_for_test("postgres", to, "t_p").unwrap();
        engine.shutdown();
        drop(engine);
        let engine = open(dir.path());
        let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
        let after = files(&mut s);
        assert_eq!((before[0] != after[0], before[1] != after[1]), (again, true), "begun for {to}: {before:?} {after:?}");
        assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), current);
        assert_eq!(rows(&mut s, "SELECT count(*) FROM pg_index WHERE NOT indisvalid"), ["Int8(0)"]);
        s.query("SET enable_seqscan = off; SET enable_sort = off; SET enable_bitmapscan = off").unwrap();
        assert_eq!(rows(&mut s, "SELECT i FROM t WHERE f(z) = 1 AND i > 0 ORDER BY i"), ["Int4(1)", "Int4(2)"]);
        engine.shutdown();
    }
}

/// Rows a build before let into an exclusion constraint conflict under its keys now: it takes new rows and refuses further
/// conflicts, as a unique index does, and is whole again once the owner has deleted them and says REINDEX.
#[test]
fn an_exclusion_constraint_over_conflicting_rows_checks_the_new_ones() {
    let log = logged();
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE EXTENSION btree_gist; CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)").unwrap();
    s.query("CREATE FUNCTION f(text) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT $1 $$").unwrap();
    for m in ["btree", "gist"] {
        s.query(&format!("CREATE TABLE {m}_t (i int, z text, CONSTRAINT {m}_x EXCLUDE USING {m} (f(z) WITH =)); INSERT INTO {m}_t VALUES (1, 'a'), (2, 'A'), (3, 'b')")).unwrap();
    }
    s.query("CREATE OR REPLACE FUNCTION f(text) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT lower($1) $$").unwrap();
    drop(s);
    engine.set_index_key_format_for_test("postgres", 5).unwrap();
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    for m in ["btree", "gist"] {
        assert_eq!(rows(&mut s, &format!("SELECT indisvalid FROM pg_index WHERE indexrelid = '{m}_x'::regclass")), ["Bool(false)"], "{m}");
        s.query(&format!("INSERT INTO {m}_t VALUES (4, 'new')")).unwrap();
        for z in ["NEW", "B"] {
            let e = s.query(&format!("INSERT INTO {m}_t VALUES (5, '{z}')")).unwrap_err();
            assert_eq!(e.code, "23P01", "{m} {z}: {}", e.message);
        }
        assert_eq!(s.query(&format!("REINDEX INDEX {m}_x")).unwrap_err().code, "23P01", "{m}");
        s.query(&format!("DELETE FROM {m}_t WHERE i = 2; REINDEX INDEX {m}_x")).unwrap();
        assert_eq!(rows(&mut s, &format!("SELECT indisvalid FROM pg_index WHERE indexrelid = '{m}_x'::regclass")), ["Bool(true)"], "{m}");
        assert_eq!(s.query(&format!("INSERT INTO {m}_t VALUES (6, 'A')")).unwrap_err().code, "23P01", "{m}");
    }
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    for m in ["btree", "gist"] {
        let line = text.lines().find(|l| l.contains("index left INVALID") && l.contains(&format!("constraint {m}_x"))).unwrap_or_else(|| panic!("{m}: {text}"));
        assert!(line.contains("delete the ones the detail names") && line.contains("REINDEX") && !line.contains("search_path"), "{line}");
    }
}

/// A unique index by a made operator class that holds rows its function finds equal now (as one under a nondeterministic collation could, which the function
/// wasn't told before a371-110): INVALID after the upgrade, it refuses a further duplicate and takes every other row, until its owner mends it.
#[test]
fn a_unique_index_by_a_made_class_takes_new_rows_beside_old_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let compare = |of: &str| format!("CREATE OR REPLACE FUNCTION cmp(text, text) RETURNS int LANGUAGE sql IMMUTABLE STRICT AS $$ SELECT CASE WHEN {of}($1) < {of}($2) THEN -1 WHEN {of}($1) = {of}($2) THEN 0 ELSE 1 END $$");
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)").unwrap();
    s.query(&compare("")).unwrap();
    s.query("CREATE OPERATOR CLASS mine FOR TYPE text USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 cmp(text, text)").unwrap();
    s.query("CREATE TABLE t (i int, z text); CREATE UNIQUE INDEX t_x ON t ((z || '') mine); INSERT INTO t VALUES (1, 'a'), (2, 'A'), (3, 'b')").unwrap();
    s.query(&compare("lower")).unwrap();
    drop(s);
    engine.set_index_key_format_for_test("postgres", 5).unwrap();
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    let valid = "SELECT indisvalid FROM pg_index WHERE indexrelid = 't_x'::regclass";
    assert_eq!(rows(&mut s, valid), ["Bool(false)"]);
    s.query("INSERT INTO t VALUES (4, 'c')").unwrap();
    for z in ["A", "B", "C"] {
        assert_eq!(s.query(&format!("INSERT INTO t VALUES (5, '{z}')")).unwrap_err().code, "23505", "{z}");
    }
    assert_eq!(s.query("REINDEX INDEX t_x").unwrap_err().code, "23505");
    s.query("DELETE FROM t WHERE i = 2; REINDEX INDEX t_x").unwrap();
    assert_eq!(rows(&mut s, valid), ["Bool(true)"]);
    assert_eq!(s.query("INSERT INTO t VALUES (6, 'A')").unwrap_err().code, "23505");
}

/// An index by a made operator class over a built-in comparison (`bttextcmp`, or a LANGUAGE internal function of a user's) has the keys the
/// type's own class has since format 8, and is built again, from format 7 too: before, its entries were the strings' bytes, and a unique one could hold two its
/// collation finds equal. One over numbers isn't touched. (A unique one is left INVALID where it does hold two:
/// `a_unique_index_by_a_made_class_takes_new_rows_beside_old_duplicates`.)
#[test]
fn an_index_by_a_class_over_a_built_in_is_built_again() {
    // (From the format before, from 7, whose rules grew after databases had been opened with it.)
    for start in [6, 7] {
        built_again_by_class(start);
    }
}

fn built_again_by_class(start: u32) {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let by = |name: &str, ty: &str, f: &str| format!("CREATE OPERATOR CLASS {name} FOR TYPE {ty} USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 {f}({ty}, {ty})");
    s.query("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); CREATE FUNCTION mine(text, text) RETURNS int LANGUAGE internal IMMUTABLE STRICT AS 'bttextcmp'").unwrap();
    for (name, ty, f) in [("k_text", "text", "bttextcmp"), ("k_mine", "text", "mine"), ("k_int", "int", "btint4cmp")] {
        s.query(&by(name, ty, f)).unwrap();
    }
    s.query("CREATE TABLE t (i int, a text COLLATE ci, b text COLLATE ci); CREATE UNIQUE INDEX t_a ON t (a k_text); CREATE UNIQUE INDEX t_b ON t (b k_mine); CREATE UNIQUE INDEX t_i ON t (i k_int); \
             CREATE INDEX t_n ON t (a k_text); INSERT INTO t VALUES (1, 'a', 'x'), (2, 'b', 'y')").unwrap();
    drop(s);
    engine.set_index_key_format_for_test("postgres", start).unwrap();
    let mut names = engine.reencoded_indexes_for_test("postgres", start).unwrap();
    names.sort();
    assert_eq!(names, ["public.t_a", "public.t_b", "public.t_n"], "from {start}");
    assert_eq!(engine.reencoded_indexes_for_test("postgres", 8).unwrap(), [""; 0]);
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!(rows(&mut s, "SELECT count(*) FROM pg_index WHERE NOT indisvalid"), ["Int8(0)"], "from {start}");
    for new in ["(3, 'A', 'z')", "(3, 'c', 'X')", "(1, 'd', 'w')"] {
        assert_eq!(s.query(&format!("INSERT INTO t VALUES {new}")).unwrap_err().code, "23505", "{new}");
    }
    s.query("INSERT INTO t VALUES (3, 'c', 'z')").unwrap();
    s.query("SET enable_seqscan = off; SET enable_bitmapscan = off").unwrap();
    assert_eq!(rows(&mut s, "SELECT i FROM t WHERE a = 'A'"), ["Int4(1)"]);
}

/// The rows of a CHECK that calls a function are looked at from every format before 9, as the indexes are built again: from 7 too, whose
/// rules grew after databases had been opened with it. One that a row breaks isn't VALID any more; from 9 nothing is looked at.
#[test]
fn the_rows_of_checks_are_looked_at_from_each_format_before() {
    for start in [6, 7, 8, 9] {
        let dir = tempfile::tempdir().unwrap();
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        let known = |bad: &str| format!("CREATE OR REPLACE FUNCTION known(text) RETURNS boolean LANGUAGE sql IMMUTABLE AS $$ SELECT $1 <> '{bad}' COLLATE ci $$");
        s.query("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)").unwrap();
        s.query(&known("x")).unwrap();
        s.query("CREATE TABLE t (v text, CONSTRAINT breaks CHECK (known(v)), CONSTRAINT holds CHECK (v <> 'z')); INSERT INTO t VALUES ('A')").unwrap();
        // (As if the build before had called it otherwise.)
        s.query(&known("a")).unwrap();
        drop(s);
        engine.set_index_key_format_for_test("postgres", start).unwrap();
        engine.shutdown();
        drop(engine);
        let engine = open(dir.path());
        let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
        let valid = rows(&mut s, "SELECT convalidated FROM pg_constraint WHERE conname IN ('breaks', 'holds') ORDER BY conname");
        assert_eq!(valid, [format!("Bool({})", start == 9), "Bool(true)".to_string()], "from {start}");
    }
}

/// A partitioned table whose operator class orders its key otherwise than builds before took it (a371-110) and whose rows lie by the order before stays on that,
/// its new rows too: an UPDATE moves none to where its value belongs now. The upgrade's report says to load it through its root, not to UPDATE it, as it does
/// where a key goes by what it compares now (one that calls a function). (`check_partition_order`: `reordered` has what `reordered_by_class` adds.)
#[test]
fn a_table_that_stays_on_its_classs_order_is_not_told_to_update_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let compare = |by: &str| format!("CREATE OR REPLACE FUNCTION cmp(text, text) RETURNS int LANGUAGE sql IMMUTABLE STRICT AS $$ SELECT CASE WHEN $1 < $2{by} THEN -1 WHEN $1 = $2{by} THEN 0 ELSE 1 END $$");
    let key = |of: &str| format!("CREATE OR REPLACE FUNCTION key(text) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT {of}($1) $$");
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(&compare(" COLLATE \"C\"")).unwrap();
    s.query(&key("")).unwrap();
    s.query("CREATE OPERATOR CLASS mine FOR TYPE text USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 cmp(text, text)").unwrap();
    for (t, collate, by) in [("by_class", "COLLATE \"en-US-x-icu\"", "d mine"), ("by_call", "", "(key(d))")] {
        s.query(&format!("CREATE TABLE {t}(d text {collate}) PARTITION BY RANGE ({by}); CREATE TABLE {t}_1 PARTITION OF {t} FOR VALUES FROM ('a') TO ('m'); CREATE TABLE {t}_d PARTITION OF {t} DEFAULT; INSERT INTO {t} VALUES ('b'), ('B')")).unwrap();
    }
    // (By the bytes, as the build before took both, 'B' isn't beside 'b'. By what they are now it is.)
    s.query(&compare("")).unwrap();
    s.query(&key("lower")).unwrap();
    drop(s);
    engine.set_index_key_format_for_test("postgres", 6).unwrap();
    engine.shutdown();
    drop(engine);
    let log = logged();
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    let text = String::from_utf8_lossy(&log.lock().unwrap()).to_string();
    for (t, update) in [("by_class", false), ("by_call", true)] {
        let told: Vec<&str> = text.lines().filter(|l| l.contains(&format!("public.{t}"))).collect();
        assert!(told.iter().any(|l| l.contains("--load-via-partition-root")), "{t}: {text}");
        assert_eq!(told.iter().any(|l| l.contains(&format!("UPDATE public.{t} SET d = d"))), update, "{t}: {told:#?}");
        // (And that is so.)
        s.query(&format!("UPDATE {t} SET d = d")).unwrap();
        let first = if update { r#"Text("B b")"# } else { r#"Text("b")"# };
        assert_eq!(rows(&mut s, &format!("SELECT string_agg(d, ' ' ORDER BY d COLLATE \"C\") FROM {t}_1")), [first], "{t}");
    }
}

/// Format 9: a hash partitioned table by a made operator class has its rows where the class's function puts them under the key's collation.
/// One whose rows a build before put elsewhere is read whole, and its new rows go where the build before had put them; one whose rows lie
/// right is pruned. (The function is replaced under the tables: what it was is how the build before called it.)
#[test]
fn hash_partitions_by_a_made_class_are_looked_at() {
    for start in [5, 7, 8] {
        let dir = tempfile::tempdir().unwrap();
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        let hash = |f: &str, inside: &str| format!("CREATE OR REPLACE FUNCTION {f}(text, bigint) RETURNS bigint LANGUAGE sql IMMUTABLE STRICT AS $$ SELECT hashtextextended($1 {inside}, $2) $$");
        s.query("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)").unwrap();
        for f in ["h", "names"] {
            s.query(&hash(f, "COLLATE \"C\"")).unwrap();
            s.query(&format!("CREATE OPERATOR CLASS k_{f} FOR TYPE text USING hash AS OPERATOR 1 =, FUNCTION 2 {f}(text, bigint)")).unwrap();
        }
        // (`inside`: the key has no collation of its own, the function's body names one.)
        for (t, coll, f) in [("torn", "COLLATE ci", "h"), ("empty", "COLLATE ci", "h"), ("plain", "", "h"), ("inside", "", "names")] {
            s.query(&format!("CREATE TABLE {t} (d text {coll}, n int) PARTITION BY HASH (d k_{f})")).unwrap();
            for r in 0..4 {
                s.query(&format!("CREATE TABLE {t}{r} PARTITION OF {t} FOR VALUES WITH (MODULUS 4, REMAINDER {r})")).unwrap();
            }
            if t != "empty" {
                s.query(&format!("INSERT INTO {t} SELECT chr(97 + x % 26 - 32 * (x / 26)), x FROM generate_series(0, 51) x")).unwrap();
            }
        }
        s.query(&hash("h", "")).unwrap();
        s.query(&hash("names", "COLLATE ci")).unwrap();
        drop(s);
        engine.set_index_key_format_for_test("postgres", start).unwrap();
        engine.shutdown();
        drop(engine);
        let engine = open(dir.path());
        let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
        s.query("INSERT INTO empty SELECT * FROM torn").unwrap();
        s.query("INSERT INTO torn VALUES ('Q', 99)").unwrap();
        for (t, found) in [("torn", 2), ("empty", 2), ("plain", 1), ("inside", 1)] {
            for letter in ["a", "G", "k", "T", "z"] {
                assert_eq!(rows(&mut s, &format!("SELECT count(*) FROM {t} WHERE d = '{letter}'")), [format!("Int8({found})")], "{t} {letter} from {start}");
            }
        }
        assert_eq!(rows(&mut s, "SELECT count(*) FROM torn WHERE d = 'q'"), ["Int8(3)"], "from {start}");
        let mut read = |t: &str| rows(&mut s, &format!("EXPLAIN (COSTS OFF) SELECT * FROM {t} WHERE d = 'a'")).iter().filter(|l| l.contains("Seq Scan")).count();
        assert_eq!((read("torn"), read("empty"), read("plain"), read("inside")), (4, 1, 1, 4), "from {start}");
    }
}

/// Format 7: a function's result has the collation of the domain it is declared to return. A build with format 6 and without that
/// left out of a partial index what belongs in, and kept other values of an expression that compares inside; its database says 6
/// already. Such an index is built again, and no other: not one whose expression calls no function of a user's, nor a plain one over
/// such a call, nor any where no collation is written down. (The function between is replaced under the indexes, which then hold what
/// the build before would have written.)
#[test]
fn an_index_that_asks_for_a_functions_collation_is_built_again() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let new = "CREATE OR REPLACE FUNCTION is_a(int) RETURNS boolean LANGUAGE sql IMMUTABLE AS $$ SELECT public.letter($1) = 'A' $$";
    let make = "CREATE TABLE t (i int, z text); INSERT INTO t SELECT x, x FROM generate_series(1, 6) x; CREATE INDEX t_f ON t (is_a(i)); CREATE INDEX t_p ON t (i) WHERE is_a(i); \
                CREATE INDEX t_direct ON t ((letter(i) = 'A')); CREATE INDEX t_plain ON t (z); CREATE INDEX t_lower ON t (lower(z)); CREATE INDEX t_part ON t (i) WHERE i > 3 AND z <> 'q'";
    engine.connect(1, "postgres", "postgres", "t").unwrap().query("CREATE DATABASE plain").unwrap();
    for (db, domain) in [("postgres", "COLLATE public.ci"), ("plain", "")] {
        let mut s = engine.connect(1, db, "postgres", "t").unwrap();
        if db == "postgres" {
            s.query("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)").unwrap();
        }
        s.query(&format!("CREATE DOMAIN d AS text {domain}; CREATE FUNCTION letter(int) RETURNS d LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN (ARRAY['a', 'A', 'b'])[1 + $1 % 3]; END $$")).unwrap();
        // (What the build before made of it: the default collation, where only 'A' is 'A'.)
        s.query("CREATE FUNCTION is_a(int) RETURNS boolean LANGUAGE sql IMMUTABLE AS $$ SELECT public.letter($1) COLLATE \"C\" = 'A' $$").unwrap();
        s.query(make).unwrap();
        s.query(new).unwrap();
        drop(s);
        engine.set_index_key_format_for_test(db, 6).unwrap();
    }
    // Where nobody wrote a collation down: a name has "C", another one than this database. And one only a view has.
    engine.connect(1, "postgres", "postgres", "t").unwrap().query("CREATE DATABASE unsaid LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C' TEMPLATE template0").unwrap();
    engine.connect(1, "postgres", "postgres", "t").unwrap().query("CREATE DATABASE viewed").unwrap();
    let less = |by: &str| format!("CREATE OR REPLACE FUNCTION less(name) RETURNS boolean LANGUAGE sql IMMUTABLE AS $$ SELECT x < 'b'{by} FROM (SELECT string_to_table($1::text, ',') x OFFSET 0) z $$");
    for (db, view) in [("unsaid", ""), ("viewed", "CREATE VIEW v AS SELECT 'a' COLLATE \"en-US-x-icu\" k")] {
        let mut s = engine.connect(1, db, "postgres", "t").unwrap();
        s.query(&less(" COLLATE \"en-US-x-icu\"")).unwrap();
        s.query("CREATE TABLE t (i int, n name); INSERT INTO t SELECT x, (ARRAY['a', 'B', 'c'])[1 + x % 3] FROM generate_series(1, 6) x; CREATE INDEX t_f ON t (less(n)); CREATE INDEX t_p ON t (i) WHERE less(n); CREATE INDEX t_n ON t (n)").unwrap();
        // (One in C with a DEFAULT, whose collation counted in the call's; and one without: a built-in's of a user's own didn't take the call's at all.)
        s.query("CREATE FUNCTION below(text, text DEFAULT ('b' COLLATE \"C\")) RETURNS boolean LANGUAGE internal IMMUTABLE AS 'text_lt'; CREATE FUNCTION under(text, text) RETURNS boolean LANGUAGE internal IMMUTABLE AS 'text_lt'; \
                 CREATE INDEX t_d ON t (below(n::text)); CREATE INDEX t_i ON t (under(n::text, 'b'))").unwrap();
        // (By name, those that give the larger or the smaller of two and didn't take the call's either; bttextcmp always did.)
        s.query("CREATE INDEX t_l ON t (bpchar_larger(n::text::bpchar, 'b'::bpchar)); CREATE INDEX t_c ON t (bttextcmp(n::text, 'b'))").unwrap();
        s.query(&less("")).unwrap();
        if !view.is_empty() {
            s.query(view).unwrap();
        }
        drop(s);
        engine.set_index_key_format_for_test(db, 6).unwrap();
    }
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut names = engine.reencoded_indexes_for_test("postgres", 6).unwrap();
    names.sort();
    assert_eq!(names, ["public.t_direct", "public.t_f", "public.t_p"]);
    assert_eq!(engine.reencoded_indexes_for_test("plain", 6).unwrap(), [""; 0]);
    for db in ["unsaid", "viewed"] {
        let mut names = engine.reencoded_indexes_for_test(db, 6).unwrap();
        names.sort();
        assert_eq!(names, ["public.t_d", "public.t_f", "public.t_i", "public.t_l", "public.t_p"], "{db}");
        let mut s = engine.connect(2, db, "postgres", "t").unwrap();
        s.query("SET enable_seqscan = off; SET enable_bitmapscan = off").unwrap();
        for q in ["less(n) AND i > 0", "less(n) = true"] {
            assert_eq!(rows(&mut s, &format!("SELECT string_agg(i::text, ' ' ORDER BY i) FROM t WHERE {q}")), [r#"Text("1 3 4 6")"#], "{db}: {q}");
        }
    }
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), pg_engine::storage::keys::INDEX_KEY_FORMAT);
    assert_eq!(engine.catalog_format_for_test("postgres").unwrap(), pg_engine::catalog::persist::CATALOG_FORMAT);
    for off in ["SET enable_seqscan = off; SET enable_bitmapscan = off", "SET enable_seqscan = on; SET enable_indexscan = off; SET enable_indexonlyscan = off; SET enable_bitmapscan = off"] {
        s.query(off).unwrap();
        for q in ["is_a(i)", "is_a(i) AND i > 0", "(letter(i) = 'A') = true"] {
            assert_eq!(rows(&mut s, &format!("SELECT string_agg(i::text, ' ' ORDER BY i) FROM t WHERE {q}")), [r#"Text("1 3 4 6")"#], "{q}, {off}");
        }
    }
    assert_eq!(rows(&mut s, "SELECT count(*) FROM pg_index WHERE NOT indisvalid"), ["Int8(0)"]);
    // Once: nothing is left to do for the next login.
    drop(s);
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    engine.connect(3, "postgres", "postgres", "t").unwrap();
    assert_eq!(engine.index_key_format_for_test("postgres").unwrap(), pg_engine::storage::keys::INDEX_KEY_FORMAT);
}

/// What a COALESCE compares by is the collation all its arguments derive, not only of those left once a constant ends it: its indexes are built again from
/// formats 6 to 8, and not from 9, and its CHECKs looked at.
#[test]
fn an_index_over_a_coalesce_is_built_again() {
    for start in [6, 8, 9] {
        let dir = tempfile::tempdir().unwrap();
        let engine = open(dir.path());
        engine.connect(1, "postgres", "postgres", "t").unwrap().query("CREATE DATABASE icu LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C' TEMPLATE template0").unwrap();
        for db in ["icu", "postgres"] {
            let mut s = engine.connect(1, db, "postgres", "t").unwrap();
            s.query("CREATE TABLE t (i int, n text, c text COLLATE \"C\", CONSTRAINT k CHECK (coalesce(n, 'b', c) <> 'z')); INSERT INTO t SELECT x, (ARRAY['a', 'B', NULL])[1 + x % 3], 'q' FROM generate_series(1, 6) x; \
                     CREATE INDEX t_o ON t (coalesce(n, 'b', c)); CREATE INDEX t_w ON t (i) WHERE coalesce(n, 'b', c) < 'a'; CREATE INDEX t_l ON t (lower(n)); CREATE INDEX t_n ON t (n)").unwrap();
            drop(s);
            engine.set_index_key_format_for_test(db, start).unwrap();
        }
        let mut names = engine.reencoded_indexes_for_test("icu", start).unwrap();
        names.sort();
        assert_eq!(names, if start < 9 { vec!["public.t_o", "public.t_w"] } else { vec![] }, "from {start}");
        // (Where every collation sorts by bytes nothing has changed.)
        assert_eq!(engine.reencoded_indexes_for_test("postgres", start).unwrap(), [""; 0], "from {start}");
        engine.shutdown();
        drop(engine);
        let engine = open(dir.path());
        let mut s = engine.connect(2, "icu", "postgres", "t").unwrap();
        s.query("SET enable_seqscan = off; SET enable_sort = off").unwrap();
        for (q, want) in [("coalesce(n, 'b', c) = 'b'", "2 5"), ("coalesce(n, 'b', c) < 'a'", "1 4"), ("coalesce(n, 'b', c) < 'a' AND i > 1", "4")] {
            assert_eq!(rows(&mut s, &format!("SELECT string_agg(i::text, ' ' ORDER BY i) FROM t WHERE {q}")), [format!("Text({want:?})")], "from {start}: {q}");
        }
        assert_eq!(rows(&mut s, "SELECT count(*) FROM pg_index WHERE NOT indisvalid"), ["Int8(0)"]);
        assert_eq!(rows(&mut s, "SELECT convalidated FROM pg_constraint WHERE conname = 'k'"), ["Bool(true)"]);
    }
}
