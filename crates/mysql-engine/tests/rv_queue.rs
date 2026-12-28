//! Review rv-engine: which rows a locking read, an UPDATE and a DELETE with ORDER BY and LIMIT lock, and what the next
//! worker gets, beside 8.4.13. Its answers are in `rv_queue.txt`; `RV_MYSQL=mysql://root@127.0.0.1:3307` asks it again.
//!
//! `cargo test --profile fleet -p mysql-engine --test rv_queue -- --nocapture`
//!
//! It takes over a minute in release, so only there. (What a gate should see of it is in engine.rs,
//! `an_empty_queue_locks_nobodys_rows`.)
#![cfg(not(debug_assertions))]

mod support;

use mysql_async::prelude::Queryable;
use std::collections::BTreeMap;
use support::{Client, Server};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

enum Worker {
    Ours(Box<Client>),
    Theirs(mysql_async::Conn),
}

impl Worker {
    /// The rows, `a|b`, or an error's number alone.
    async fn ask(&mut self, sql: &str) -> Result<Vec<String>, u16> {
        match self {
            Worker::Ours(c) => {
                let said = c.run(sql).await;
                match said.lines().next().and_then(|l| l.split_once(' ')).filter(|(w, _)| w.len() == 4).and_then(|(w, _)| w.parse().ok()) {
                    Some(code) => Err(code),
                    None => Ok(said.lines().filter(|l| !l.starts_with("ok ")).map(String::from).collect()),
                }
            }
            Worker::Theirs(c) => match c.query::<mysql_async::Row, _>(sql).await {
                Ok(rows) => Ok(rows.into_iter().map(|r| r.unwrap().into_iter().map(|v| v.as_sql(true)).collect::<Vec<_>>().join("|")).collect()),
                Err(mysql_async::Error::Server(e)) => Err(e.code),
                Err(e) => panic!("{sql}: {e}"),
            },
        }
    }

    async fn all(&mut self, sql: &str) {
        for q in sql.split(';').map(str::trim).filter(|q| !q.is_empty()) {
            if let Err(e) = self.ask(q).await {
                panic!("{q}: {e}");
            }
        }
    }
}

const KEYS: [(&str, &str); 6] = [("no key", ""), ("state", ", KEY s (state)"), ("state and time", ", KEY s (state, run_at)"), ("priority", ", KEY p (priority)"), ("state, priority, time", ", KEY s (state, priority, run_at)"), ("time, state", ", KEY s (state), KEY r (run_at)")];

/// Which rows wait, of `n`; and whether the statistics are of when all did.
const WAITING: [(&str, &str, bool); 7] = [
    ("all", "1", false), ("the later half", "id > @n / 2", false), ("three in the middle", "id BETWEEN @n / 2 AND @n / 2 + 2", false), ("the last three", "id > @n - 3", false), ("none", "0", false),
    ("none any more", "0", true), ("three left at the end", "id > @n - 3", true),
];

/// `@` is FOR UPDATE, with SKIP LOCKED or without.
const ASKED: [&str; 17] = [
    "SELECT * FROM j WHERE state = 'new' ORDER BY id LIMIT 1 @", "SELECT id FROM j WHERE state = 'new' ORDER BY id LIMIT 1 @", "SELECT * FROM j WHERE state = 'new' ORDER BY id LIMIT 5 @", "SELECT * FROM j WHERE state = 'new' ORDER BY id DESC LIMIT 1 @", "SELECT * FROM j WHERE state = 'new' ORDER BY run_at, id LIMIT 1 @",
    "SELECT * FROM j WHERE state = 'new' ORDER BY priority DESC, id LIMIT 1 @", "SELECT * FROM j WHERE state = 'new' AND run_at <= 5000 ORDER BY id LIMIT 1 @", "SELECT * FROM j WHERE state = 'new' AND run_at BETWEEN 40 AND 44 ORDER BY id LIMIT 1 @", "SELECT * FROM j WHERE state IN ('new', 'again') ORDER BY id LIMIT 1 @",
    "SELECT * FROM j WHERE state = 'new' LIMIT 1 @", "SELECT * FROM j WHERE state = 'new' ORDER BY id @",
    "UPDATE j SET state = 'mine' WHERE state = 'new' ORDER BY id LIMIT 1", "UPDATE j SET state = 'mine' WHERE state = 'new' ORDER BY run_at LIMIT 1", "UPDATE j SET body = 'x' WHERE state = 'new' AND run_at BETWEEN 40 AND 44 ORDER BY id LIMIT 1", "UPDATE j SET state = 'mine' WHERE state = 'new' LIMIT 1",
    "DELETE FROM j WHERE state = 'new' ORDER BY id LIMIT 1", "DELETE FROM j WHERE state = 'new' ORDER BY run_at LIMIT 2",
];

/// Of each case how many rows are locked, and what the next worker gets.
async fn told(mut a: Worker, mut b: Worker, tables: &[(&str, &str)]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    a.all("SET cte_max_recursion_depth = 100000").await;
    b.all("SET innodb_lock_wait_timeout = 1").await;
    for n in [20, 2_000] {
        for (keys, key) in tables {
            for (waiting, which, stale) in WAITING {
                let which = which.replace("@n", &n.to_string());
                a.all(&format!("DROP TABLE IF EXISTS j; CREATE TABLE j (id INT AUTO_INCREMENT PRIMARY KEY, state VARCHAR(10) NOT NULL, run_at INT NOT NULL, priority INT NOT NULL, body VARCHAR(200){key});
                    INSERT INTO j (state, run_at, priority, body) WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < {n}) SELECT 'new', n * 7 % {n}, n % 3, REPEAT('b', 100) FROM q")).await;
                let settle = format!("UPDATE j SET state = 'done' WHERE NOT ({which})");
                a.all(&if stale { format!("ANALYZE TABLE j; {settle}") } else { format!("{settle}; ANALYZE TABLE j") }).await;
                for q in ASKED {
                    let hows: &[&str] = if q.contains('@') { &["FOR UPDATE", "FOR UPDATE SKIP LOCKED"] } else { &[""] };
                    for how in hows {
                        for level in ["REPEATABLE READ", "READ COMMITTED"] {
                            a.all(&format!("SET SESSION TRANSACTION ISOLATION LEVEL {level}; BEGIN")).await;
                            b.all(&format!("SET SESSION TRANSACTION ISOLATION LEVEL {level}")).await;
                            let its = a.ask(&q.replace('@', how)).await.map(|r| r.len());
                            let free = b.ask("SELECT id FROM j FORCE INDEX (PRIMARY) WHERE id > 0 ORDER BY id FOR UPDATE SKIP LOCKED").await.map(|r| r.len()).unwrap();
                            // The next worker does the same; one that would wait is told so.
                            let next = if q.contains('@') { b.ask(&q.replace('@', how).replace("FOR UPDATE", if how.contains("SKIP") { "FOR UPDATE" } else { "FOR UPDATE NOWAIT" })).await } else { Ok(vec![]) };
                            // And somebody adds a job. (Asked where it's cheap to wait.)
                            let adds = if level == "REPEATABLE READ" && n == 20 && *how != "FOR UPDATE SKIP LOCKED" && waiting != "all" && (q.contains("LIMIT 1 @") || q.starts_with("UPDATE")) && !q.contains("SELECT id") {
                                b.all("BEGIN").await;
                                let said = b.ask("INSERT INTO j (state, run_at, priority) VALUES ('new', 42, 1)").await;
                                b.all("ROLLBACK").await;
                                match said { Ok(_) => ", a new job goes in", Err(1205) => ", a new job waits", Err(e) => panic!("{e}") }
                            } else { "" };
                            a.all("ROLLBACK").await;
                            // (Deleted rows are gone for whoever looks without waiting.)
                            out.insert(format!("{n} rows, key: {keys}, waiting: {waiting}: {level}: {}", q.replace('@', how)), format!("{}, locked {}, next {}{adds}", its.map_or_else(|e| e.to_string(), |r| format!("rows {r}")), n - free, next.map_or_else(|e| e.to_string(), |r| r.len().to_string())));
                        }
                    }
                }
            }
        }
    }
    out
}

/// By answer, below each table's name: most questions have the same.
fn packed(all: &BTreeMap<String, String>) -> String {
    let mut tables: BTreeMap<&str, BTreeMap<&str, Vec<&str>>> = BTreeMap::new();
    for (k, v) in all {
        let at = k.find(": R").unwrap();
        tables.entry(&k[..at]).or_default().entry(v).or_default().push(&k[at + 2..]);
    }
    let questions: std::collections::BTreeSet<&str> = tables.values().flat_map(|t| t.values().flatten().copied()).collect();
    let number: BTreeMap<&str, usize> = questions.iter().enumerate().map(|(n, q)| (*q, n)).collect();
    let mut out: String = questions.iter().map(|q| format!("? {q}\n")).collect();
    for (t, answers) in tables {
        out += &format!("# {t}\n");
        for (a, l) in answers {
            out += &format!("{a} <= {}\n", l.iter().map(|q| number[q].to_string()).collect::<Vec<_>>().join(" "));
        }
    }
    out
}

fn unpacked(text: &str) -> BTreeMap<String, String> {
    let questions: Vec<&str> = text.lines().filter_map(|l| l.strip_prefix("? ")).collect();
    let (mut out, mut table) = (BTreeMap::new(), "");
    for l in text.lines() {
        if let Some(t) = l.strip_prefix("# ") {
            table = t;
        } else if let Some((a, l)) = l.split_once(" <= ").filter(|_| !l.starts_with("? ")) {
            out.extend(l.split(' ').map(|n| (format!("{table}: {}", questions[n.parse::<usize>().unwrap()]), a.to_string())));
        }
    }
    out
}

fn number(s: &str, after: &str) -> usize {
    s.split(after).nth(1).and_then(|r| r.split(',').next()).and_then(|r| r.trim().parse().ok()).unwrap_or(usize::MAX)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn q1_what_a_worker_locks() {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rv_queue.txt");
    if let Ok(url) = std::env::var("RV_MYSQL") {
        let mut c = mysql_async::Conn::new(mysql_async::Opts::from_url(&url).unwrap()).await.unwrap();
        c.query_drop("CREATE DATABASE IF NOT EXISTS rvq").await.unwrap();
        let mut both = Vec::new();
        for _ in 0..2 {
            let mut c = mysql_async::Conn::new(mysql_async::Opts::from_url(&url).unwrap()).await.unwrap();
            c.query_drop("USE rvq").await.unwrap();
            both.push(Worker::Theirs(c));
        }
        let b = both.pop().unwrap();
        let theirs = told(both.pop().unwrap(), b, &KEYS).await;
        std::fs::write(file, packed(&theirs)).unwrap();
        c.query_drop("DROP DATABASE rvq").await.unwrap();
        println!("{} answers of the real server", theirs.len());
    }
    let theirs = unpacked(&std::fs::read_to_string(file).unwrap());
    // (It waits a second wherever a new job does: the tables side by side.)
    let mut each = tokio::task::JoinSet::new();
    for table in KEYS {
        each.spawn(async move {
            let s = Server::start().await;
            let (a, b) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
            told(Worker::Ours(Box::new(a)), Worker::Ours(Box::new(b)), &[table]).await
        });
    }
    let ours: BTreeMap<String, String> = each.join_all().await.into_iter().flatten().collect();
    assert_eq!(ours.len(), theirs.len());
    let (mut same, mut fewer, mut wrong) = (0, 0, Vec::new());
    for (k, o) in &ours {
        let t = &theirs[k];
        let (locked, theirs_locked) = (number(o, "locked "), number(t, "locked "));
        let (next, theirs_next) = (o.split("next ").nth(1).unwrap(), t.split("next ").nth(1).unwrap());
        // Worse: it finds other rows, more of them are locked, or the next one is worse off than there.
        let gets = |s: &str| match s.split(',').next().unwrap() { "3572" => -1i64, r => r.parse().unwrap() };
        if o == t {
            same += 1;
        } else if o.split(',').next() != t.split(',').next() || locked > theirs_locked || gets(next) < gets(theirs_next) || o.contains("waits") && !t.contains("waits") {
            wrong.push(format!("{k}: {o}; MySQL: {t}"));
        } else {
            fewer += 1;
        }
    }
    println!("{same} the same, {fewer} with fewer locked, {} worse:\n{}", wrong.len(), wrong.join("\n"));
    // What is left (104 on 2026-12-27; it moves with the planner): `state IN (…)` and some others aren't read in the order
    // of `id` but sorted, so all rows that fit are locked, and at REPEATABLE READ conditions on later parts of an index
    // aren't asked before a row is locked. All of it is of rows that wait, and none may be of all there are.
    let far = |w: &&String| {
        let (o, t) = w.split_once("; MySQL: ").unwrap();
        let (o, t) = (number(&o[o.rfind(": ").unwrap()..], "locked "), number(t, "locked "));
        o > t + 20 && o * 5 > t * 6
    };
    let far: Vec<_> = wrong.iter().filter(far).collect();
    assert!(far.is_empty() && wrong.len() <= 110, "{} worse, {} by far:\n{far:#?}", wrong.len(), far.len());
}
