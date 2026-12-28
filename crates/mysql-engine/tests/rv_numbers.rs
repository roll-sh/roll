//! Review rv-engine: an index that is asked for a number of another type answers what the table answers, and so does a
//! user variable that is taken for a constant.
//!
//! `cargo test --profile fleet -p mysql-engine --test rv_numbers -- --nocapture`

mod support;

use std::collections::BTreeMap;
use support::{Client, Server};

async fn all(c: &mut Client, sql: &str) {
    for s in sql.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let said = c.run(s).await;
        assert!(!said.lines().any(|l| l.split_once(' ').is_some_and(|(w, _)| w.len() == 4 && w.parse::<u32>().is_ok())), "{}: {said}", s.chars().take(300).collect::<String>());
    }
}

struct Dice(u64);

impl Dice {
    fn of<'a, T>(&mut self, l: &'a [T]) -> &'a T {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        &l[((self.0 >> 11) % l.len() as u64) as usize]
    }
}

/// Where neighbours fall together in a DOUBLE or a FLOAT, and where types end.
const NUMBERS: [&str; 62] = [
    "0", "1", "-1", "2", "5", "7", "10", "100", "127", "128", "-128", "-129", "255", "256", "32767", "65535", "16777215", "16777216", "16777217", "16777218", "-16777217", "2147483647", "2147483648", "-2147483648", "4294967295", "4294967296",
    "9007199254740991", "9007199254740992", "9007199254740993", "9007199254740994", "9007199254740995", "9007199254740996", "-9007199254740991", "-9007199254740992", "-9007199254740993", "-9007199254740994", "123456789012345678", "123456789012345679",
    "9223372036854775806", "9223372036854775807", "9223372036854775808", "-9223372036854775807", "-9223372036854775808", "9223372036854774784", "18446744073709551614", "18446744073709551615", "18446744073709551616", "18446744073709549568",
    "0.1", "0.5", "-0.5", "1.5", "0.001", "0.0005", "1.0001", "2.675", "0.3", "0.30000000000000004", "99999.999", "12345678.9", "1234567890123456789012345678.0123456789", "0.0000000001",
];

const COLUMNS: [(&str, &str); 12] = [
    ("i", "INT"), ("b", "BIGINT"), ("u", "BIGINT UNSIGNED"), ("t", "TINYINT"), ("n", "INT UNSIGNED"), ("d", "DECIMAL(20,0)"), ("e", "DECIMAL(10,3)"), ("w", "DECIMAL(40,10)"), ("x", "DECIMAL(15,2) UNSIGNED"), ("f", "FLOAT"), ("g", "DOUBLE"), ("m", "MEDIUMINT"),
];

/// The same number as constants of other types.
fn written(n: &str, d: &mut Dice) -> String {
    match *d.of(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]) {
        0 => n.to_string(),
        1 | 2 => format!("{n}e0"),
        3 | 4 => format!("'{n}'"),
        5 => format!("'{n}e0'"),
        6 => format!("{n}{}", if n.contains('.') { "0" } else { ".0" }),
        7 => format!("CAST('{n}' AS DECIMAL(50,12))"),
        8 => format!("({n}e0 + 0.5e0)"),
        _ => format!("'{n}.000'").replace(".000'", if n.contains('.') { "000'" } else { ".000'" }),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn g1_numbers_of_other_types() {
    let s = std::sync::Arc::new(Server::start().await);
    let mut c = s.connect(Some("test")).await;
    let columns: Vec<String> = COLUMNS.iter().map(|(n, t)| format!("{n} {t}, KEY {n}a ({n}), KEY {n}d ({n} DESC, id), KEY {n}2 (z, {n})")).collect();
    all(&mut c, &format!("SET sql_mode = ''; CREATE TABLE a (id INT AUTO_INCREMENT PRIMARY KEY, z INT NOT NULL DEFAULT 1, {}); CREATE TABLE v (k INT AUTO_INCREMENT PRIMARY KEY, g DOUBLE, w DECIMAL(50,12), s VARCHAR(60), b BIGINT, u BIGINT UNSIGNED, f FLOAT)", columns.join(", "))).await;
    // Each in every column that holds it, or what it is cut to: the ends are there twice then.
    let names: Vec<&str> = COLUMNS.iter().map(|c| c.0).collect();
    for n in NUMBERS {
        all(&mut c, &format!("INSERT INTO a ({}) VALUES ({})", names.join(", "), vec![n; names.len()].join(", "))).await;
        all(&mut c, &format!("INSERT INTO v (g, w, s, b, u, f) VALUES ({n}e0, {n}, '{n}', {n}, {n}, {n})")).await;
    }
    all(&mut c, "INSERT INTO a (z) VALUES (1), (1); INSERT INTO v (s) VALUES (NULL), (''), ('abc'), ('12abc'), (' 7'), ('1e400'), ('-1e400'), ('0x10'), ('1e-400'), ('.5'), ('5.'); ANALYZE TABLE a, v").await;
    let odd = ["''", "'abc'", "'12abc'", "' 7'", "'7 '", "'1e400'", "'-1e400'", "'0x10'", "1e308", "-1e308", "1e-300", "-0e0", "NULL", "TRUE", "0x10", "b'111'", "'.5'", "1e19", "-1e19", "9.2233720368547758e18", "1.8446744073709552e19", "9007199254740993.5", "'9007199254740992.9'", "99999999999999999999999999999.9"];
    let mut jobs = tokio::task::JoinSet::new();
    for part in 0..4u64 {
        let s = s.clone();
        jobs.spawn(async move {
            let mut c = s.connect(Some("test")).await;
            let mut d = Dice(0x9E37_79B9_7F4A_7C15 ^ (part + 1) * 7919);
            let (mut asked, mut found, mut wrong) = (0, 0, BTreeMap::<String, Vec<String>>::new());
            for turn in 0..2_500 {
                let (column, _) = *d.of(&COLUMNS);
                let index = format!("{column}{}", d.of(&["a", "d", "2"]));
                let and = if index.ends_with('2') { "a.z = 1 AND " } else { "" };
                let mut one = |d: &mut Dice| if *d.of(&[0, 1, 2, 3, 4]) == 0 { d.of(&odd).to_string() } else { let n = *d.of(&NUMBERS); written(n, d) };
                let (p, q) = (one(&mut d), one(&mut d));
                // As constants, as variables, as parameters, or as columns of another table.
                let kind = turn % 5;
                let (before, l, r) = match kind {
                    1 => (format!("SET @p = {p}, @q = {q}"), "@p".to_string(), "@q".to_string()),
                    _ => (String::new(), p.clone(), q.clone()),
                };
                let is = *d.of(&["=", "<", "<=", ">", ">=", "<=>", "<>"]);
                let (from, holds) = match kind {
                    4 => {
                        let other = *d.of(&["v.g", "v.w", "v.s", "v.b", "v.u", "v.f", "v.g + 0.25e0"]);
                        ("v JOIN a", if *d.of(&[true, false]) { format!("a.{column} {is} {other}") } else { format!("a.{column} BETWEEN {other} AND {l}") })
                    }
                    _ => ("a", match *d.of(&[0, 1, 2, 3, 4, 5]) {
                        0 => format!("a.{column} BETWEEN {l} AND {r}"),
                        1 => format!("a.{column} IN ({l}, {r})"),
                        2 => format!("a.{column} > {l} AND a.{column} <= {r}"),
                        3 => format!("{l} {is} a.{column}"),
                        _ => format!("a.{column} {is} {l}"),
                    }),
                };
                let key = if kind == 4 { "v.k * 1000 + a.id" } else { "a.id" };
                let ask = |hint: &str| {
                    let q = format!("SELECT {key} AS x FROM {from} {hint} WHERE {and}{holds} ORDER BY x");
                    if kind == 2 { format!("PREPARE s FROM '{}'; EXECUTE s", q.replace('\'', "''")) } else { q }
                };
                if !before.is_empty() { c.run(&before).await; }
                let (scan, by) = (c.run(&ask("USE INDEX ()")).await, c.run(&ask(&format!("FORCE INDEX ({index})"))).await);
                asked += 1;
                found += scan.lines().count();
                if scan != by {
                    wrong.entry(column.to_string()).or_default().push(format!("{before} {}: the index {:?}, the table {:?}", ask(&format!("FORCE INDEX ({index})")), by.replace('\n', " "), scan.replace('\n', " ")));
                }
                // What one planned by itself finds, in order and with a LIMIT.
                let plain = c.run(&ask("").replace("ORDER BY x", if turn % 2 == 0 { "ORDER BY x" } else { "ORDER BY x LIMIT 3" })).await;
                let is = if turn % 2 == 0 || kind == 2 && scan.starts_with("ok") { scan.clone() } else { scan.lines().take(if kind == 2 { 4 } else { 3 }).collect::<Vec<_>>().join("\n") };
                if plain != is && kind != 2 {
                    wrong.entry(format!("{column}, planned")).or_default().push(format!("{before} {}: {plain:?}, not {is:?}", ask("")));
                }
            }
            (asked, found, wrong)
        });
    }
    let mut bad = Vec::new();
    while let Some(one) = jobs.join_next().await {
        let (asked, found, wrong) = one.unwrap();
        println!("{asked} asked, {found} rows found");
        for (what, l) in wrong {
            bad.push(format!("{what}: {} wrong: {:#?}", l.len(), &l[..l.len().min(3)]));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n").chars().take(12_000).collect::<String>());
}

/// As in rolld: an engine opens only where the allocator counts.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);
