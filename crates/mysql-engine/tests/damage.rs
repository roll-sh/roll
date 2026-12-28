//! Every index agrees with its table after a write: through cascades, triggers, a table by two names, and
//! random writes. What MySQL 8.4.13 does is in the tests that say what the rows are.

mod support;

use std::fmt::Write;
use support::*;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

async fn sorted(c: &mut Client, q: &str) -> Vec<String> {
    let mut l: Vec<String> = c.run(q).await.lines().map(String::from).collect();
    l.sort();
    l
}

/// What an index alone answers, beside what the table does: the differences.
async fn disagreements(c: &mut Client, table: &str, pk: &str, indexes: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (index, columns) in indexes {
        let ask = |hint: &str| format!("SELECT {pk}, {columns} FROM {table} FORCE INDEX ({hint})");
        let (by_index, by_table) = (sorted(c, &ask(index)).await, sorted(c, &ask("PRIMARY")).await);
        if by_index != by_table {
            let _ = writeln!(out, "{table}.{index}: the index has {by_index:?}, the table {by_table:?}");
        }
    }
    let checked = c.run(&format!("CHECK TABLE {table}")).await;
    if !checked.ends_with("|check|status|OK") {
        let _ = writeln!(out, "{checked}");
    }
    out
}

async fn all(c: &mut Client, sql: &str) {
    for s in sql.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let said = c.run(s).await;
        assert!(!said.lines().any(|l| l.split(' ').next().is_some_and(|w| w.len() == 4 && w.parse::<u32>().is_ok())), "{s}: {said}");
    }
}

/// Run `setup`, then `change` (which may be refused), and hold the indexes against the table.
async fn case(setup: &str, change: &str, table: &str, indexes: &[(&str, &str)]) {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, setup).await;
    let said = c.run(change).await;
    let rows = c.run(&format!("SELECT * FROM {table} FORCE INDEX (PRIMARY)")).await;
    println!("{change}\n  {said}\n  rows: {rows:?}");
    let wrong = disagreements(&mut c, table, "id", indexes).await;
    assert!(wrong.is_empty(), "after {change} ({said}):\n{wrong}");
}

#[tokio::test(flavor = "multi_thread")]
async fn d1_delete_with_a_self_reference_set_null() {
    case(
        "CREATE TABLE t (id INT PRIMARY KEY, parent INT, KEY parent (parent), FOREIGN KEY (parent) REFERENCES t (id) ON DELETE SET NULL);
         INSERT INTO t VALUES (1, NULL), (2, 1), (3, 2), (4, 3)",
        "DELETE FROM t WHERE id IN (1, 2)", "t", &[("parent", "parent")],
    ).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn d2_update_with_a_self_reference_cascade() {
    case(
        "CREATE TABLE t (id INT PRIMARY KEY, parent INT, KEY parent (parent), FOREIGN KEY (parent) REFERENCES t (id) ON UPDATE CASCADE);
         INSERT INTO t VALUES (1, NULL), (2, 1), (3, 2)",
        "UPDATE t SET id = id + 100", "t", &[("parent", "parent")],
    ).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn d3_update_of_a_parent_joined_with_its_child() {
    case(
        "CREATE TABLE p (id INT PRIMARY KEY); CREATE TABLE t (id INT PRIMARY KEY, pid INT, v INT, KEY pid (pid), FOREIGN KEY (pid) REFERENCES p (id) ON UPDATE CASCADE);
         INSERT INTO p VALUES (1), (2); INSERT INTO t VALUES (10, 1, 0), (20, 2, 0)",
        "UPDATE p JOIN t ON t.pid = p.id SET p.id = p.id + 100, t.v = t.v + 1", "t", &[("pid", "pid")],
    ).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn d4_update_of_one_table_by_two_names() {
    case(
        "CREATE TABLE t (id INT PRIMARY KEY, x INT, y INT, KEY x (x), KEY y (y)); INSERT INTO t VALUES (1, 10, 10), (2, 20, 20)",
        "UPDATE t a JOIN t b ON a.id = b.id SET a.x = a.x + 1, b.y = b.y + 1", "t", &[("x", "x"), ("y", "y")],
    ).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn d5_a_trigger_whose_cascade_takes_the_row() {
    case(
        "CREATE TABLE p (id INT PRIMARY KEY); CREATE TABLE t (id INT PRIMARY KEY, pid INT, v INT, KEY pid (pid), KEY v (v), FOREIGN KEY (pid) REFERENCES p (id) ON DELETE CASCADE);
         INSERT INTO p VALUES (1), (2); INSERT INTO t VALUES (10, 1, 5), (20, 2, 6);
         CREATE TRIGGER g BEFORE UPDATE ON t FOR EACH ROW DELETE FROM p WHERE id = OLD.pid",
        "UPDATE t SET pid = NULL WHERE id = 10", "t", &[("pid", "pid"), ("v", "v")],
    ).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn d6_a_trigger_whose_cascade_changes_the_row() {
    case(
        "CREATE TABLE p (id INT PRIMARY KEY); CREATE TABLE t (id INT PRIMARY KEY, pid INT, KEY pid (pid), FOREIGN KEY (pid) REFERENCES p (id) ON DELETE SET NULL);
         INSERT INTO p VALUES (1), (2); INSERT INTO t VALUES (10, 1), (20, 2);
         CREATE TRIGGER g BEFORE DELETE ON t FOR EACH ROW DELETE FROM p WHERE id = OLD.pid",
        "DELETE FROM t WHERE id = 10", "t", &[("pid", "pid")],
    ).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn d8_two_self_references_one_cascades_one_sets_null() {
    case(
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, KEY a (a), KEY b (b), FOREIGN KEY (a) REFERENCES t (id) ON DELETE CASCADE, FOREIGN KEY (b) REFERENCES t (id) ON DELETE SET NULL);
         INSERT INTO t VALUES (1, NULL, NULL), (2, 1, NULL), (3, 1, 2), (4, NULL, 3)",
        "DELETE FROM t WHERE id = 1", "t", &[("a", "a"), ("b", "b")],
    ).await;
}

/// The unique key that keeps the rows becomes nullable, and NULLs are then one key.
#[tokio::test(flavor = "multi_thread")]
async fn d7_the_clustered_unique_key_becomes_nullable() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (a INT NOT NULL, b INT, UNIQUE KEY a (a)); INSERT INTO t VALUES (1, 1); ALTER TABLE t MODIFY a INT NULL").await;
    let (one, two) = (c.run("INSERT INTO t VALUES (NULL, 2)").await, c.run("INSERT INTO t VALUES (NULL, 3)").await);
    c.run("REPLACE INTO t VALUES (NULL, 4)").await;
    let rows = c.run("SELECT * FROM t ORDER BY b").await;
    assert_eq!((one.as_str(), two.as_str(), rows.as_str()), ("ok 1", "ok 1", "1|1\nNULL|2\nNULL|3\nNULL|4"), "MySQL keeps every row with a NULL");
}

/// The foreign key holds after what the engine accepted.
#[tokio::test(flavor = "multi_thread")]
async fn d9_no_child_without_its_parent() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, parent INT, FOREIGN KEY (parent) REFERENCES t (id) ON UPDATE CASCADE); INSERT INTO t VALUES (1, NULL), (2, 1), (3, 2)").await;
    let said = c.run("UPDATE t SET id = id + 100").await;
    let orphans = c.run("SELECT COUNT(*) FROM t c LEFT JOIN t p ON p.id = c.parent WHERE c.parent IS NOT NULL AND p.id IS NULL").await;
    assert_eq!(orphans, "0", "after UPDATE t SET id = id + 100 ({said})");
}

/// A child's column becomes wider than its parent's, and a key is made of the lower half of a number.
#[tokio::test(flavor = "multi_thread")]
async fn d10_a_child_wider_than_its_parent() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE p (id INT PRIMARY KEY); CREATE TABLE t (id INT PRIMARY KEY, pid INT, FOREIGN KEY (pid) REFERENCES p (id)); INSERT INTO p VALUES (0), (5)").await;
    let altered = c.run("ALTER TABLE t MODIFY pid BIGINT").await;
    let said = c.run("INSERT INTO t VALUES (1, 1099511627776), (2, 1099511627781)").await;
    let orphans = c.run("SELECT COUNT(*) FROM t LEFT JOIN p ON p.id = t.pid WHERE p.id IS NULL").await;
    assert_eq!(orphans, "0", "MySQL refuses the ALTER (3780), here: {altered}; then the INSERT: {said}");
}

/// An ALTER that copies the table, ended half way: by KILL, by a value that doesn't fit, by a key that is there twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d11_an_alter_that_breaks_off() {
    let spill = tempfile::tempdir().unwrap();
    let s = Server::on(|_| {}, kv_store::StoreOptions { spill_dir: Some(spill.path().into()), ..Default::default() }).await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "SET cte_max_recursion_depth = 100000; CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, v INT, w VARCHAR(20), KEY v (v), KEY w (w));
        INSERT INTO t (v, w) WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 30000) SELECT n, CONCAT('w', n) FROM q; UPDATE t SET v = 29999 WHERE id = 30000").await;
    let before = c.run("SELECT COUNT(*), SUM(id), SUM(v), MAX(w) FROM t FORCE INDEX (PRIMARY)").await;
    let mut said = Vec::new();
    for ms in [5, 50, 150, 300] {
        let killer = c.0.killer();
        let k = tokio::spawn(async move { tokio::time::sleep(std::time::Duration::from_millis(ms)).await; killer.kill_query() });
        said.push(c.run("ALTER TABLE t MODIFY v BIGINT, ADD COLUMN x INT NOT NULL DEFAULT 5").await);
        k.await.unwrap();
        if said.last().unwrap().starts_with("ok") {
            all(&mut c, "ALTER TABLE t DROP COLUMN x, MODIFY v INT").await;
        }
    }
    for q in ["ALTER TABLE t MODIFY v TINYINT", "ALTER TABLE t ADD UNIQUE KEY u (v)", "ALTER TABLE t DROP PRIMARY KEY, ADD PRIMARY KEY (v), MODIFY id INT", "ALTER TABLE t ADD CHECK (v < 29999)"] {
        said.push(c.run(q).await);
    }
    println!("{}", said.join("\n"));
    assert!(said.iter().any(|s| s.starts_with("1317")), "none was killed at work");
    assert_eq!(c.run("SELECT COUNT(*), SUM(id), SUM(v), MAX(w) FROM t FORCE INDEX (PRIMARY)").await, before);
    assert_eq!(disagreements(&mut c, "t", "id", &[("v", "v"), ("w", "w")]).await, "");
    assert_eq!(c.run("INSERT INTO t (v) VALUES (1)").await, "ok 1 id 30001");
    // And after the database was loaded again.
    c.0.end().await;
    let s = s.restart().await;
    let mut c = s.connect(Some("test")).await;
    assert_eq!(c.run("DELETE FROM t WHERE id = 30001; SELECT COUNT(*), SUM(id), SUM(v), MAX(w) FROM t FORCE INDEX (PRIMARY)").await, format!("ok 1\n{before}"));
}

struct Rng(u64);

impl Rng {
    fn n(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
    fn of<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.n(list.len() as u64) as usize]
    }
    fn id(&mut self) -> String {
        if self.n(8) == 0 { "NULL".into() } else { self.n(12).to_string() }
    }
    fn text(&mut self) -> &'static str {
        self.of(&["'a'", "'A'", "'á'", "'ab'", "'ab '", "'abcd'", "'ABCE'", "''", "NULL", "'ß'", "'ss'", "'b'"])
    }
    fn real(&mut self) -> &'static str {
        self.of(&["1.005", "1.115", "2.675", "-0.0", "0", "0.1", "NULL", "12345.678", "1e-3", "-3.335"])
    }
}

const INDEXES: &[(&str, &str)] = &[("u", "u"), ("pid", "pid"), ("s", "s"), ("fd", "f, d"), ("dt", "dt, s"), ("g", "g"), ("me", "me")];

/// Writes at random; after each, every index is held against its table. `ROLL_SEEDS=from..to`.
static DID: std::sync::Mutex<std::collections::BTreeMap<String, usize>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

fn did(what: String, n: usize) {
    *DID.lock().unwrap().entry(what).or_default() += n;
}

async fn random(seed: u64, steps: usize, triggers: bool, own: bool) -> Option<String> {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let rule = |r: &mut Rng| r.of(&["CASCADE", "SET NULL", "RESTRICT"]);
    let (a, b, d, e) = (rule(&mut r), rule(&mut r), rule(&mut r), rule(&mut r));
    let own = if own { format!(", FOREIGN KEY (me) REFERENCES t (id) ON DELETE {d} ON UPDATE {e}") } else { String::new() };
    let mut script = vec![
        "CREATE TABLE p (id INT PRIMARY KEY, n INT)".to_string(),
        format!("CREATE TABLE t (id INT PRIMARY KEY, u INT, pid INT, s VARCHAR(20), f FLOAT(7,2), d DECIMAL(8,2), dt DATETIME(1), me INT, g INT AS (u * 2 + id) STORED,
            UNIQUE KEY u (u), KEY pid (pid), KEY s (s), KEY fd (f, d DESC), KEY dt (dt, s), KEY g (g), KEY me (me), KEY pre (s(2)),
            FOREIGN KEY (pid) REFERENCES p (id) ON DELETE {a} ON UPDATE {b}{own})"),
        "INSERT INTO p SELECT n, n FROM (WITH RECURSIVE q AS (SELECT 0 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 11) SELECT n FROM q) x".to_string(),
    ];
    if triggers {
        script.push("CREATE TRIGGER t1 BEFORE UPDATE ON t FOR EACH ROW SET NEW.s = CONCAT(LEFT(NEW.s, 3), 'x')".into());
        script.push("CREATE TRIGGER t2 AFTER DELETE ON t FOR EACH ROW UPDATE p SET n = n + 1 WHERE id = OLD.pid".into());
    }
    for q in &script {
        let said = c.run(q).await;
        assert!(said.starts_with("ok"), "{q}: {said}");
    }
    for _ in 0..steps {
        let row = |r: &mut Rng, id: u64| format!("({}, {}, {}, {}, {}, {}, '2024-01-0{} 00:00:00.{}', {})", id, r.id(), r.id(), r.text(), r.real(), r.real(), 1 + r.n(3), r.n(100), match r.n(3) { 0 => "NULL".into(), 1 => id.to_string(), _ => r.id() });
        let row = |r: &mut Rng| { let id = r.n(12); row(r, id) };
        let set = |r: &mut Rng| match r.n(9) {
            0 => format!("id = id + {}", r.n(5)),
            1 => format!("u = {}", r.id()),
            2 => format!("pid = {}", r.id()),
            3 => format!("s = {}", r.text()),
            4 => format!("f = {}, d = {}", r.real(), r.real()),
            5 => format!("me = {}", r.id()),
            6 => "u = u + 1".into(),
            7 => "id = 11 - id".into(),
            _ => "dt = dt + INTERVAL 150000 MICROSECOND".into(),
        };
        let filter = |r: &mut Rng| match r.n(5) {
            0 => String::new(),
            1 => format!(" WHERE id < {}", r.n(12)),
            2 => format!(" WHERE s >= {}", r.text()),
            3 => format!(" WHERE pid = {} OR u > {}", r.n(12), r.n(12)),
            _ => format!(" WHERE id = {}", r.n(12)),
        };
        let columns = "(id, u, pid, s, f, d, dt, me)";
        let order = |r: &mut Rng| r.of(&["", "", " ORDER BY id DESC", " ORDER BY u LIMIT 3"]);
        let q = match r.n(26) {
            0..=4 => format!("INSERT INTO t {columns} VALUES {}", row(&mut r)),
            5 => format!("INSERT IGNORE INTO t {columns} VALUES {}, {}", row(&mut r), row(&mut r)),
            6..=8 => format!("REPLACE INTO t {columns} VALUES {}, {}", row(&mut r), row(&mut r)),
            9..=10 => { let s = set(&mut r); format!("INSERT INTO t {columns} VALUES {} ON DUPLICATE KEY UPDATE {}", row(&mut r), s.replace("= id", "= t.id")) }
            11..=14 => { let (s, f, o) = (set(&mut r), filter(&mut r), order(&mut r)); format!("UPDATE t SET {s}{f}{o}") }
            15 => { let (s, f) = (set(&mut r), filter(&mut r)); format!("UPDATE IGNORE t SET {s}{f}") }
            16..=17 => { let (f, o) = (filter(&mut r), order(&mut r)); format!("DELETE FROM t{f}{o}") }
            18 => format!("DELETE FROM p WHERE id = {}", r.n(12)),
            19 => format!("UPDATE p SET id = id + 12 WHERE id = {}", r.n(12)),
            20 => format!("INSERT IGNORE INTO p VALUES ({}, 0), ({}, 0)", r.n(12), r.n(12)),
            21 => "BEGIN".into(),
            22 => r.of(&["COMMIT", "ROLLBACK", "SAVEPOINT a", "ROLLBACK TO a"]).into(),
            23 => format!("DELETE t FROM t JOIN p ON p.id = t.pid WHERE p.id > {}", r.n(12)),
            24 => r.of(&[
                "ALTER TABLE t DROP KEY s, ADD KEY s (s, id)", "ALTER TABLE t MODIFY s VARCHAR(30)", "ALTER TABLE t MODIFY s VARCHAR(30) COLLATE utf8mb4_bin",
                "ALTER TABLE t MODIFY s CHAR(20) COLLATE utf8mb4_general_ci", "ALTER TABLE t ADD COLUMN z INT NOT NULL DEFAULT 7 FIRST", "ALTER TABLE t DROP COLUMN z",
                "ALTER TABLE t ADD UNIQUE KEY tmp (s)", "ALTER TABLE t DROP KEY tmp", "ALTER TABLE t MODIFY d DECIMAL(9,1)", "ALTER TABLE t MODIFY u BIGINT",
                "ALTER TABLE t MODIFY dt DATETIME", "ALTER TABLE t DROP PRIMARY KEY, ADD PRIMARY KEY (id)",
            ]).into(),
            _ => { let s = set(&mut r); format!("UPDATE t JOIN p ON p.id = t.pid SET {}, p.n = p.n + 1", s.replace("id = ", "t.id = ").replace("pt.id", "pid").replace("+ id", "+ t.id").replace("= id", "= t.id").replace("- id", "- t.id")) }
        };
        let said = c.run(&q).await;
        script.push(format!("{q};  -- {}", said.lines().next().unwrap_or("")));
        let verb: String = q.split(' ').take(2).collect::<Vec<_>>().join(" ");
        did(format!("{verb}: {}", said.split(' ').next().unwrap_or("")), 1);
        let rows = sorted(&mut c, "SELECT id FROM t FORCE INDEX (PRIMARY)").await;
        assert!(!rows.iter().any(|r| r.contains(' ')), "the checker's own question fails: {rows:?}");
        did("rows compared".into(), rows.len());
        let mut wrong = disagreements(&mut c, "t", "id", INDEXES).await;
        if said.contains("1712") || said.contains("1105") {
            wrong += &said;
        }
        if !wrong.is_empty() {
            return Some(format!("seed {seed}\n{}\n=> {wrong}", script.join("\n")));
        }
    }
    None
}

async fn seeds(name: &str, triggers: bool, own: bool) {
    let range = std::env::var("ROLL_SEEDS").unwrap_or("1..13".into());
    let (from, to) = range.split_once("..").unwrap();
    let mut found = Vec::new();
    let all: Vec<u64> = (from.parse().unwrap()..to.parse().unwrap()).collect();
    for some in all.chunks(4) {
        let runs: Vec<_> = some.iter().map(|s| tokio::spawn(random(*s, 60, triggers, own))).collect();
        for (seed, r) in some.iter().zip(runs) {
            match r.await {
                Ok(None) => {}
                Ok(Some(f)) => found.push(f),
                Err(e) => found.push(format!("seed {seed} panicked: {e}")),
            }
        }
    }
    found.sort_by_key(|f| f.lines().count());
    println!("{name}: {} of {} seeds disagree. {:?}", found.len(), all.len(), std::mem::take(&mut *DID.lock().unwrap()));
    assert!(found.is_empty(), "the shortest:\n{}", found[0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r1_random_writes() {
    seeds("plain", false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r2_random_writes_with_triggers() {
    seeds("triggers", true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_random_writes_with_a_self_reference() {
    seeds("self reference", false, true).await;
}

/// Rows as the real server leaves them.
#[tokio::test(flavor = "multi_thread")]
async fn rows_that_changed_meanwhile_are_changed_as_they_are_now() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    for (sql, is) in [
        ("CREATE TABLE s1 (id INT PRIMARY KEY, parent INT, FOREIGN KEY (parent) REFERENCES s1 (id) ON DELETE SET NULL); INSERT INTO s1 VALUES (1, NULL), (2, 1), (3, 2), (4, 3)", "ok 0\nok 4"),
        ("DELETE FROM s1 WHERE id IN (1, 2); SELECT * FROM s1", "ok 2\n3|NULL\n4|3"),
        ("CREATE TABLE s2 (id INT PRIMARY KEY, parent INT, FOREIGN KEY (parent) REFERENCES s2 (id) ON UPDATE CASCADE); INSERT INTO s2 VALUES (1, NULL), (2, 1), (3, 2)", "ok 0\nok 3"),
        ("UPDATE s2 SET id = id + 100", "1451 Cannot delete or update a parent row: a foreign key constraint fails (`test`.`s2`, CONSTRAINT `s2_ibfk_1` FOREIGN KEY (`parent`) REFERENCES `s2` (`id`) ON UPDATE CASCADE)"),
        ("SELECT * FROM s2", "1|NULL\n2|1\n3|2"),
        ("CREATE TABLE p3 (id INT PRIMARY KEY); CREATE TABLE c3 (id INT PRIMARY KEY, pid INT, v INT, FOREIGN KEY (pid) REFERENCES p3 (id) ON UPDATE CASCADE); INSERT INTO p3 VALUES (1), (2); INSERT INTO c3 VALUES (10, 1, 0), (20, 2, 0)", "ok 0\nok 0\nok 2\nok 2"),
        ("UPDATE p3 JOIN c3 ON c3.pid = p3.id SET p3.id = p3.id + 100, c3.v = c3.v + 1; SELECT * FROM c3", "ok 4\n10|101|1\n20|102|1"),
        ("CREATE TABLE t4 (id INT PRIMARY KEY, x INT, y INT, KEY x (x), KEY y (y)); INSERT INTO t4 VALUES (1, 10, 10), (2, 20, 20)", "ok 0\nok 2"),
        ("UPDATE t4 a JOIN t4 b ON a.id = b.id SET a.x = a.x + 1, b.y = b.y + 1; SELECT * FROM t4", "ok 4\n1|11|11\n2|21|21"),
        ("CREATE TABLE t5 (id INT PRIMARY KEY, a INT, KEY (a)); INSERT INTO t5 VALUES (1, 1), (2, 2), (3, 3)", "ok 0\nok 3"),
        ("UPDATE t5 x JOIN t5 y ON y.id = x.id + 1 SET x.a = 10 + y.a, y.a = 20 + x.a; SELECT * FROM t5", "ok 4\n1|12\n2|21\n3|22"),
        ("UPDATE t5 x JOIN t5 y ON y.id = x.id SET x.a = 0, y.a = y.a; SELECT * FROM t5 ORDER BY id", "ok 6\n1|12\n2|21\n3|22"),
        ("CREATE TABLE p6 (id INT PRIMARY KEY); CREATE TABLE c6 (id INT PRIMARY KEY, pid INT, v INT, KEY v (v), FOREIGN KEY (pid) REFERENCES p6 (id) ON DELETE CASCADE); INSERT INTO p6 VALUES (1), (2); INSERT INTO c6 VALUES (10, 1, 5), (20, 2, 6)", "ok 0\nok 0\nok 2\nok 2"),
        ("CREATE TRIGGER g6 BEFORE UPDATE ON c6 FOR EACH ROW DELETE FROM p6 WHERE id = OLD.pid", "ok 0"),
        ("UPDATE c6 SET pid = NULL WHERE id = 10; SELECT * FROM c6", "ok 1\n10|NULL|5\n20|2|6"),
        ("DROP TRIGGER g6; CREATE TRIGGER g7 BEFORE DELETE ON c6 FOR EACH ROW DELETE FROM p6 WHERE id = OLD.pid", "ok 0\nok 0"),
        ("DELETE FROM c6 WHERE id = 20; SELECT * FROM c6", "ok 1\n10|NULL|5"),
        ("CREATE TABLE p8 (id INT PRIMARY KEY); CREATE TABLE c8 (id INT PRIMARY KEY, pid INT, v INT, KEY v (v), FOREIGN KEY (pid) REFERENCES p8 (id) ON DELETE SET NULL); INSERT INTO p8 VALUES (1); INSERT INTO c8 VALUES (10, 1, 5)", "ok 0\nok 0\nok 1\nok 1"),
        ("CREATE TRIGGER g8 BEFORE UPDATE ON c8 FOR EACH ROW DELETE FROM p8 WHERE id = OLD.pid", "ok 0"),
        ("UPDATE c8 SET v = 7 WHERE id = 10; SELECT * FROM c8", "ok 1\n10|NULL|7"),
        ("CREATE TABLE p9 (id BIGINT PRIMARY KEY); CREATE TABLE c9 (id INT PRIMARY KEY, pid BIGINT, FOREIGN KEY (pid) REFERENCES p9 (id))", "ok 0\nok 0"),
        ("SET foreign_key_checks = 0; ALTER TABLE c9 MODIFY pid INT", "ok 0\n3780 Referencing column 'pid' and referenced column 'id' in foreign key constraint 'c9_ibfk_1' are incompatible."),
    ] {
        assert_eq!(c.run(sql).await, is, "{sql}");
    }
}

/// Rows of a temporary table that is dropped before COMMIT are nowhere afterwards.
#[tokio::test]
async fn a_dropped_temporary_table_leaves_no_rows() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY); CREATE TEMPORARY TABLE x (id INT PRIMARY KEY, a INT, KEY (a))").await;
    assert_eq!(c.run("BEGIN; INSERT INTO t VALUES (1); INSERT INTO x VALUES (1, 1), (2, 2); DROP TEMPORARY TABLE x; COMMIT").await, "ok 0\nok 1\nok 2\nok 0\nok 0");
    c.0.end().await;
    let s = s.restart().await;
    // Every row of every table there is: the one of `t`.
    let db = s.store.open("mysql/my-test").await.unwrap();
    let tx = db.begin(Default::default()).unwrap();
    let mut rows = tx.scan(kv_store::Span::prefix(vec![16]).into(), Default::default()).unwrap();
    assert_eq!(rows.next_batch().await.unwrap().len(), 1);
}

/// A view reads the table that a temporary one of its name hides: a statement can change either beside the other.
#[tokio::test]
async fn a_temporary_table_and_the_one_it_hides_are_two() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE w (id INT PRIMARY KEY, a INT, KEY a (a)); INSERT INTO w VALUES (1, 10), (2, 20); CREATE VIEW v AS SELECT id, a FROM w; CREATE TEMPORARY TABLE w (id INT PRIMARY KEY, a INT, KEY a (a)); INSERT INTO w VALUES (1, 100), (2, 200)").await;
    for (sql, is) in [
        ("UPDATE w JOIN v ON v.id = w.id SET w.a = w.a + 1, v.a = v.a + 2", "ok 4"),
        ("SELECT a FROM w FORCE INDEX (a) WHERE a > 0", "101\n201"),
        ("SELECT a FROM v ORDER BY a", "12\n22"),
        ("DELETE w, v FROM w JOIN v ON v.id = w.id WHERE w.id = 1", "ok 2"),
        ("SELECT id FROM w UNION ALL SELECT id FROM v", "2\n2"),
        ("DROP TEMPORARY TABLE w; SELECT id, a FROM w FORCE INDEX (a) WHERE a > 0", "ok 0\n2|22"),
    ] {
        assert_eq!(c.run(sql).await, is, "{sql}");
    }
}
