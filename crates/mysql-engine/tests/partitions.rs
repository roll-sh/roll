//! A partitioned table answers as one that isn't: the same rows in both, and thousands of queries and
//! changes of both. What MySQL says of partitions is `compat`'s (`ddl/partitions`).

mod support;

use support::{Client, Server};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

/// Each with a key that it may have.
const WAYS: [(&str, &str); 19] = [
    ("PRIMARY KEY (id)", "HASH (id) PARTITIONS 5"),
    ("PRIMARY KEY (id)", "RANGE (id) (PARTITION p0 VALUES LESS THAN (40), PARTITION p1 VALUES LESS THAN (41), PARTITION p2 VALUES LESS THAN MAXVALUE)"),
    ("PRIMARY KEY (id, a)", "HASH (a) PARTITIONS 4"),
    ("UNIQUE (a, id)", "RANGE (a) (PARTITION p0 VALUES LESS THAN (-1), PARTITION p1 VALUES LESS THAN (3), PARTITION p2 VALUES LESS THAN (9), PARTITION p3 VALUES LESS THAN MAXVALUE)"),
    ("KEY (id)", "LIST (a) (PARTITION p0 VALUES IN (-5, -4, -3, 0, 2, 4), PARTITION p1 VALUES IN (-2, -1, 1, 3, 5, 6, 7), PARTITION p2 VALUES IN (NULL, 8, 9, 10, 11, 12))"),
    ("KEY (id)", "LINEAR HASH (a + id) PARTITIONS 6"),
    ("KEY (id)", "KEY (s) PARTITIONS 4"),
    ("KEY (id)", "LINEAR KEY (a, s) PARTITIONS 5"),
    ("KEY (id)", "RANGE (MOD(id, 7)) (PARTITION p0 VALUES LESS THAN (3), PARTITION p1 VALUES LESS THAN (7))"),
    ("KEY (id)", "RANGE (YEAR(d)) (PARTITION p0 VALUES LESS THAN (2023), PARTITION p1 VALUES LESS THAN (2024), PARTITION p2 VALUES LESS THAN MAXVALUE)"),
    ("KEY (id)", "RANGE (TO_DAYS(dt)) (PARTITION p0 VALUES LESS THAN (TO_DAYS('2023-06-01')), PARTITION p1 VALUES LESS THAN (TO_DAYS('2024-01-01')), PARTITION p2 VALUES LESS THAN (TO_DAYS('2024-03-31')), PARTITION p3 VALUES LESS THAN MAXVALUE)"),
    ("KEY (id)", "RANGE (TO_SECONDS(dt)) (PARTITION p0 VALUES LESS THAN (TO_SECONDS('2024-01-01')), PARTITION p1 VALUES LESS THAN (TO_SECONDS('2024-01-01 12:00:00')), PARTITION p2 VALUES LESS THAN MAXVALUE)"),
    ("KEY (id)", "RANGE (UNIX_TIMESTAMP(ts)) (PARTITION p0 VALUES LESS THAN (UNIX_TIMESTAMP('2024-01-01')), PARTITION p1 VALUES LESS THAN (UNIX_TIMESTAMP('2024-10-27 00:30:00')), PARTITION p2 VALUES LESS THAN MAXVALUE)"),
    ("KEY (id)", "RANGE COLUMNS (d) (PARTITION p0 VALUES LESS THAN ('2023-06-01'), PARTITION p1 VALUES LESS THAN ('2024-01-01'), PARTITION p2 VALUES LESS THAN (MAXVALUE))"),
    ("KEY (id)", "RANGE COLUMNS (s, a) (PARTITION p0 VALUES LESS THAN ('b', 3), PARTITION p1 VALUES LESS THAN ('b', MAXVALUE), PARTITION p2 VALUES LESS THAN ('d', 0), PARTITION p3 VALUES LESS THAN (MAXVALUE, MAXVALUE))"),
    ("KEY (id)", "RANGE COLUMNS (dt) (PARTITION p0 VALUES LESS THAN ('2023-12-31 23:59:59'), PARTITION p1 VALUES LESS THAN ('2024-01-01'), PARTITION p2 VALUES LESS THAN (MAXVALUE))"),
    ("KEY (id)", "LIST COLUMNS (s) (PARTITION p0 VALUES IN ('a', 'C'), PARTITION p1 VALUES IN ('b', NULL), PARTITION p2 VALUES IN ('d', 'e', ''))"),
    ("UNIQUE (id, a, s)", "RANGE (a) SUBPARTITION BY KEY (s) SUBPARTITIONS 3 (PARTITION p0 VALUES LESS THAN (2), PARTITION p1 VALUES LESS THAN (7), PARTITION p2 VALUES LESS THAN MAXVALUE)"),
    ("PRIMARY KEY (id, u)", "RANGE (u) SUBPARTITION BY HASH (id) SUBPARTITIONS 2 (PARTITION p0 VALUES LESS THAN (5), PARTITION p1 VALUES LESS THAN (18446744073709551615), PARTITION p2 VALUES LESS THAN MAXVALUE)"),
];

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }

    fn of<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }

    fn value(&mut self, column: &str) -> String {
        match column {
            "id" => self.below(80).to_string(),
            "a" => (self.below(18) as i64 - 5).to_string(),
            "u" => self.of(&["0", "3", "4", "5", "6", "9223372036854775808", "18446744073709551614", "18446744073709551615"]).into(),
            "s" => format!("'{}'", self.of(&["a", "A", "b", "B", "c", "d", "e", ""])),
            "d" => format!("'{}'", self.of(&["2022-12-31", "2023-01-01", "2023-05-31", "2023-06-01", "2023-12-31", "2024-01-01", "2024-02-29", "2024-03-31", "0000-00-00", "2023-00-00", "2024-01-00"])),
            // The hours that a summer's end has twice.
            _ => format!("'{}'", self.of(&["2023-05-31 23:59:59", "2023-06-01 00:00:00", "2023-12-31 23:59:59", "2024-01-01 00:00:00", "2024-01-01 12:00:00", "2024-03-31 01:59:59", "2024-03-31 03:00:00", "2024-10-27 00:30:00", "2024-10-27 02:30:00", "2024-10-27 03:00:00"])),
        }
    }

    fn condition(&mut self, deep: bool) -> String {
        if deep && self.below(2) == 0 {
            let n = 2 + self.below(2);
            let list: Vec<String> = (0..n).map(|_| self.condition(false)).collect();
            return list.join(self.of(&[" AND ", " AND ", " AND ", ") OR ("]));
        }
        let c = self.of(&["id", "a", "a", "u", "s", "d", "dt", "ts"]);
        let v = self.value(c);
        match self.below(10) {
            0 => format!("{c} IS NULL"),
            1 => format!("{c} IN ({v}, {}, {})", self.value(c), self.value(c)),
            2 => format!("{c} BETWEEN {v} AND {}", self.value(c)),
            3 => format!("{v} {} {c}", self.of(&["<", "<=", ">", ">=", "="])),
            4 => format!("{c} <=> {}", self.of(&["NULL", &v])),
            5 if c == "d" || c == "dt" => format!("YEAR({c}) = 2023"),
            _ => format!("{c} {} {v}", self.of(&["=", "=", "<", "<=", ">", ">=", "<>"])),
        }
    }
}

async fn both(c: &mut Client, sql: &str, way: &str) {
    let plain = c.run(&sql.replace('@', "plain")).await;
    let parted = c.run(&sql.replace('@', "parted")).await;
    let parted = parted.replace("parted.", "plain.");
    // (`a` and `A` are equal: which of them is the least, or comes first, is nobody's word.)
    let sorted = |s: &str| {
        let mut l: Vec<String> = s.lines().map(str::to_lowercase).collect();
        if !sql.contains("ORDER BY") {
            l.sort();
        }
        l
    };
    assert_eq!(sorted(&parted), sorted(&plain), "{sql}\n{way}\n{}", c.run(&format!("EXPLAIN {}", sql.replace('@', "parted"))).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_partitioned_table_answers_as_one_that_is_not() {
    let s = Server::start().await;
    let seed = std::env::var("ROLL_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1u64);
    let queries: usize = std::env::var("ROLL_QUERIES").ok().and_then(|s| s.parse().ok()).unwrap_or(120);
    for (n, (key, way)) in WAYS.iter().enumerate() {
        let mut r = Rng((seed * 1000 + n as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut c = s.connect(None).await;
        assert_eq!(c.run(&format!("CREATE DATABASE p{n}; USE p{n}; SET sql_mode = '', time_zone = 'Europe/Budapest'")).await, "ok 1\nok 0\nok 0");
        let columns = "id INT, a INT, u BIGINT UNSIGNED, s VARCHAR(5), d DATE, dt DATETIME, ts TIMESTAMP NULL, KEY a (a), KEY s (s, id), KEY d (d, a), KEY dt (dt)";
        let columns = if key.starts_with("PRIMARY") { columns.replace("id INT,", "id INT NOT NULL,").replace("a INT,", "a INT NOT NULL,") } else { columns.into() };
        assert_eq!(c.run(&format!("CREATE TABLE plain ({columns}, {key})")).await, "ok 0");
        let made = c.run(&format!("CREATE TABLE parted ({columns}, {key}) PARTITION BY {way}")).await;
        assert_eq!(made, "ok 0", "{way}");
        for id in 0..80 {
            let mut values = vec![id.to_string()];
            for column in ["a", "u", "s", "d", "dt", "ts"] {
                let null = r.below(8) == 0 && !(key.starts_with("PRIMARY") && matches!(column, "a" | "u"));
                values.push(if null { "NULL".into() } else { r.value(column) });
            }
            both(&mut c, &format!("INSERT INTO @ VALUES ({})", values.join(", ")), way).await;
        }
        for q in 0..queries {
            let on = format!("({})", r.condition(true));
            let column = r.of(&["id", "a", "s", "d", "dt"]);
            let sql = match r.below(9) {
                0 => format!("SELECT COUNT(*), MIN({column}), MAX({column}) FROM @ WHERE {on}"),
                1 => format!("SELECT {column}, id FROM @ WHERE {on} ORDER BY {column} {}, id LIMIT {}", r.of(&["ASC", "DESC"]), 1 + r.below(9)),
                2 => format!("SELECT {column} FROM @ WHERE {on} ORDER BY {column} LIMIT 5"),
                3 => format!("SELECT x.id, y.id FROM @ x JOIN @ y ON y.{column} = x.{column} AND y.id > x.id WHERE x.id < 30"),
                4 => "SELECT x.id, y.a FROM plain x LEFT JOIN @ y ON y.a = x.id AND y.id = x.a".to_string(),
                5 if q > queries / 2 => format!("UPDATE @ SET a = {}, s = {}, dt = {} WHERE {on} AND id % 5 = {}", r.value("a"), r.value("s"), r.value("dt"), r.below(5)),
                6 if q > queries / 2 => format!("DELETE FROM @ WHERE {on} AND id % 11 = 3"),
                _ => format!("SELECT * FROM @ WHERE {on}"),
            };
            both(&mut c, &sql, way).await;
        }
        both(&mut c, "SELECT * FROM @", way).await;
        // All of it moves, and is there still.
        assert!(c.run("ALTER TABLE parted ADD COLUMN more INT DEFAULT 5, ADD KEY more (more, a)").await.starts_with("ok "));
        assert!(c.run("ALTER TABLE parted DROP COLUMN more").await.starts_with("ok "));
        if way.contains("HASH (") && !way.contains("SUB") {
            assert!(c.run("ALTER TABLE parted ADD PARTITION PARTITIONS 3; ALTER TABLE parted COALESCE PARTITION 5").await.starts_with("ok 0\nok 0"));
        }
        both(&mut c, "SELECT * FROM @", way).await;
        assert_eq!(c.run("CHECK TABLE parted").await, format!("p{n}.parted|check|status|OK"));
        assert!(c.run("ALTER TABLE parted REMOVE PARTITIONING").await.starts_with("ok "));
        both(&mut c, "SELECT * FROM @", way).await;
    }
}

#[tokio::test]
async fn a_query_reads_the_partitions_its_conditions_leave() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE r (id INT, at DATETIME, KEY (id)) PARTITION BY RANGE (TO_DAYS(at)) (PARTITION old VALUES LESS THAN (TO_DAYS('2024-01-01')), PARTITION jan VALUES LESS THAN (TO_DAYS('2024-02-01')), PARTITION feb VALUES LESS THAN (TO_DAYS('2024-03-01')), PARTITION later VALUES LESS THAN MAXVALUE)").await;
    c.run("CREATE TABLE h (id INT PRIMARY KEY, n INT) PARTITION BY HASH (id) PARTITIONS 8").await;
    c.run("CREATE TABLE l (a INT, b INT) PARTITION BY LIST (a) SUBPARTITION BY HASH (b) SUBPARTITIONS 2 (PARTITION p0 VALUES IN (1, 2), PARTITION p1 VALUES IN (3, NULL))").await;
    for (sql, partitions) in [
        // (A date with a zero in it has no day's number, and is in the first.)
        ("SELECT * FROM r WHERE at >= '2024-02-01' AND at < '2024-03-01'", "old,feb"),
        ("SELECT * FROM r WHERE at < '2024-01-01'", "old"),
        ("SELECT * FROM r WHERE at = '2024-02-10 10:00:00' AND id = 5", "feb"),
        ("SELECT * FROM r WHERE id = 5", "old,jan,feb,later"),
        ("SELECT * FROM r PARTITION (jan, feb) WHERE at > '2024-02-10'", "feb"),
        ("SELECT * FROM h WHERE id = 11", "p3"),
        ("SELECT * FROM h WHERE id IN (1, 9, 4)", "p1,p4"),
        ("SELECT * FROM l WHERE a = 3 AND b = 4", "p1_p1sp0"),
        ("SELECT * FROM l WHERE a = 7", ""),
        ("UPDATE h SET n = 1 WHERE id = 6", "p6"),
        ("DELETE FROM l WHERE b = 1", "p0_p0sp1,p1_p1sp1"),
    ] {
        let plan = c.run(&format!("EXPLAIN {sql}")).await;
        assert_eq!(plan.split('|').nth(3), Some(partitions), "{sql}: {plan}");
    }
}
