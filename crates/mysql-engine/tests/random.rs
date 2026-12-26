//! Random schemas, data and queries on the engine and on the real MySQL 8.4.13, whose answers must
//! be the same. A difference is made as small as it gets and printed as a script for
//! `tests/compat/sql/random/`.
//!
//! ```text
//! ROLL_RANDOM_URL=mysql://root@127.0.0.1:3307 cargo test -p mysql-engine --test random -- --nocapture
//! ROLL_RANDOM_OTHER=…       the server to compare with it; by default the real one again with
//!                           another optimizer, which finds what the generator leaves undetermined
//! ROLL_RANDOM_SEED=1        the first schema       ROLL_RANDOM_SECS=30    how long
//! ```

#[path = "random/generate.rs"]
mod generate;
#[path = "compat/target.rs"]
#[allow(dead_code)]
mod target;

use generate::{Query, Rng};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use target::Session;

struct Side {
    session: Session,
    database: &'static str,
}

impl Side {
    async fn open(url: &str, database: &'static str) -> Side {
        let mut session = target::connect(url, "information_schema").await.expect("a connection");
        session.quiet("SET SESSION max_execution_time = 5000", true).await;
        Side { session, database }
    }

    async fn setup(&mut self, statements: &[String]) {
        for sql in [format!("DROP DATABASE IF EXISTS {}", self.database), format!("CREATE DATABASE {}", self.database), format!("USE {}", self.database)] {
            self.session.quiet(&sql, true).await;
        }
        for sql in statements {
            self.session.quiet(sql, true).await;
        }
    }

    async fn ask(&mut self, q: &Query) -> Answer {
        let text = self.session.quiet(&q.sql, q.ordered).await;
        match text.strip_prefix("  error ") {
            Some(e) => Answer::Error(e.split(' ').next().unwrap().parse().unwrap(), e.trim().to_string()),
            None if q.fold => Answer::Rows(fold(&text)),
            None => Answer::Rows(text),
        }
    }
}

#[derive(Debug, PartialEq)]
enum Answer {
    Rows(String),
    Error(u16, String),
}

/// Equal strings of the case and accent insensitive collations as one, then the rows sorted again.
fn fold(text: &str) -> String {
    let folded = text.to_lowercase().replace('é', "e");
    let mut lines: Vec<&str> = folded.lines().collect();
    lines.sort_unstable();
    lines.join("\n")
}

/// Errors that depend on which rows a plan looks at: out of range, bad dates, too many rows, time.
fn plan_dependent(code: u16) -> bool {
    [1690, 1292, 1242, 3024, 1366, 1264, 1406, 1365, 1441].contains(&code)
}

fn differ(a: &Answer, b: &Answer) -> bool {
    match (a, b) {
        (Answer::Rows(a), Answer::Rows(b)) => a != b,
        (Answer::Error(a, _), Answer::Error(b, _)) => a != b && !plan_dependent(*a) && !plan_dependent(*b),
        (Answer::Error(e, _), _) | (_, Answer::Error(e, _)) => !plan_dependent(*e),
    }
}

/// Words, quoted strings and signs: what the minimiser takes away.
fn tokens(sql: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut c = sql.chars().peekable();
    while let Some(x) = c.next() {
        let mut t = x.to_string();
        if x == '\'' {
            for y in c.by_ref() {
                t.push(y);
                if y == '\'' {
                    break;
                }
            }
        } else if x.is_alphanumeric() || x == '_' {
            while let Some(y) = c.next_if(|y| y.is_alphanumeric() || "_.'".contains(*y)) {
                t.push(y);
                if y == '\'' {
                    t.extend(c.by_ref().take_while(|z| *z != '\''));
                    t.push('\'');
                    break;
                }
            }
        } else if "<>=".contains(x) {
            while let Some(y) = c.next_if(|y| "<>=".contains(*y)) {
                t.push(y);
            }
        }
        if !x.is_whitespace() {
            out.push(t);
        }
    }
    out
}

/// Takes away as much of `items` as leaves `bad` true, in halves, then in ever smaller pieces.
async fn shrink(mut items: Vec<String>, until: Instant, mut bad: impl AsyncFnMut(&[String]) -> bool) -> Vec<String> {
    let mut size = items.len().div_ceil(2);
    while size > 0 && Instant::now() < until {
        let (mut at, mut less) = (0, false);
        while at < items.len() && Instant::now() < until {
            let end = (at + size).min(items.len());
            let tried = [&items[..at], &items[end..]].concat();
            if bad(&tried).await {
                items = tried;
                less = true;
            } else {
                at += size;
            }
        }
        if !less || size > 1 {
            size /= 2;
        }
    }
    items
}

async fn minimise(real: &mut Side, other: &mut Side, setup: &[String], q: Query) -> (Vec<String>, Query) {
    let Query { fold, ordered, write, .. } = q;
    let with = |sql: String| Query { sql, fold, ordered, write };
    let until = Instant::now() + Duration::from_secs(20);
    let mut sql = q.sql;
    if !write {
        let words = shrink(tokens(&sql), until, async |t| {
            let q = with(t.join(" "));
            let a = real.ask(&q).await;
            matches!(a, Answer::Rows(_)) && differ(&a, &other.ask(&q).await)
        });
        sql = words.await.join(" ");
    }
    let q = with(sql);
    let setup = shrink(setup.to_vec(), until + Duration::from_secs(20), async |s| {
        real.setup(s).await;
        other.setup(s).await;
        let a = real.ask(&q).await;
        matches!(a, Answer::Rows(_)) && differ(&a, &other.ask(&q).await)
    });
    let setup = setup.await;
    (setup, q)
}

#[tokio::test(flavor = "multi_thread")]
async fn random_queries_have_the_real_servers_answers() {
    let Ok(url) = std::env::var("ROLL_RANDOM_URL") else { return };
    let number = |name: &str, or: u64| std::env::var(name).map_or(or, |v| v.parse().expect("a number"));
    let mut real = Side::open(&url, "roll_random_a").await;
    let mut other = match std::env::var("ROLL_RANDOM_OTHER") {
        Ok(url) => Side::open(&url, "roll_random_b").await,
        Err(_) => {
            let mut other = Side::open(&url, "roll_random_b").await;
            let off = "SET optimizer_switch = 'hash_join=off,block_nested_loop=off,semijoin=off,materialization=off,derived_merge=off,index_merge=off,mrr=off,index_condition_pushdown=off,derived_condition_pushdown=off,use_index_extensions=off'";
            let said = other.session.quiet(off, true).await;
            assert!(said.starts_with("  ok"), "{said}");
            other
        }
    };
    let until = Instant::now() + Duration::from_secs(number("ROLL_RANDOM_SECS", 30));
    let (mut seed, mut asked, mut found) = (number("ROLL_RANDOM_SEED", 1), 0, 0);
    let mut errors: BTreeMap<u16, (usize, String)> = BTreeMap::new();
    while Instant::now() < until && found < 10 {
        let mut r = Rng::new(seed);
        let schema = generate::schema(&mut r);
        let mut done = schema.setup.clone();
        real.setup(&done).await;
        other.setup(&done).await;
        for _ in 0..60 {
            let q = generate::query(&mut r, &schema);
            let (a, b) = (real.ask(&q).await, other.ask(&q).await);
            asked += 1;
            if let Answer::Error(code, text) = &a {
                errors.entry(*code).or_insert_with(|| (0, format!("{text}\n    {}", q.sql))).0 += 1;
            }
            if differ(&a, &b) {
                found += 1;
                let (setup, q) = minimise(&mut real, &mut other, &done, q).await;
                let (a, b) = (real.ask(&q).await, other.ask(&q).await);
                println!("-- seed {seed}\n{};\n{};\n-- real: {a:?}\n-- other: {b:?}\n", setup.join(";\n"), q.sql);
                break;
            }
            if q.write {
                if matches!(a, Answer::Error(..)) != matches!(b, Answer::Error(..)) {
                    break; // Their data isn't the same any more.
                }
                done.push(q.sql);
            }
        }
        seed += 1;
    }
    println!("{asked} statements, schemas up to seed {seed}, {found} differences; the real server refused:");
    for (code, (n, text)) in errors {
        println!("  {n} x {code}: {text}");
    }
    assert_eq!(found, 0);
}
