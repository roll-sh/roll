//! Random schemas, data and queries on the engine and on the real MySQL 8.4.13, whose answers must
//! be the same. A difference is made as small as it gets and printed as a script for
//! `tests/compat/sql/random/`.
//!
//! MySQL has wrong answers of its own, so every difference is asked again with most of its
//! optimizer off: where its two answers differ, either is right.
//!
//! ```text
//! ROLL_RANDOM_URL=mysql://root@127.0.0.1:3307 ROLL_RANDOM_OTHER=mysql://…   the real one, and ours
//!                           (cargo test -p mysql-engine --test random -- --nocapture)
//!                           Without OTHER the real server's two optimizers are compared: what the
//!                           generator leaves undetermined, and MySQL's own bugs. Nothing fails.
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

    /// The schema anew: rows that follow each other into one table go in one statement.
    async fn setup(&mut self, statements: &[String]) {
        for sql in [format!("DROP DATABASE IF EXISTS {}", self.database), format!("CREATE DATABASE {}", self.database), format!("USE {}", self.database)] {
            self.session.quiet(&sql, true).await;
        }
        let mut joined: Vec<String> = Vec::new();
        for sql in statements {
            let row = |s: &str| s.starts_with("INSERT INTO").then(|| s.find(" VALUES (")).flatten();
            match (row(sql), joined.last_mut()) {
                (Some(at), Some(last)) if last.starts_with(&sql[..at + 8]) => {
                    last.push_str(", ");
                    last.push_str(&sql[at + 8..]);
                }
                _ => joined.push(sql.clone()),
            }
        }
        for sql in joined {
            self.session.quiet(&sql, true).await;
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

/// Tokens as SQL again: MySQL wants a function's name and its parenthesis together.
fn join(tokens: &[String]) -> String {
    tokens.join(" ").replace(" (", "(")
}

/// The real server, itself with most of its optimizer off (on the same data), and who is compared.
struct Sides {
    real: Side,
    plain: Side,
    other: Side,
}

const PLAIN: &str = "SET optimizer_switch = 'hash_join=off,block_nested_loop=off,semijoin=off,materialization=off,derived_merge=off,index_merge=off,mrr=off,index_condition_pushdown=off,derived_condition_pushdown=off,use_index_extensions=off'";

impl Sides {
    async fn set_up(&mut self, statements: &[String]) {
        tokio::join!(self.real.setup(statements), self.other.setup(statements));
        self.plain.session.quiet(&format!("USE {}", self.plain.database), true).await;
    }

    async fn ask(&mut self, q: &Query) -> (Answer, Answer) {
        tokio::join!(self.real.ask(q), self.other.ask(q))
    }

    /// Whether the real server answers it with rows, in both ways the same.
    async fn sure(&mut self, q: &Query, a: &Answer) -> bool {
        matches!(a, Answer::Rows(_)) && (q.write || self.plain.ask(q).await == *a)
    }
}

/// `itself`: the real server's two optimizers are what is compared, so it can't be sure.
async fn minimise(sides: &mut Sides, setup: &[String], q: Query, itself: bool) -> (Vec<String>, Query) {
    let Query { fold, ordered, write, .. } = q;
    let with = |sql: String| Query { sql, fold, ordered, write };
    let until = Instant::now() + Duration::from_secs(15);
    let mut sql = q.sql;
    let sides = tokio::sync::Mutex::new(sides);
    let bad = async |q: &Query| {
        let mut sides = sides.lock().await;
        let (a, b) = sides.ask(q).await;
        differ(&a, &b) && matches!(a, Answer::Rows(_)) && (itself || sides.sure(q, &a).await)
    };
    if !write {
        // The last ORDER BY stays: without it the order wouldn't be determined.
        let mut words = tokens(&sql);
        let order = words.iter().rposition(|w| w == "ORDER").filter(|_| ordered);
        let order = words.split_off(order.unwrap_or(words.len()));
        let less = shrink(words, until, async |t| bad(&with(join(&[t, &order[..]].concat()))).await).await;
        sql = join(&[less, order].concat());
    }
    let q = with(sql);
    let setup = shrink(setup.to_vec(), until + Duration::from_secs(15), async |s| {
        sides.lock().await.set_up(s).await;
        bad(&q).await
    });
    let setup = setup.await;
    sides.lock().await.set_up(&setup).await;
    (setup, q)
}

#[tokio::test(flavor = "multi_thread")]
async fn random_queries_have_the_real_servers_answers() {
    let Ok(url) = std::env::var("ROLL_RANDOM_URL") else { return };
    let number = |name: &str, or: u64| std::env::var(name).map_or(or, |v| v.parse().expect("a number"));
    let other = std::env::var("ROLL_RANDOM_OTHER").ok();
    let itself = other.is_none();
    let mut sides = Sides {
        real: Side::open(&url, "roll_random_a").await,
        plain: Side::open(&url, "roll_random_a").await,
        other: Side::open(other.as_deref().unwrap_or(&url), "roll_random_b").await,
    };
    let same = if itself { &mut sides.other } else { &mut sides.plain };
    let said = same.session.quiet(PLAIN, true).await;
    assert!(said.starts_with("  ok"), "{said}");
    let until = Instant::now() + Duration::from_secs(number("ROLL_RANDOM_SECS", 30));
    let (mut seed, mut asked, mut found, mut unsure, mut unread) = (number("ROLL_RANDOM_SEED", 1), 0, 0, 0, 0);
    let mut errors: BTreeMap<u16, (usize, String)> = BTreeMap::new();
    while Instant::now() < until && found + unread < 10 {
        let mut r = Rng::new(seed);
        let schema = generate::schema(&mut r);
        let mut done = schema.setup.clone();
        sides.set_up(&done).await;
        for _ in 0..200 {
            let q = generate::query(&mut r, &schema);
            let (a, b) = sides.ask(&q).await;
            asked += 1;
            if let (Answer::Rows(_), Err(e)) = (&a, mysql_parser::parse(q.sql.as_bytes(), &mysql_parser::Mode::default())) {
                unread += 1;
                println!("-- the parser refuses it: {e}\n{};\n", q.sql);
            }
            if let Answer::Error(code, text) = &a {
                errors.entry(*code).or_insert_with(|| (0, format!("{text}\n    {}", q.sql))).0 += 1;
            }
            if differ(&a, &b) && !itself && !q.write && !differ(&sides.plain.ask(&q).await, &b) {
                unsure += 1;
            } else if differ(&a, &b) {
                found += 1;
                let (setup, q) = minimise(&mut sides, &done, q, itself).await;
                let (a, b) = sides.ask(&q).await;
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
    println!("{asked} statements, schemas up to seed {seed}, {found} differences, {unsure} where MySQL differs with itself; it refused:");
    for (code, (n, text)) in errors {
        println!("  {n} x {code}: {text}");
    }
    assert_eq!(unread, 0, "statements the parser refuses");
    assert!(itself || found == 0, "{found} differences");
}
