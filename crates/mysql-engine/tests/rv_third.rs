//! Review rv-engine, third look: partitions, FULLTEXT, INSERTs that go in some rows at a time, and the sweep
//! when a database is loaded. Each test that fails is a finding.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use support::{Client, Server};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

fn failed(said: &str) -> bool {
    said.lines().any(|l| l.split(' ').next().is_some_and(|w| w.len() == 4 && w.parse::<u32>().is_ok()))
}

async fn all(c: &mut Client, sql: &str) {
    for s in sql.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let said = c.run(s).await;
        assert!(!failed(&said), "{}: {said}", s.chars().take(300).collect::<String>());
    }
}

struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
    fn of<'a>(&mut self, l: &[&'a str]) -> &'a str {
        l[self.below(l.len() as u64) as usize]
    }
}

fn sorted(s: &str) -> Vec<&str> {
    let mut l: Vec<&str> = s.lines().collect();
    l.sort_unstable();
    l
}

const TWO: &str = "PARTITION BY RANGE (id) (PARTITION p0 VALUES LESS THAN (1000), PARTITION p1 VALUES LESS THAN MAXVALUE)";

// -- partitions

/// Rows without a key are told apart by numbers nobody sees.
#[tokio::test(flavor = "multi_thread")]
async fn x1_exchange_of_tables_without_a_key() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, &format!("CREATE TABLE p (id INT, v INT, KEY id (id)) {TWO}; CREATE TABLE o (id INT, v INT, KEY id (id));
        INSERT INTO p VALUES (1, 1), (2, 1), (3, 1), (2001, 1), (2002, 1), (2003, 1), (2004, 1), (2005, 1), (2006, 1), (2007, 1), (2008, 1), (2009, 1);
        INSERT INTO o VALUES (11, 2), (12, 2), (13, 2), (14, 2), (15, 2), (16, 2), (17, 2), (18, 2), (19, 2), (20, 2), (21, 2), (22, 2), (23, 2), (24, 2), (25, 2), (26, 2), (27, 2), (28, 2), (29, 2), (30, 2);
        ALTER TABLE p EXCHANGE PARTITION p0 WITH TABLE o")).await;
    let mut wrong = Vec::new();
    let mut step = async |sql: &str, count: &str, is: &str| {
        let said = c.run(sql).await;
        let by = [c.run(&format!("{count} USE INDEX ()")).await, c.run(&format!("{count} FORCE INDEX (id)")).await];
        println!("{sql}: {said}; there are {by:?}");
        if failed(&said) || by != [is, is] {
            wrong.push(format!("{sql}: {said}; there are {by:?}, not {is}"));
        }
    };
    step("DO 0", "SELECT COUNT(*) FROM o", "3").await;
    step("DO 0", "SELECT COUNT(*) FROM p", "29").await;
    step("INSERT INTO o VALUES (4, 3), (5, 3), (6, 3)", "SELECT COUNT(*) FROM o", "6").await;
    step("INSERT INTO p VALUES (50, 3), (51, 3), (52, 3)", "SELECT COUNT(*) FROM p", "32").await;
    // Rows of both tables may have one number, in two partitions: now they come into one.
    step("UPDATE p SET id = id - 1000 WHERE id BETWEEN 2001 AND 2004", "SELECT COUNT(*) FROM p", "32").await;
    step("UPDATE p SET id = id - 900 WHERE id BETWEEN 1001 AND 1004", "SELECT COUNT(*) FROM p", "32").await;
    step("ALTER TABLE p REORGANIZE PARTITION p0, p1 INTO (PARTITION all_of_them VALUES LESS THAN MAXVALUE)", "SELECT COUNT(*) FROM p", "32").await;
    step("ALTER TABLE p REMOVE PARTITIONING", "SELECT COUNT(*) FROM p", "32").await;
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The same of partitions by a hash, one of which was exchanged and then joined with others.
#[tokio::test(flavor = "multi_thread")]
async fn x6_fewer_partitions_after_an_exchange() {
    let s = Server::start().await;
    let mut wrong = Vec::new();
    for (exchanged, change) in [(true, "COALESCE PARTITION 3"), (true, "ADD PARTITION PARTITIONS 1"), (true, "REMOVE PARTITIONING"), (true, "PARTITION BY KEY (id) PARTITIONS 2"), (true, "MODIFY v BIGINT"), (false, "COALESCE PARTITION 3"), (false, "ADD PARTITION PARTITIONS 1")] {
        let mut c = s.connect(Some("test")).await;
        all(&mut c, "DROP TABLE IF EXISTS p, o; CREATE TABLE p (id INT, v INT, KEY id (id)) PARTITION BY HASH (id) PARTITIONS 4; CREATE TABLE o (id INT, v INT, KEY id (id));
            INSERT INTO p VALUES (1, 1), (2, 1), (3, 1), (5, 1), (6, 1), (7, 1), (9, 1); INSERT INTO o VALUES (4, 2), (8, 2), (12, 2), (16, 2), (20, 2), (24, 2), (28, 2)").await;
        if exchanged {
            all(&mut c, "ALTER TABLE p EXCHANGE PARTITION p0 WITH TABLE o").await;
        } else {
            all(&mut c, "INSERT INTO p SELECT * FROM o").await;
        }
        let said = [c.run(&format!("ALTER TABLE p {change}")).await, c.run("INSERT INTO p VALUES (4, 3), (1, 3), (2, 3)").await];
        let there = c.run("SELECT COUNT(*), SUM(id) FROM p").await;
        println!("exchanged {exchanged}, {change}: {said:?}; {there}");
        if said.iter().any(|s| failed(s)) || there != "17|152" {
            wrong.push(format!("exchanged {exchanged}, {change}: {said:?}; there are {there}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The node is gone right after the exchange was answered.
#[tokio::test(flavor = "multi_thread")]
async fn x2_numbers_after_an_exchange_and_a_crash() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, &format!("CREATE TABLE p (id INT AUTO_INCREMENT PRIMARY KEY, v INT) {TWO}; CREATE TABLE o (id INT AUTO_INCREMENT PRIMARY KEY, v INT);
        INSERT INTO p (v) VALUES (1), (1), (1); INSERT INTO o VALUES (500, 2), (501, 2); ALTER TABLE p EXCHANGE PARTITION p0 WITH TABLE o")).await;
    let s = s.dies().await;
    let mut c = s.connect(Some("test")).await;
    let (o, p) = (c.run("INSERT INTO o (v) VALUES (9)").await, c.run("INSERT INTO p (v) VALUES (9)").await);
    println!("{o}; {p}");
    let last = [c.run("SELECT id, v FROM o ORDER BY id DESC LIMIT 1").await, c.run("SELECT id, v FROM p ORDER BY id DESC LIMIT 1").await];
    println!("the last rows: {last:?}");
    assert!(!failed(&o) && !failed(&p) && last.iter().all(|l| l.ends_with("|9")), "a new row's number isn't after all others: {o}, {p}; the last rows are {last:?}");
}

/// Partitions come, go, are split, joined, emptied and exchanged, and rows come and go between.
#[tokio::test(flavor = "multi_thread")]
async fn x3_changes_of_partitions_keep_every_row() {
    let mut wrong = Vec::new();
    let mut done: BTreeMap<String, u32> = BTreeMap::new();
    for seed in 1..=40u64 {
        let mut d = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let s = Server::start().await;
        let mut c = s.connect(Some("test")).await;
        let key = ["KEY id (id)", "PRIMARY KEY (id, n)", "UNIQUE KEY id (id, n)", "KEY id (id), KEY v (v)"][seed as usize % 4];
        let hash = seed % 3 == 0;
        // Where each partition begins and ends.
        let mut ends: Vec<(String, u64)> = vec![("a".into(), 100), ("b".into(), 200), ("c".into(), 300)];
        let mut parts = 4;
        let columns = format!("id INT NOT NULL, n INT NOT NULL, v INT, s VARCHAR(20), {key}");
        let by = if hash { "HASH (id) PARTITIONS 4".to_string() } else { format!("RANGE (id) ({})", ends.iter().map(|(n, e)| format!("PARTITION {n} VALUES LESS THAN ({e})")).collect::<Vec<_>>().join(", ")) };
        all(&mut c, &format!("CREATE TABLE t ({columns}) PARTITION BY {by}; CREATE TABLE s ({columns}); CREATE TABLE o ({columns})")).await;
        let mut next = 0;
        let mut log = Vec::new();
        for turn in 0..30 {
            let top = ends.last().unwrap().1;
            if d.below(3) > 0 {
                let rows: Vec<String> = (0..1 + d.below(12)).map(|_| { next += 1; format!("({}, {next}, {}, 'r{next}')", d.below(top), d.below(9)) }).collect();
                for t in ["t", "s"] {
                    let sql = format!("INSERT INTO {t} VALUES {}", rows.join(", "));
                    let said = c.run(&sql).await;
                    if failed(&said) {
                        wrong.push(format!("seed {seed}, turn {turn}: {sql}: {said}\n  after {log:?}"));
                    }
                }
                if d.below(3) == 0 {
                    let change = [format!("UPDATE @ SET id = id + {} WHERE id < {}", d.below(40), top - 40), format!("DELETE FROM @ WHERE v = {}", d.below(9)), format!("UPDATE @ SET v = v + 1 WHERE id > {}", d.below(top))][d.below(3) as usize].clone();
                    let said = [c.run(&change.replace('@', "t")).await, c.run(&change.replace('@', "s")).await];
                    if said[0].replace("t.", "s.") != said[1] {
                        wrong.push(format!("seed {seed}, turn {turn}: {change}: {said:?}\n  after {log:?}"));
                    }
                }
            }
            let mut twin = None;
            let sql = if hash {
                match d.below(4) {
                    0 if parts > 1 => { let n = 1 + d.below(parts - 1); parts -= n; format!("ALTER TABLE t COALESCE PARTITION {n}") }
                    1 => { let n = 1 + d.below(3); parts += n; format!("ALTER TABLE t ADD PARTITION PARTITIONS {n}") }
                    2 => "ALTER TABLE t REBUILD PARTITION ALL".into(),
                    _ => format!("ALTER TABLE t COMMENT = 'turn {turn}'"),
                }
            } else {
                let at = d.below(ends.len() as u64) as usize;
                let from = if at == 0 { 0 } else { ends[at - 1].1 };
                let (name, end) = ends[at].clone();
                match d.below(6) {
                    0 if end - from > 1 => {
                        let middle = from + 1 + d.below(end - from - 1);
                        let (x, y) = (format!("x{turn}"), format!("y{turn}"));
                        ends.splice(at..=at, [(x.clone(), middle), (y.clone(), end)]);
                        format!("ALTER TABLE t REORGANIZE PARTITION {name} INTO (PARTITION {x} VALUES LESS THAN ({middle}), PARTITION {y} VALUES LESS THAN ({end}))")
                    }
                    1 if at + 1 < ends.len() => {
                        let (other, last) = ends[at + 1].clone();
                        let j = format!("j{turn}");
                        ends.splice(at..=at + 1, [(j.clone(), last)]);
                        format!("ALTER TABLE t REORGANIZE PARTITION {name}, {other} INTO (PARTITION {j} VALUES LESS THAN ({last}))")
                    }
                    2 => { let n = (format!("n{turn}"), top + 50); ends.push(n.clone()); format!("ALTER TABLE t ADD PARTITION (PARTITION {} VALUES LESS THAN ({}))", n.0, n.1) }
                    3 if ends.len() > 2 && at + 1 < ends.len() => {
                        // The rows of the one after it reach further down then.
                        ends.remove(at);
                        twin = Some(format!("DELETE FROM s WHERE id >= {from} AND id < {end}"));
                        format!("ALTER TABLE t DROP PARTITION {name}")
                    }
                    4 => { twin = Some(format!("DELETE FROM s WHERE id >= {from} AND id < {end}")); format!("ALTER TABLE t TRUNCATE PARTITION {name}") }
                    _ => {
                        // Out, a few more rows on either side, and in again.
                        next += 2;
                        let (a, b) = (next - 1, next);
                        let at = from + d.below(end - from);
                        for sql in ["DELETE FROM o".to_string(), format!("ALTER TABLE t EXCHANGE PARTITION {name} WITH TABLE o"), format!("INSERT INTO o VALUES ({at}, {a}, 1, 'out')"), format!("INSERT INTO t VALUES ({at}, {b}, 1, 'in')"),
                            format!("INSERT INTO o SELECT * FROM t PARTITION ({name})"), format!("INSERT INTO s VALUES ({at}, {a}, 1, 'out'), ({at}, {b}, 1, 'in')")] {
                            let said = c.run(&sql).await;
                            if failed(&said) {
                                wrong.push(format!("seed {seed}, turn {turn} ({key}): {sql}: {said}\n  after {log:?}"));
                            }
                        }
                        format!("ALTER TABLE t EXCHANGE PARTITION {name} WITH TABLE o")
                    }
                }
            };
            let said = c.run(&sql).await;
            *done.entry(sql.split(' ').skip(3).take(1).collect::<Vec<_>>().join(" ")).or_default() += !failed(&said) as u32;
            if failed(&said) {
                wrong.push(format!("seed {seed}, turn {turn} ({key}): {sql}: {said}\n  after {log:?}"));
                break;
            }
            log.push(sql.clone());
            if let Some(sql) = twin {
                all(&mut c, &sql).await;
            }
            for hint in ["USE INDEX ()", if key.starts_with("PRIMARY") { "FORCE INDEX (PRIMARY)" } else { "FORCE INDEX (id)" }] {
                let q = |t: &str| format!("SELECT id, n, v, s FROM {t} {hint} WHERE id >= 0");
                let (a, b) = (c.run(&q("t")).await, c.run(&q("s")).await);
                if sorted(&a) != sorted(&b) {
                    let (x, y): (BTreeSet<_>, BTreeSet<_>) = (a.lines().collect(), b.lines().collect());
                    wrong.push(format!("seed {seed}, turn {turn} ({key}), {hint}: {} rows, not {}; only divided {:?}, only whole {:?}\n  after {log:?}", a.lines().count(), b.lines().count(), x.difference(&y).take(4).collect::<Vec<_>>(), y.difference(&x).take(4).collect::<Vec<_>>()));
                }
            }
            if !wrong.is_empty() && wrong.len() % 3 == 0 || wrong.len() > 12 {
                break;
            }
        }
    }
    println!("{done:?}");
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.iter().take(8).cloned().collect::<Vec<_>>().join("\n"));
}

/// ALTERs of a table in partitions while others write to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn x4_partitions_beside_writers() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let columns = "id INT NOT NULL, a BIGINT, b VARCHAR(20), PRIMARY KEY (id), KEY a (a), KEY b (b)";
    all(&mut c, &format!("CREATE TABLE t ({columns}) PARTITION BY HASH (id) PARTITIONS 5; CREATE TABLE s ({columns}); SET cte_max_recursion_depth = 100000;
        INSERT INTO s WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 15000) SELECT n, n % 700, CONCAT('b', n % 90) FROM q; INSERT INTO t SELECT * FROM s")).await;
    let (stop, done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
    let mut writers = Vec::new();
    for w in 0..5u64 {
        let (mut c, stop, done) = (s.connect(Some("test")).await, stop.clone(), done.clone());
        writers.push(tokio::spawn(async move {
            let mut d = Dice(w * 7919 + 13);
            for turn in 0u64.. {
                if stop.load(SeqCst) {
                    break;
                }
                let (id, new) = (d.below(15_000) + 1, 100_000 * (w + 1) + turn);
                let sql = [format!("INSERT INTO @ VALUES ({new}, 5, 'new')"), format!("UPDATE @ SET id = {new} WHERE id = {id}"), format!("DELETE FROM @ WHERE id = {id}"), format!("UPDATE @ SET a = a + 1, b = 'c' WHERE id BETWEEN {id} AND {}", id + 9),
                    format!("REPLACE INTO @ VALUES ({id}, 1, 'again')")][d.below(5) as usize].clone();
                c.run("BEGIN").await;
                let mut end = "COMMIT";
                for t in ["t", "s"] {
                    let said = c.run(&sql.replace('@', t)).await;
                    if failed(&said) {
                        assert!(["1062", "1213", "1205"].contains(&&said[..4]), "{sql}: {said}");
                        end = "ROLLBACK";
                        break;
                    }
                }
                let said = c.run(end).await;
                assert!(!failed(&said), "{end}: {said}");
                done.fetch_add(1, SeqCst);
            }
        }));
    }
    let mut wrong = Vec::new();
    for sql in ["ALTER TABLE t ADD KEY ab (a, b), LOCK=NONE", "ALTER TABLE t MODIFY a DECIMAL(20,0)", "ALTER TABLE t PARTITION BY RANGE (id) (PARTITION x VALUES LESS THAN (4000), PARTITION y VALUES LESS THAN (200000), PARTITION z VALUES LESS THAN MAXVALUE)",
        "ALTER TABLE t REORGANIZE PARTITION x, y INTO (PARTITION xy VALUES LESS THAN (200000))", "ALTER TABLE t DROP KEY a, ADD KEY a (a DESC, id)", "ALTER TABLE t PARTITION BY KEY (id) PARTITIONS 7", "ALTER TABLE t COALESCE PARTITION 3", "ALTER TABLE t REMOVE PARTITIONING"] {
        let before = done.load(SeqCst);
        let mut said = c.run(sql).await;
        while said.starts_with("1213") {
            said = c.run(sql).await;
        }
        let meanwhile = done.load(SeqCst) - before;
        while failed(&c.run("LOCK TABLES t READ, s READ").await) {}
        let q = |t: &str, h: &str| format!("SELECT id, a + 0, b FROM {t} {h} WHERE a IS NOT NULL OR a IS NULL");
        let whole = c.run(&q("s", "USE INDEX ()")).await;
        for h in ["USE INDEX ()", "FORCE INDEX (a)", "FORCE INDEX (b)"] {
            let its = c.run(&q("t", h)).await;
            if sorted(&its) != sorted(&whole) {
                wrong.push(format!("{sql}: {said}: {h}: {} rows, not {}", its.lines().count(), whole.lines().count()));
            }
        }
        all(&mut c, "UNLOCK TABLES").await;
        println!("{meanwhile} transactions beside {sql}: {said}");
        if failed(&said) {
            wrong.push(format!("{sql}: {said}"));
        }
    }
    stop.store(true, SeqCst);
    for w in writers {
        w.await.unwrap();
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// -- FULLTEXT

/// A search by the index finds what a look at each text finds, whatever became of the rows.
#[tokio::test(flavor = "multi_thread")]
async fn f1_a_search_finds_what_is_there() {
    const WORDS: [&str; 12] = ["apple", "banana", "cherry", "Cherry", "damson", "elder", "applet", "ban", "fig", "grape", "Grapes", "the"];
    let mut wrong = Vec::new();
    let mut asked = 0;
    for seed in 1..=6u64 {
        let mut d = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let s = Server::start().await;
        let mut c = s.connect(Some("test")).await;
        let key = ["PRIMARY KEY (id)", "KEY id (id)", "PRIMARY KEY (s, id)"][seed as usize % 3];
        all(&mut c, &format!("CREATE TABLE up (id INT PRIMARY KEY); INSERT INTO up VALUES (0), (1), (2), (3), (4);
            CREATE TABLE d (id INT NOT NULL, s VARCHAR(5) NOT NULL DEFAULT 'x', up INT, a TEXT, b VARCHAR(300), {key}, FULLTEXT KEY a (a), FULLTEXT KEY ab (a, b), FOREIGN KEY (up) REFERENCES up (id) ON DELETE CASCADE ON UPDATE CASCADE)")).await;
        let text = |d: &mut Dice| match d.below(12) {
            0 => "NULL".to_string(),
            1 => format!("REPEAT('{} filler ', {})", d.of(&WORDS), 200 + d.below(3000)),
            _ => format!("'{}'", (0..d.below(9)).map(|_| format!("{}{}", d.of(&WORDS), d.of(&[" ", ", ", " - "]))).collect::<String>()),
        };
        for turn in 0..50u64 {
            let id = d.below(40);
            let sql = match d.below(14) {
                0..=4 => format!("INSERT INTO d (id, up, a, b) VALUES ({turn}00, {}, {}, {}), ({id}, 1, {}, 'elder fig')", d.below(5), text(&mut d), text(&mut d), text(&mut d)),
                5 | 6 => format!("UPDATE d SET a = {} WHERE id % 7 = {}", text(&mut d), d.below(7)),
                7 => format!("UPDATE d SET b = {}, id = id + 1000 WHERE id = {id}", text(&mut d)),
                8 => format!("DELETE FROM d WHERE id % 9 = {}", d.below(9)),
                9 => format!("REPLACE INTO d (id, a, b) VALUES ({id}, {}, {})", text(&mut d), text(&mut d)),
                10 => d.of(&["BEGIN", "COMMIT", "ROLLBACK", "SAVEPOINT x", "ROLLBACK TO x"]).into(),
                11 => format!("UPDATE up SET id = {} WHERE id = {}", d.below(9), d.below(5)),
                12 => format!("INSERT INTO d (id, a) VALUES ({id}, 'fig') ON DUPLICATE KEY UPDATE a = CONCAT(COALESCE(a, ''), ' damson'), b = VALUES(a)"),
                _ => d.of(&["ALTER TABLE d MODIFY b VARCHAR(400)", "ALTER TABLE d DROP KEY a, ADD FULLTEXT KEY a (a)", "ALTER TABLE d ADD COLUMN z INT, DROP COLUMN z", "OPTIMIZE TABLE d"]).into(),
            };
            let said = c.run(&sql).await;
            assert!(!said.contains("corrupted") && !said.starts_with("1105"), "{sql}: {said}");
            // `like`: a word, between what is no part of one.
            let flat = |c: &str| format!("CONCAT(' ', LOWER(REPLACE(REPLACE(COALESCE({c}, ''), ',', ' '), '-', ' ')), ' ')");
            let words = ["apple", "banana", "cherry", "damson", "elder", "applet", "ban", "fig", "grape", "filler"];
            for _ in 0..3 {
                let (x, y) = (d.of(&words), d.of(&words));
                for (on, columns) in [("a", vec!["a"]), ("a, b", vec!["a", "b"])] {
                    let has = |w: &str| format!("({})", columns.iter().map(|c| format!("{} LIKE '% {w} %'", flat(c))).collect::<Vec<_>>().join(" OR "));
                    let next = |w: &str, v: &str| format!("({})", columns.iter().map(|c| format!("REGEXP_LIKE({}, ' {w} +{v} ')", flat(c))).collect::<Vec<_>>().join(" OR "));
                    for (against, is) in [
                        (format!("+{x} +{y}"), format!("{} AND {}", has(x), has(y))), (format!("{x} {y}"), format!("{} OR {}", has(x), has(y))), (format!("+{x} -{y}"), format!("{} AND NOT {}", has(x), if x == y { "TRUE".into() } else { has(y) })),
                        (format!("+{x} {y}"), has(x)), (format!("\"{x} {y}\""), next(x, y)), ("ban*".into(), format!("({})", columns.iter().map(|c| format!("{} LIKE '% ban%'", flat(c))).collect::<Vec<_>>().join(" OR "))),
                    ] {
                        asked += 1;
                        let is = if x == y && against.contains('-') { "FALSE".into() } else { is };
                        let found = c.run(&format!("SELECT id FROM d WHERE MATCH ({on}) AGAINST ('{against}' IN BOOLEAN MODE)")).await;
                        let there = c.run(&format!("SELECT id FROM d WHERE {is}")).await;
                        if sorted(&found) != sorted(&there) && wrong.len() < 10 {
                            wrong.push(format!("seed {seed}, turn {turn} after {sql}: {on} against {against}: found {:?}, there are {:?}", sorted(&found), sorted(&there)));
                        }
                    }
                }
            }
        }
    }
    println!("{asked} searches");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// -- INSERTs of many rows

/// Long enough to go in some rows at a time.
fn long(into: &str, rows: impl Fn(u64) -> String, n: u64) -> String {
    let sql = format!("{into} VALUES {}", (1..=n).map(rows).collect::<Vec<_>>().join(", "));
    assert!(sql.len() > 200_000, "{} bytes", sql.len());
    sql
}

const LINE: &str = "a line of some length, so that there are not so many of them";

/// Killed at any moment, or its connection dropped: nothing of it is there, nor of what it caused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn l1_ended_in_the_middle() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE p (id INT PRIMARY KEY); INSERT INTO p VALUES (1), (2); CREATE TABLE log (n INT AUTO_INCREMENT PRIMARY KEY, id INT);
        CREATE TABLE t (id INT PRIMARY KEY, p INT, s VARCHAR(100), KEY s (s, id), FULLTEXT KEY f (s), FOREIGN KEY (p) REFERENCES p (id))").await;
    let made = c.run("CREATE TRIGGER a AFTER INSERT ON t FOR EACH ROW INSERT INTO log (id) VALUES (NEW.id)").await;
    assert!(!failed(&made), "{made}");
    let sql = long("INSERT INTO t", |n| format!("({n}, {}, '{LINE}')", n % 2 + 1), 5000);
    let mut d = Dice(99);
    let (mut ended, mut whole) = (0, 0);
    for n in 0..24 {
        let began = c.run("SELECT COUNT(*) FROM log").await;
        let mut one = s.connect(Some("test")).await;
        let inside = n % 3 == 2;
        if inside {
            all(&mut one, "BEGIN; INSERT INTO p VALUES (77)").await;
        }
        let (killer, asked) = (one.0.killer(), sql.clone());
        let mut job = tokio::spawn(async move { let said = one.run(&asked).await; (said, one) });
        let wait = Duration::from_millis(d.below(900));
        let said = match tokio::time::timeout(wait, &mut job).await {
            Ok(done) => Some(done.unwrap()),
            Err(_) if n % 2 == 0 => {
                killer.kill_query();
                Some(job.await.unwrap())
            }
            Err(_) => {
                // The client is gone, and its session with it.
                job.abort();
                assert!(job.await.is_err());
                None
            }
        };
        let is_whole = said.as_ref().is_some_and(|(s, _)| !failed(s));
        if let Some((said, mut one)) = said {
            println!("{n} after {wait:?}: {said}");
            if inside {
                // What the transaction did before is there still.
                assert_eq!(one.run("SELECT COUNT(*) FROM p").await, "3");
                assert_eq!(one.run("SELECT COUNT(*) FROM t").await, if is_whole { "5000" } else { "0" });
                all(&mut one, "ROLLBACK").await;
            }
        }
        let stays = is_whole && !inside;
        (ended, whole) = (ended + !is_whole as u32, whole + is_whole as u32);
        tokio::time::sleep(Duration::from_millis(30)).await;
        let there = [c.run("SELECT COUNT(*) FROM t USE INDEX ()").await, c.run("SELECT COUNT(*) FROM t FORCE INDEX (s) WHERE s > ''").await, c.run("SELECT COUNT(*) FROM t WHERE MATCH (s) AGAINST ('length')").await, c.run("SELECT COUNT(*) FROM p").await];
        let rows = if stays { "5000" } else { "0" };
        assert_eq!(there, [rows, rows, rows, "2"], "turn {n}: whole {is_whole}, in a transaction {inside}");
        let logged: u64 = c.run("SELECT COUNT(*) FROM log").await.parse::<u64>().unwrap() - began.parse::<u64>().unwrap();
        assert_eq!(logged, if stays { 5000 } else { 0 }, "turn {n}: what the trigger wrote");
        all(&mut c, "DELETE FROM t").await;
    }
    println!("{ended} ended, {whole} went in whole");
    assert!(ended > 5, "nothing was ended in the middle");
}

/// What is long goes in as what is short does, whatever way it is asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn l2_as_short_ones_do() {
    let s = Server::start().await;
    let mut wrong = Vec::new();
    let value = |n: u64| ["'it''s'", "'back\\\\slash'", "'q\\'uote'", "\"double\"", "'), (1, 2'", "'/* no */'", "N'national'", "_utf8mb4'é'", "''", "NULL", "x'4142'", "'-- '", "'🦀'", "'a' 'b'"][n as usize % 14];
    let rows = |n: u64| format!("({n}, {}, {})", value(n), if n.is_multiple_of(9) { "-1.5e1".into() } else { format!("{n}") });
    let table = "(id INT PRIMARY KEY, v VARCHAR(40), n INT)";
    for (what, setup, before, around) in [
        ("a plain one", "", "", "@"), ("one prepared", "", "", "PREPARE"), ("one after a changed mode", "", "SET sql_mode = 'ANSI'", "@"),
        ("one within others", "", "", "DO 1; @; DO 2"), ("one with a comment before", "", "", "/* x */ @"), ("one with rows in a version's comment", "", "", "VERSION"),
        ("one through a view", "CREATE VIEW w AS SELECT * FROM l", "", "VIEW"),
    ] {
        let mut c = s.connect(Some("test")).await;
        all(&mut c, &format!("DROP VIEW IF EXISTS w; DROP TABLE IF EXISTS l; DROP TABLE IF EXISTS k; CREATE TABLE l {table}; CREATE TABLE k {table}; {setup}")).await;
        all(&mut c, before).await;
        let rows = |n: u64| if before.is_empty() { rows(n) } else { rows(n).replace("\"double\"", "'double'") };
        for from in (0..9000u64).step_by(50) {
            let said = c.run(&format!("INSERT INTO k VALUES {}", (from + 1..=from + 50).map(rows).collect::<Vec<_>>().join(", "))).await;
            assert!(!failed(&said), "{said}");
        }
        let into = if around == "VIEW" { "INSERT INTO w" } else { "INSERT INTO l" };
        let sql = long(into, rows, 9000);
        let said = match around {
            "PREPARE" => {
                let p = c.0.prepare(sql.as_bytes()).await.unwrap();
                let mut sink = support::Text::default();
                match c.0.execute_prepared(p.id, vec![], &mut sink).await {
                    Ok(()) => sink.lines.join("\n"),
                    Err(e) => format!("{} {}", e.code, e.message),
                }
            }
            "VERSION" => {
                let (first, rest) = sql.split_at(sql.find("), (2,").unwrap() + 1);
                c.run(&format!("{first} /*!80000 {rest} */")).await
            }
            "VIEW" => c.run(&sql).await,
            a => c.run(&a.replace('@', &sql)).await,
        };
        let differ = c.run("SELECT COUNT(*), SUM(l.v <=> k.v AND l.n <=> k.n) FROM l JOIN k USING (id)").await;
        println!("{what}: {} {differ}", said.replace('\n', " / "));
        if differ != "9000|9000" {
            wrong.push(format!("{what}: {said}; the same are {differ} of 9,000"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A trigger's own reads are the statement's, from its first row to its last, while others commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn l3_one_moment_for_all_of_its_rows() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE o (id INT PRIMARY KEY, v INT); INSERT INTO o VALUES (1, 0); CREATE TABLE t (id INT PRIMARY KEY, v INT, s VARCHAR(100))").await;
    let made = c.run("CREATE TRIGGER b BEFORE INSERT ON t FOR EACH ROW BEGIN DECLARE x INT; SELECT v INTO x FROM o WHERE id = 1; SET NEW.v = x; END").await;
    assert!(!failed(&made), "{made}");
    let stop = Arc::new(AtomicBool::new(false));
    let (mut other, stopped) = (s.connect(Some("test")).await, stop.clone());
    let writer = tokio::spawn(async move {
        while !stopped.load(SeqCst) {
            other.run("UPDATE o SET v = v + 1").await;
        }
    });
    let mut seen = Vec::new();
    for (level, sql) in [("READ COMMITTED", true), ("REPEATABLE READ", true), ("READ COMMITTED", false)] {
        all(&mut c, &format!("DELETE FROM t; SET SESSION TRANSACTION ISOLATION LEVEL {level}")).await;
        // (The last one isn't of literals alone, and goes in at once.)
        let said = c.run(&long("INSERT INTO t", |n| format!("({n}, {}, '{LINE}')", if sql || n > 1 { "0" } else { "0 + 0" }), 4000)).await;
        assert!(!failed(&said), "{said}");
        seen.push((level, sql, c.run("SELECT COUNT(DISTINCT v) FROM t").await));
    }
    stop.store(true, SeqCst);
    writer.await.unwrap();
    println!("the values that the trigger read: {seen:?}");
    assert!(seen.iter().all(|s| s.2 == "1"), "one statement read so many values of one row (level, in parts, values): {seen:?}");
}

/// Two long ones that meet: one is told of the circle, and nothing of it is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn l4_two_that_meet() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, who INT, s VARCHAR(100), KEY who (who))").await;
    for round in 0..6 {
        let mut jobs = Vec::new();
        for who in 0..4u64 {
            let mut c = s.connect(Some("test")).await;
            // One half from the front, the other from the back.
            let sql = long(["INSERT INTO t", "INSERT IGNORE INTO t", "REPLACE INTO t"][round % 3], |n| format!("({}, {who}, '{LINE}')", if who % 2 == 0 { n } else { 4001 - n }), 4000);
            jobs.push(tokio::spawn(async move { c.run(&sql).await }));
        }
        let mut said = Vec::new();
        for j in jobs {
            said.push(j.await.unwrap());
        }
        let there = c.run("SELECT who, COUNT(*) FROM t GROUP BY who ORDER BY who").await;
        let (all_of, by) = (c.run("SELECT COUNT(*) FROM t USE INDEX ()").await, c.run("SELECT COUNT(*) FROM t FORCE INDEX (who) WHERE who >= 0").await);
        println!("{said:?}: {}", there.replace('\n', " "));
        assert!(said.iter().all(|s| !failed(s) || s.starts_with("1062") || s.starts_with("1213")), "{said:?}");
        assert!(said.iter().any(|s| !failed(s)), "nobody got through: {said:?}");
        assert_eq!((all_of.as_str(), by.as_str()), ("4000", "4000"), "{said:?} {there}");
        for (who, said) in said.iter().enumerate().filter(|(_, s)| failed(s)) {
            assert!(!there.lines().any(|l| l.starts_with(&format!("{who}|"))), "{who} failed ({said}) and has rows: {there}");
        }
        all(&mut c, "DELETE FROM t").await;
    }
}

// -- the sweep

/// A connection comes and the database is let go of at once, as when a node shuts down.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w1_let_go_of_right_after_the_first_connection() {
    let mut s = Server::start().await;
    let mut slowest = Duration::ZERO;
    for n in 0..60u64 {
        let c = s.connect(Some("test")).await;
        drop(c);
        tokio::time::sleep(Duration::from_micros(n * 37)).await;
        let began = Instant::now();
        // (`restart` unwraps what closing it says.)
        s = s.restart().await;
        slowest = slowest.max(began.elapsed());
    }
    println!("the slowest took {slowest:?}");
}

/// An ALTER, temporary tables and the sweep of what the last life left, all in the database's first moment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn w2_a_sweep_beside_the_first_ones() {
    let mut s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, a BIGINT, s VARCHAR(100)); SET cte_max_recursion_depth = 100000; INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 12000) SELECT n, n, REPEAT('x', 80) FROM q").await;
    drop(c);
    for round in 0..14u64 {
        // An ALTER and a temporary table that the node's end finds at work.
        let (mut ddl, mut tmp) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
        all(&mut tmp, "CREATE TEMPORARY TABLE old (id INT PRIMARY KEY); INSERT INTO old VALUES (1), (2)").await;
        let sql = ["ALTER TABLE t ADD KEY lost (a)", "ALTER TABLE t MODIFY s VARCHAR(100) CHARACTER SET latin1"][round as usize % 2];
        let job = tokio::spawn(async move { ddl.run(sql).await });
        tokio::time::sleep(Duration::from_millis(15 + round * 9)).await;
        let new = s.dies().await;
        let mut jobs = Vec::new();
        for n in 0..5 {
            let mut c = new.connect(Some("test")).await;
            jobs.push(tokio::spawn(async move {
                if n == 0 {
                    let said = c.run("ALTER TABLE t ADD KEY mine (a, id)").await;
                    return format!("{said} {}", c.run("SELECT COUNT(*) FROM t FORCE INDEX (mine) WHERE a > 0").await);
                }
                all(&mut c, "CREATE TEMPORARY TABLE x (id INT PRIMARY KEY); INSERT INTO x VALUES (1), (2), (3)").await;
                tokio::time::sleep(Duration::from_millis(60)).await;
                c.run("SELECT COUNT(*) FROM x").await
            }));
        }
        let mut said = Vec::new();
        for j in jobs {
            said.push(j.await.unwrap());
        }
        let lost = tokio::time::timeout(Duration::from_secs(30), job).await.map_or("no answer".into(), |j| j.unwrap());
        println!("{round}: {sql}: {lost}; then {said:?}");
        assert_eq!(said, ["ok 0 12000", "3", "3", "3", "3"], "round {round}");
        drop(tmp);
        s = new;
        let mut c = s.connect(Some("test")).await;
        assert_eq!(c.run("SELECT COUNT(*), SUM(a) FROM t USE INDEX ()").await, "12000|72006000");
        c.run("ALTER TABLE t DROP KEY mine").await;
        c.run("ALTER TABLE t DROP KEY lost").await;
        all(&mut c, "ALTER TABLE t MODIFY s VARCHAR(100)").await;
    }
}

/// A small table without a key, whose rows an ALTER copies: the next rows are rows of their own.
#[tokio::test(flavor = "multi_thread")]
async fn x5_a_copy_of_a_table_without_a_key() {
    let s = Server::start().await;
    let mut wrong = Vec::new();
    for temporary in ["", "TEMPORARY "] {
        for alter in ["MODIFY a BIGINT", "ADD COLUMN g INT AS (a * 2) STORED", "CONVERT TO CHARACTER SET latin1", "ADD KEY e ((a + 1))", "PARTITION BY HASH (id) PARTITIONS 3", "ADD KEY k (a), ALGORITHM=COPY", "ENGINE=InnoDB"] {
            for into in ["INSERT INTO", "INSERT IGNORE INTO", "REPLACE INTO"] {
                if !temporary.is_empty() && alter.starts_with("PARTITION") {
                    continue;
                }
                let mut c = s.connect(Some("test")).await;
                all(&mut c, &format!("DROP TABLE IF EXISTS t; CREATE {temporary}TABLE t (id INT, a INT, s VARCHAR(20)); INSERT INTO t VALUES (1, 1, 'a'), (2, 2, 'b'), (3, 3, 'c')")).await;
                let altered = c.run(&format!("ALTER TABLE t {alter}")).await;
                assert!(!failed(&altered), "{alter}: {altered}");
                let said = c.run(&format!("{into} t (id, a, s) VALUES (4, 4, 'd'), (5, 5, 'e')")).await;
                let there = c.run("SELECT id FROM t ORDER BY id").await.replace('\n', ",");
                if there != "1,2,3,4,5" {
                    wrong.push(format!("{temporary}table, ALTER TABLE t {alter}; {into} …: {said}; there are {there}"));
                }
            }
        }
    }
    println!("{}", wrong.join("\n"));
    assert!(wrong.is_empty(), "{} of 39:\n{}", wrong.len(), wrong.join("\n"));
}
