//! Random schemas, data and queries on the engine and on the real MySQL 8.4.13, whose answers must
//! be the same. A difference is made as small as it gets and printed as a script for
//! `tests/compat/sql/random/`.
//!
//! Ours is also asked on a copy of the data without secondary indexes: both must agree.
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
//! ROLL_RANDOM_USUAL=1       a shop's tables and customers' queries (random/usual.rs) instead of anything
//!                           the grammar allows (random/generate.rs)
//! ROLL_RANDOM_WORKERS=4     at once; ROLL_RANDOM_URL=a,b,c shares them among real servers
//! ```

#[path = "random/generate.rs"]
mod generate;
#[path = "compat/target.rs"]
#[allow(dead_code)]
mod target;
#[path = "random/usual.rs"]
mod usual;

use generate::{Query, Rng};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use target::Session;

struct Side {
    session: Session,
    database: String,
}

impl Side {
    async fn open(url: &str, database: String) -> Side {
        let mut session = target::connect(url, "information_schema").await.expect("a connection");
        session.quiet("SET SESSION max_execution_time = 5000", true).await;
        Side { session, database }
    }

    /// The schema anew: rows that follow each other into one table go in one statement.
    /// Answers the first statement of them that failed.
    async fn setup(&mut self, statements: &[String]) -> Option<(String, String)> {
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
        let mut failed = None;
        for sql in joined {
            let said = self.session.quiet(&sql, true).await;
            if said.starts_with("  error ") && failed.is_none() {
                failed = Some((sql, said.trim().to_string()));
            }
        }
        failed
    }

    async fn ask(&mut self, q: &Query) -> Answer {
        let text = self.session.quiet(&q.sql, q.ordered).await;
        match text.strip_prefix("  error ") {
            Some(e) => Answer::Error(e.split(' ').next().unwrap().parse().unwrap(), e.trim().to_string()),
            // (Warnings are the scripts' to compare.)
            None if q.write => Answer::Rows(text.split("  Warnings: ").next().unwrap().trim_end().to_string()),
            None if q.fold => Answer::Rows(fold(&text)),
            None => Answer::Rows(text),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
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
        // MySQL's own 1235: what it doesn't do we may.
        (Answer::Error(1235, _), _) => false,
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
    /// Ours, without secondary indexes.
    bare: Side,
    /// Ours is compared with itself: `bare` in the real server's place.
    own: bool,
}

const PLAIN: &str = "SET optimizer_switch = 'hash_join=off,block_nested_loop=off,semijoin=off,materialization=off,derived_merge=off,index_merge=off,mrr=off,index_condition_pushdown=off,derived_condition_pushdown=off,use_index_extensions=off'";

impl Sides {
    /// Answers how the two differ in it.
    async fn set_up(&mut self, statements: &[String], strict: bool) -> Option<String> {
        let bare: Vec<String> = statements.iter().map(|s| if s.starts_with("CREATE") { usual::bare(s) } else { s.clone() }).collect();
        let (a, b, _) = tokio::join!(self.real.setup(statements), self.other.setup(statements), self.bare.setup(&bare));
        self.plain.session.quiet(&format!("USE {}", self.plain.database), true).await;
        let code = |f: &Option<(String, String)>| f.as_ref().map(|(sql, e)| (sql.clone(), e.split(' ').nth(1).map(str::to_string)));
        // (Data that both refuse would leave nothing to compare.)
        (code(&a) != code(&b) || strict && a.is_some()).then(|| format!("-- real: {a:?}\n-- other: {b:?}"))
    }

    /// The two that are compared now.
    async fn ask(&mut self, q: &Query) -> (Answer, Answer) {
        if self.own {
            return tokio::join!(self.bare.ask(q), self.other.ask(q));
        }
        tokio::join!(self.real.ask(q), self.other.ask(q))
    }

    /// Whether the real server answers it in both ways the same.
    async fn sure(&mut self, q: &Query, a: &Answer) -> bool {
        self.own || q.write || !differ(&self.plain.ask(q).await, a)
    }
}

/// What a difference is, before it is minimised: the two answers without what is this query's own.
/// (Two that differ in rows are never the same.)
fn class(a: &Answer, b: &Answer) -> Option<String> {
    let named = |e: &str| e.split('\'').step_by(2).collect::<Vec<_>>().join("…");
    match (a, b) {
        (Answer::Rows(_), Answer::Rows(_)) => None,
        (Answer::Error(code, _), Answer::Rows(_)) => Some(format!("{code} is answered")),
        (_, Answer::Error(_, e)) => Some(named(e)),
    }
}

/// `itself`: the real server's two optimizers are what is compared, so it can't be sure.
async fn minimise(sides: &mut Sides, setup: &[String], q: Query, itself: bool) -> (Vec<String>, Query) {
    let Query { fold, ordered, write, .. } = q;
    let with = |sql: String| Query { sql, fold, ordered, write };
    let (a, b) = sides.ask(&q).await;
    let what = class(&a, &b);
    let was = if let Answer::Error(code, _) = &a { Some(*code) } else { None };
    let mut sql = q.sql;
    let sides = tokio::sync::Mutex::new(sides);
    let bad = async |q: &Query| {
        let mut sides = sides.lock().await;
        let (a, b) = sides.ask(q).await;
        // (Also the real server's side stays what it was: rows, or the same error.)
        let code = |a: &Answer| if let Answer::Error(code, _) = a { Some(*code) } else { None };
        differ(&a, &b) && class(&a, &b) == what && code(&a) == was && (itself || sides.sure(q, &a).await)
    };
    // The rows first: with fewer of them each try of the query is faster.
    let less = async |statements: Vec<String>, q: Query| {
        let until = Instant::now() + Duration::from_secs(8);
        let set = shrink(statements, until, async |s| {
            sides.lock().await.set_up(s, false).await;
            bad(&q).await
        });
        let set = set.await;
        sides.lock().await.set_up(&set, false).await;
        set
    };
    let mut setup = less(setup.to_vec(), with(sql.clone())).await;
    if !write {
        // The last ORDER BY stays: without it the order wouldn't be determined.
        let mut words = tokens(&sql);
        let order = words.iter().rposition(|w| w == "ORDER").filter(|_| ordered);
        let order = words.split_off(order.unwrap_or(words.len()));
        let until = Instant::now() + Duration::from_secs(12);
        let kept = shrink(words, until, async |t| bad(&with(join(&[t, &order[..]].concat()))).await).await;
        sql = join(&[kept, order].concat());
        setup = less(setup, with(sql.clone())).await;
    }
    (setup, with(sql))
}

#[derive(Default)]
struct Seen {
    asked: usize,
    found: usize,
    unsure: usize,
    /// How many answered rows, and how many rows that were.
    full: usize,
    rows: usize,
    /// Ours with indexes against ours without.
    own: usize,
    unread: usize,
    /// Classes that were reported.
    known: std::collections::HashMap<String, usize>,
    /// What the real server refuses, by code: how many, and one.
    refused: BTreeMap<u16, (usize, String)>,
}

/// Schemas from `seed` on, each `step` further, until the time is over.
async fn work(mut sides: Sides, mut seed: u64, step: u64, until: Instant, itself: bool, usual: bool, seen: Arc<Mutex<Seen>>) {
    while Instant::now() < until {
        let mut r = Rng::new(seed);
        let shop = usual.then(|| usual::World::new(&mut r));
        let schema = (!usual).then(|| generate::schema(&mut r));
        let mut done = shop.as_ref().map(|w| &w.setup).or(schema.as_ref().map(|s| &s.setup)).unwrap().clone();
        let differs = sides.set_up(&done, true).await;
        if let Some(how) = differs {
            seen.lock().unwrap().found += 1;
            println!("-- seed {seed}: the schema\n{how}\n");
            seed += step;
            continue;
        }
        for _ in 0..200 {
            if Instant::now() > until {
                break;
            }
            let q = match (&shop, &schema) {
                (Some(w), _) => w.query(&mut r),
                (_, schema) => generate::query(&mut r, schema.as_ref().unwrap()),
            };
            let (a, b) = sides.ask(&q).await;
            let c = sides.bare.ask(&q).await;
            if let (Answer::Rows(text), false) = (&a, q.write) {
                let rows = text.rsplit("rows ").next().and_then(|n| n.trim().parse().ok()).unwrap_or(0);
                let mut seen = seen.lock().unwrap();
                seen.full += (rows > 0) as usize;
                seen.rows += rows;
            }
            if !itself && differ(&c, &b) {
                let mut now = seen.lock().unwrap();
                now.own += 1;
                let many = now.own > 6;
                drop(now);
                if !many {
                    sides.own = true;
                    let (setup, q) = minimise(&mut sides, &done, q.clone(), false).await;
                    let (c, b) = sides.ask(&q).await;
                    sides.own = false;
                    println!("-- seed {seed}: OURS DIFFERS WITH ITSELF\n{};\n{};\n-- without indexes: {c:?}\n-- with: {b:?}\n", setup.join(";\n"), q.sql);
                    sides.set_up(&done, false).await;
                }
            }
            if let Answer::Error(code, text) = &a {
                let mut seen = seen.lock().unwrap();
                seen.refused.entry(*code).or_insert_with(|| (0, format!("{text}\n    {}", q.sql))).0 += 1;
            }
            if let (Answer::Rows(_), Err(e)) = (&a, mysql_parser::parse(q.sql.as_bytes(), &mysql_parser::Mode::default())) {
                seen.lock().unwrap().unread += 1;
                println!("-- the parser refuses it: {e}\n{};\n", q.sql);
            }
            seen.lock().unwrap().asked += 1;
            if differ(&a, &b) {
                if !itself && !sides.sure(&q, &a).await {
                    seen.lock().unwrap().unsure += 1;
                    continue;
                }
                let known = class(&a, &b).is_some_and(|c| {
                    let mut seen = seen.lock().unwrap();
                    let n = seen.known.entry(c).or_default();
                    *n += 1;
                    *n > 1
                });
                if !known {
                    seen.lock().unwrap().found += 1;
                    let again = sides.other.ask(&q).await == b;
                    let plan = Query { sql: format!("EXPLAIN {}", q.sql), fold: false, ordered: true, write: false };
                    let plan = if matches!((&a, &b), (_, Answer::Rows(_)) | (_, Answer::Error(1712, _))) { sides.other.ask(&plan).await } else { b.clone() };
                    let first = (a.clone(), b.clone(), q.sql.clone());
                    let (setup, q) = minimise(&mut sides, &done, q.clone(), itself).await;
                    let (a, b) = sides.ask(&q).await;
                    if !differ(&a, &b) {
                        let (a, b, sql) = first;
                        println!("-- seed {seed}: ONLY ONCE, after {} statements: what is stored matters. Asked again at once the same: {again}\n{sql};\n-- real: {a:?}\n-- other: {b:?}\n-- its plan: {plan:?}\n", done.len());
                        sides.set_up(&done, false).await;
                        continue;
                    }
                    println!("-- seed {seed}\n{};\n{};\n-- real: {a:?}\n-- other: {b:?}\n", setup.join(";\n"), q.sql);
                    sides.set_up(&done, false).await;
                }
            }
            if q.write {
                if a != b || c != b {
                    break; // Their data isn't the same any more.
                }
                if matches!(a, Answer::Rows(_)) {
                    done.push(q.sql);
                }
            }
        }
        seed += step;
    }
}

#[test]
fn only_secondary_indexes_are_left_out() {
    let sql = "CREATE TABLE t (id INT, a TEXT, PRIMARY KEY (id), UNIQUE KEY (id, a(3)), KEY (a(8) DESC, id), KEY (id)) COLLATE x";
    assert_eq!(usual::bare(sql), "CREATE TABLE t (id INT, a TEXT, PRIMARY KEY (id), UNIQUE KEY (id, a(3))) COLLATE x");
}

#[tokio::test(flavor = "multi_thread")]
async fn random_queries_have_the_real_servers_answers() {
    let Ok(urls) = std::env::var("ROLL_RANDOM_URL") else { return };
    let number = |name: &str, or: u64| std::env::var(name).map_or(or, |v| v.parse().expect("a number"));
    let other = std::env::var("ROLL_RANDOM_OTHER").ok();
    let itself = other.is_none();
    let usual = std::env::var("ROLL_RANDOM_USUAL").is_ok();
    let (seed, workers) = (number("ROLL_RANDOM_SEED", 1), number("ROLL_RANDOM_WORKERS", 4));
    let until = Instant::now() + Duration::from_secs(number("ROLL_RANDOM_SECS", 30));
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let mut all = Vec::new();
    for n in 0..workers {
        let url = urls.split(',').cycle().nth(n as usize).unwrap();
        let mut sides = Sides {
            real: Side::open(url, format!("roll_random_a{n}")).await,
            plain: Side::open(url, format!("roll_random_a{n}")).await,
            other: Side::open(other.as_deref().unwrap_or(url), format!("roll_random_b{n}")).await,
            bare: Side::open(other.as_deref().unwrap_or(url), format!("roll_random_c{n}")).await,
            own: false,
        };
        let same = if itself { &mut sides.other } else { &mut sides.plain };
        let said = same.session.quiet(PLAIN, true).await;
        assert!(said.starts_with("  ok"), "{said}");
        all.push(work(sides, seed + n, workers, until, itself, usual, seen.clone()));
    }
    // (What they wait for are the servers.)
    futures::future::join_all(all).await;
    let seen = seen.lock().unwrap();
    println!("{} statements, {} differences, {} where MySQL differs with itself, {} where ours does without its indexes", seen.asked, seen.found, seen.unsure, seen.own);
    println!("{} queries answered rows, {} in all", seen.full, seen.rows);
    let mut known: Vec<_> = seen.known.iter().collect();
    known.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
    for (class, n) in known {
        println!("  {n} x here: {class}");
    }
    println!("MySQL refused:");
    for (code, (n, text)) in &seen.refused {
        println!("  {n} x {code}: {text}");
    }
    assert_eq!(seen.unread, 0, "statements the parser refuses");
    assert!(itself || seen.found + seen.own == 0, "{} differences", seen.found);
}
