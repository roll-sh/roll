//! Random schemas, data and queries on the engine and on the real MySQL 8.4.13, whose answers must
//! be the same. A difference is made as small as it gets and printed as a script for
//! `tests/compat/sql/random/`.
//!
//! Ours is also asked on a copy of the data without secondary indexes: both must agree. After each
//! write all tables are compared, and each index of ours with its table.
//!
//! MySQL has wrong answers of its own, and some writes depend on the order of the rows, so every
//! difference is asked again of a copy without secondary indexes and with most of the optimizer off:
//! where its two answers differ, either is right.
//!
//! ```text
//! ROLL_RANDOM_URL=mysql://root@127.0.0.1:3307 ROLL_RANDOM_OTHER=mysql://…   the real one, and ours
//!                           (cargo test -p mysql-engine --test random -- --nocapture)
//!                           Without OTHER the real server's two optimizers are compared: what the
//!                           generator leaves undetermined, and MySQL's own bugs. Nothing fails.
//! ROLL_RANDOM_SEED=1        the first schema, or the first of each worker: 7,12,30
//! ROLL_RANDOM_SECS=30       how long
//! ROLL_RANDOM_USUAL=1       a shop's tables and customers' queries (random/usual.rs) instead of anything
//!                           the grammar allows (random/generate.rs)
//! ROLL_RANDOM_WORDS=1       words in the languages' collations (random/words.rs)
//! ROLL_RANDOM_PARAMS=texts  each query prepared, its literals as parameters: numbers as texts (PHP), or `typed` (Go, Java)
//! ROLL_RANDOM_WORKERS=4     at once; ROLL_RANDOM_URL=a,b,c shares them among real servers
//! ```

#[path = "random/generate.rs"]
mod generate;
#[path = "compat/params.rs"]
#[allow(dead_code)]
mod params;
#[path = "compat/script.rs"]
#[allow(dead_code)]
mod script;
#[path = "compat/target.rs"]
#[allow(dead_code)]
mod target;
#[path = "random/usual.rs"]
mod usual;
#[path = "random/words.rs"]
mod words;

use generate::{Query, Rng};
use params::Numbers;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use target::Session;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

/// What the side's second connection is asked.
const SECOND: &str = "/*2*/ ";

struct Side {
    session: Session,
    second: Session,
    database: String,
    /// The CREATE statements of what is there, when nothing changed a definition since. Only the real
    /// server's tables are emptied instead of made anew: there each takes a tenth of a second.
    made: Option<Vec<String>>,
    real: bool,
}

impl Side {
    async fn open(url: &str, database: String, real: bool) -> Side {
        let mut session = target::connect(url, "information_schema").await.expect("a connection");
        let mut second = target::connect(url, "information_schema").await.expect("a second connection");
        for s in [&mut session, &mut second] {
            for name in ["max_execution_time = 5000", "innodb_lock_wait_timeout = 1", "lock_wait_timeout = 1"] {
                let said = s.quiet(&format!("SET SESSION {name}"), true).await;
                assert!(said.starts_with("  ok"), "{name}: {said}");
            }
        }
        Side { session, second, database, made: None, real }
    }

    /// The answer to one statement, or to several with ";\n" between them, whose errors are codes only.
    async fn say(&mut self, sql: &str, ordered: bool) -> String {
        self.say_with(sql, ordered, None).await
    }

    async fn say_with(&mut self, sql: &str, ordered: bool, numbers: Option<Numbers>) -> String {
        let several = sql.contains(";\n");
        let mut all = String::new();
        for one in sql.split(";\n") {
            if ["ALTER ", "CREATE ", "DROP ", "TRUNCATE "].iter().any(|w| one.trim_start_matches(SECOND).starts_with(w)) {
                self.made = None;
            }
            let (session, one) = match one.strip_prefix(SECOND) {
                Some(one) => (&mut self.second, one),
                None => (&mut self.session, one),
            };
            let said = match numbers.and_then(|n| params::parameters(one, n)) {
                Some((sql, values)) => match session.execute(&sql, values, &[], ordered).await {
                    Ok(reply) if reply.text.contains("  connection lost") => panic!("{}: {sql}", reply.text),
                    Ok(reply) => without_zeros(&reply.text),
                    Err(code) => format!("  error {code} 00000 can't be prepared"),
                },
                None if numbers.is_some() => without_zeros(&session.quiet(one, ordered).await),
                None => session.quiet(one, ordered).await,
            };
            match said.strip_prefix("  error ") {
                Some(e) if several => all += &format!("  refused {}\n", e.split(' ').next().unwrap()),
                // (Warnings are the scripts' to compare.)
                _ if said.starts_with("  ok ") => all += &format!("{}\n", said.split("  Warnings: ").next().unwrap().trim_end()),
                _ => all += &said,
            }
        }
        all
    }

    /// The rows of an answer.
    async fn rows(&mut self, sql: &str) -> Vec<String> {
        let text = self.session.quiet(sql, true).await;
        let lines = text.lines().filter(|l| !l.starts_with("  = ") && !l.starts_with("  rows "));
        lines.map(|l| l.trim_start().to_string()).collect()
    }

    /// The schema anew: rows that follow each other into one table go in one statement.
    /// Answers the first statement of them that failed.
    async fn setup(&mut self, statements: &[String]) -> Option<(String, String)> {
        let (d, second) = (self.database.clone(), SECOND);
        self.say(&format!("ROLLBACK;\n{second}ROLLBACK;\nSET foreign_key_checks = 1;\nSET @n = NULL"), true).await;
        let create: Vec<String> = statements.iter().filter(|s| s.starts_with("CREATE ")).cloned().collect();
        let again = self.made.take().is_some_and(|m| m == create);
        if again {
            // (Its triggers go first, and come with the statements again.)
            let name = |s: &String| s.split(' ').nth(2).unwrap().to_string();
            let (triggers, tables): (Vec<_>, Vec<_>) = create.iter().partition(|s| s.starts_with("CREATE TRIGGER"));
            let mut empty: Vec<String> = triggers.into_iter().map(|s| format!("DROP TRIGGER {}", name(s))).collect();
            empty.push("SET foreign_key_checks = 0".into());
            empty.extend(tables.into_iter().map(|s| format!("DELETE FROM {}", name(s))));
            empty.push("SET foreign_key_checks = 1".into());
            let said = self.say(&empty.join(";\n"), true).await;
            assert!(!said.contains("refused"), "{empty:?}: {said}");
        } else {
            self.say(&format!("DROP DATABASE IF EXISTS {d};\nCREATE DATABASE {d};\nUSE {d};\n{second}USE {d}"), true).await;
        }
        let plain = |s: &String| (s.starts_with("CREATE TABLE ") || s.starts_with("CREATE TRIGGER ")) && !s.contains("AUTO_INCREMENT");
        let mut keep = self.real && create.iter().all(plain) && !statements.iter().any(|s| s.contains("ALTER ") || s.contains("DROP "));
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
            if again && sql.starts_with("CREATE TABLE ") {
                continue;
            }
            let said = self.say(&sql, true).await;
            keep &= !(sql.starts_with("CREATE ") && said.starts_with("  error "));
            if said.starts_with("  error ") && failed.is_none() {
                failed = Some((sql, said.trim().to_string()));
            }
        }
        self.made = keep.then_some(create);
        failed
    }

    async fn ask(&mut self, q: &Query) -> Answer {
        let text = self.say_with(&q.sql, q.ordered, *PARAMS.get_or_init(params)).await;
        match text.strip_prefix("  error ") {
            Some(e) => Answer::Error(e.split(' ').next().unwrap().parse().unwrap(), e.trim().to_string()),
            None if q.fold => Answer::Rows(fold(&text)),
            None => Answer::Rows(text),
        }
    }
}

static PARAMS: OnceLock<Option<Numbers>> = OnceLock::new();

fn params() -> Option<Numbers> {
    std::env::var("ROLL_RANDOM_PARAMS").ok().map(|n| Numbers::named(&n).unwrap_or_else(|| panic!("ROLL_RANDOM_PARAMS={n}")))
}

/// MySQL's alone: a place that takes no parameter (1210), two parameters that it can't know to be the same (1055 of a
/// GROUP BY), and `-?`, which it takes for unsigned.
fn refuses_parameters(a: &Answer) -> bool {
    PARAMS.get().is_some_and(Option::is_some)
        && matches!(a, Answer::Error(code, text) if *code == 1210 || text.contains("can't be prepared") || text.contains("out of range in '-(?)'"))
}

/// How many decimals a number of a parameter has isn't compared.
fn without_zeros(text: &str) -> String {
    let number = |cell: &str| match cell.trim_start_matches('-').split_once('.') {
        Some((a, b)) if [a, b].iter().all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) => cell.trim_end_matches('0').trim_end_matches('.').to_string(),
        _ => cell.to_string(),
    };
    let line = |l: &str| match l.strip_prefix("  ") {
        Some(l) if !l.starts_with("= ") => format!("  {}\n", l.split(" | ").map(number).collect::<Vec<_>>().join(" | ")),
        _ => format!("{l}\n"),
    };
    text.lines().map(line).collect()
}

#[derive(Clone, Debug, PartialEq)]
enum Answer {
    Rows(String),
    Error(u16, String),
}

impl Answer {
    /// For a lock, in vain: which rows are locked depends on the plan.
    fn waited(&self) -> bool {
        match self {
            Answer::Rows(text) => text.contains("  refused 1205\n") || text.contains("  refused 1213\n"),
            Answer::Error(code, _) => [1205, 1213].contains(code),
        }
    }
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

fn differ(q: &Query, a: &Answer, b: &Answer) -> bool {
    match (a, b) {
        // MySQL's own 1235: what it doesn't do we may.
        (Answer::Error(1235, _), _) => false,
        _ if a.waited() || b.waited() => false,
        // A write's order is told, or the real server is asked twice.
        (Answer::Error(a, _), Answer::Error(b, _)) if q.write => a != b,
        (Answer::Error(..), _) | (_, Answer::Error(..)) if q.write => true,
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

/// The real server, itself with most of its optimizer off and without secondary indexes, and who is
/// compared. Each has the data for itself.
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
        let (a, b, _, _) = tokio::join!(self.real.setup(statements), self.other.setup(statements), self.bare.setup(&bare), self.plain.setup(&bare));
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

    /// Whether the real server answers it in both ways the same, `a` in one of them.
    async fn sure(&mut self, q: &Query, a: &Answer) -> bool {
        if self.own {
            let (a, p) = tokio::join!(self.real.ask(q), self.plain.ask(q));
            return !differ(q, &a, &p);
        }
        !differ(q, &self.plain.ask(q).await, a)
    }

    /// After a write that all answered the same: what isn't the same any more.
    async fn apart(&mut self, itself: bool) -> Option<Apart> {
        for t in self.real.rows("SELECT table_name FROM information_schema.tables WHERE table_schema = DATABASE()").await {
            let q = Query { sql: format!("SELECT * FROM {t}"), fold: false, ordered: false, write: false };
            let (a, b, c, p) = tokio::join!(self.real.ask(&q), self.other.ask(&q), self.bare.ask(&q), self.plain.ask(&q));
            if !itself && a != p {
                return Some(Apart::Unsure);
            }
            if a != b {
                return Some(Apart::Table(q));
            }
            if b != c {
                return Some(Apart::Bare(q));
            }
        }
        if itself {
            return None;
        }
        // (The real server says which indexes there are: one that ours lacks is a difference too.)
        let all = "SELECT CONCAT_WS('/', table_name, index_name, GROUP_CONCAT(column_name ORDER BY seq_in_index SEPARATOR ', ')) FROM information_schema.statistics \
                   WHERE table_schema = DATABASE() AND index_type = 'BTREE' GROUP BY table_name, index_name HAVING COUNT(*) = COUNT(column_name)";
        let all = self.real.rows(all).await;
        let all: Vec<Vec<&str>> = all.iter().map(|i| i.split('/').collect()).collect();
        for i in all.iter().filter(|i| i[1] != "PRIMARY") {
            let id = all.iter().find(|p| p[0] == i[0] && p[1] == "PRIMARY").map_or(String::new(), |p| format!("{}, ", p[2]));
            let index = [format!("SELECT {id}{} FROM {} FORCE INDEX (`{}`)", i[2], i[0], i[1]), format!("SELECT {id}{} FROM {} USE INDEX ()", i[2], i[0])];
            if damaged(&mut self.other, &index).await.is_some() {
                return Some(Apart::Index(index));
            }
        }
        None
    }
}

enum Apart {
    /// The real server's own two answers.
    Unsure,
    Table(Query),
    /// Ours without secondary indexes has another table.
    Bare(Query),
    /// What reads the index, and the same of the table.
    Index([String; 2]),
}

/// The rows of an index of ours and of its table, if they aren't the same.
async fn damaged(ours: &mut Side, index: &[String; 2]) -> Option<String> {
    let (by, table) = (ours.session.quiet(&index[0], false).await, ours.session.quiet(&index[1], false).await);
    (by != table).then(|| format!("-- {}:\n{by}-- {}:\n{table}", index[0], index[1]))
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
    if write {
        sides.set_up(setup, false).await;
    }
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
        differ(q, &a, &b) && class(&a, &b) == what && code(&a) == was && (itself || sides.sure(q, &a).await)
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
    } else if sql.contains(";\n") {
        let parts = sql.split(";\n").map(String::from).collect();
        let kept = shrink(parts, Instant::now() + Duration::from_secs(8), async |s| {
            sides.lock().await.set_up(&setup, false).await;
            bad(&with(s.join(";\n"))).await
        });
        sql = kept.await.join(";\n");
        sides.lock().await.set_up(&setup, false).await;
    }
    (setup, with(sql))
}

static BEGAN: OnceLock<Instant> = OnceLock::new();

#[derive(Default)]
struct Seen {
    asked: usize,
    found: usize,
    unsure: usize,
    /// Of those: where ours is like neither of MySQL's two answers.
    neither: usize,
    writes: usize,
    /// After how long the first difference was found.
    first: Option<Duration>,
    /// How many answered rows, and how many rows that were.
    full: usize,
    rows: usize,
    /// Ours with indexes against ours without.
    own: usize,
    /// Indexes of ours that disagree with their table.
    damaged: usize,
    unread: usize,
    /// Classes that were reported.
    known: std::collections::HashMap<String, usize>,
    /// What the real server refuses, by code: how many, and one.
    refused: BTreeMap<u16, (usize, String)>,
}

impl Seen {
    fn found(&mut self) {
        self.found += 1;
        self.first.get_or_insert(BEGAN.get_or_init(Instant::now).elapsed());
    }
}

/// Ours with indexes and without answer differently: the first few are made small and printed.
async fn own(sides: &mut Sides, done: &[String], q: Query, seed: u64, seen: &Mutex<Seen>) {
    let many = {
        let mut seen = seen.lock().unwrap();
        seen.own += 1;
        seen.own > 6
    };
    if many {
        return;
    }
    sides.own = true;
    let (setup, q) = minimise(sides, done, q, false).await;
    let (c, b) = sides.ask(&q).await;
    sides.own = false;
    println!("-- seed {seed}: OURS DIFFERS WITH ITSELF\n{};\n{};\n-- without indexes: {c:?}\n-- with: {b:?}\n", setup.join(";\n"), q.sql);
    sides.set_up(done, false).await;
}

/// What makes the schemas and queries.
#[derive(Clone, Copy)]
enum Kind {
    Anything,
    Usual,
    Words,
}

enum World {
    Anything(generate::Schema),
    Usual(usual::World),
    Words(words::World),
}

impl World {
    fn new(kind: Kind, r: &mut Rng) -> World {
        match kind {
            Kind::Anything => World::Anything(generate::schema(r)),
            Kind::Usual => World::Usual(usual::World::new(r)),
            Kind::Words => World::Words(words::World::new(r)),
        }
    }

    fn setup(&self) -> &[String] {
        match self {
            World::Anything(w) => &w.setup,
            World::Usual(w) => &w.setup,
            World::Words(w) => &w.setup,
        }
    }

    fn query(&self, r: &mut Rng) -> Query {
        match self {
            World::Anything(w) => generate::query(r, w),
            World::Usual(w) => w.query(r),
            World::Words(w) => w.query(r),
        }
    }
}

/// Schemas from `seed` on, each `step` further, until the time is over.
async fn work(mut sides: Sides, mut seed: u64, step: u64, until: Instant, itself: bool, kind: Kind, seen: Arc<Mutex<Seen>>) {
    while Instant::now() < until {
        let mut r = Rng::new(seed);
        let world = World::new(kind, &mut r);
        let mut done = world.setup().to_vec();
        let differs = sides.set_up(&done, true).await;
        if let Some(how) = differs {
            seen.lock().unwrap().found();
            println!("-- seed {seed}: the schema\n{how}\n");
            seed += step;
            continue;
        }
        for _ in 0..200 {
            if Instant::now() > until {
                break;
            }
            let q = world.query(&mut r);
            let (a, b) = sides.ask(&q).await;
            let c = sides.bare.ask(&q).await;
            // (A read is asked again only if somebody differs.)
            let p = if !itself && (q.write || differ(&q, &a, &b) || differ(&q, &c, &b)) { Some(sides.plain.ask(&q).await) } else { None };
            let waited = q.write && [Some(&a), Some(&b), Some(&c), p.as_ref()].into_iter().flatten().any(Answer::waited);
            let sure = !waited && !refuses_parameters(&a) && p.as_ref().is_none_or(|p| !differ(&q, p, &a));
            if let (Answer::Rows(text), false) = (&a, q.write) {
                let rows = text.rsplit("rows ").next().and_then(|n| n.trim().parse().ok()).unwrap_or(0);
                let mut seen = seen.lock().unwrap();
                seen.full += (rows > 0) as usize;
                seen.rows += rows;
            }
            if !itself && sure && differ(&q, &c, &b) {
                own(&mut sides, &done, q.clone(), seed, &seen).await;
            }
            if let Answer::Error(code, text) = &a {
                let mut seen = seen.lock().unwrap();
                seen.refused.entry(*code).or_insert_with(|| (0, format!("{text}\n    {}", q.sql))).0 += 1;
            }
            for one in q.sql.split(";\n").filter(|_| matches!(a, Answer::Rows(_))) {
                if let Err(e) = mysql_parser::parse(one.trim_start_matches(SECOND).as_bytes(), &mysql_parser::Mode::default()) {
                    seen.lock().unwrap().unread += 1;
                    println!("-- the parser refuses it: {e}\n{one};\n");
                }
            }
            seen.lock().unwrap().asked += 1;
            seen.lock().unwrap().writes += q.write as usize;
            if !sure {
                let mut seen = seen.lock().unwrap();
                seen.unsure += 1;
                if differ(&q, &a, &b) && p.is_some_and(|p| differ(&q, &p, &b)) {
                    seen.neither += 1;
                    if seen.neither <= 5 {
                        println!("-- seed {seed}: LIKE NEITHER OF MYSQL'S\n{};\n-- real: {a:?}\n-- other: {b:?}\n", q.sql);
                    }
                }
            } else if differ(&q, &a, &b) {
                // (Not when a change itself went another way: what it says of its rows is another matter.)
                let changes = |a: &Answer| if let Answer::Rows(t) = a { t.lines().filter(|l| l.starts_with("  ok ")).map(String::from).collect() } else { vec![] };
                let beside = || (q.sql.contains(SECOND) && changes(&a) == changes(&b)).then(|| "what a transaction sees of another connection's change".to_string());
                let known = class(&a, &b).or_else(beside).is_some_and(|c| {
                    let mut seen = seen.lock().unwrap();
                    let n = seen.known.entry(c).or_default();
                    *n += 1;
                    *n > 1
                });
                if known && q.sql.contains(SECOND) {
                    // (Isolation: each case is looked at, also when its kind is known.)
                    println!("-- seed {seed}: AGAIN\n{};\n-- real: {a:?}\n-- other: {b:?}\n", q.sql);
                }
                if !known {
                    seen.lock().unwrap().found();
                    let again = !q.write && sides.other.ask(&q).await == b;
                    let plan = Query { sql: format!("EXPLAIN {}", q.sql), fold: false, ordered: true, write: false };
                    let plan = if !q.write && matches!((&a, &b), (_, Answer::Rows(_)) | (_, Answer::Error(1712, _))) { sides.other.ask(&plan).await } else { b.clone() };
                    let first = (a.clone(), b.clone(), q.sql.clone());
                    let (setup, q) = minimise(&mut sides, &done, q.clone(), itself).await;
                    let (a, b) = sides.ask(&q).await;
                    if !differ(&q, &a, &b) {
                        let (a, b, sql) = first;
                        println!("-- seed {seed}: ONLY ONCE, after {} statements: what is stored matters. Asked again at once the same: {again}\n{sql};\n-- real: {a:?}\n-- other: {b:?}\n-- its plan: {plan:?}\n", done.len());
                        sides.set_up(&done, false).await;
                        if q.write {
                            break;
                        }
                        continue;
                    }
                    println!("-- seed {seed}\n{};\n{};\n-- real: {a:?}\n-- other: {b:?}\n", setup.join(";\n"), q.sql);
                    sides.set_up(&done, false).await;
                }
            }
            if q.write {
                if !sure || differ(&q, &a, &b) || differ(&q, &c, &b) {
                    break; // Their data isn't the same any more.
                }
                // (Also one that was refused may have left something.)
                done.push(q.sql);
                let Some(what) = sides.apart(itself).await else {
                    if matches!(a, Answer::Error(..)) {
                        done.pop();
                    }
                    continue;
                };
                match what {
                    Apart::Unsure => seen.lock().unwrap().unsure += 1,
                    Apart::Bare(q) => own(&mut sides, &done, q, seed, &seen).await,
                    Apart::Table(q) => {
                        seen.lock().unwrap().found();
                        let (setup, q) = minimise(&mut sides, &done, q, itself).await;
                        let (a, b) = sides.ask(&q).await;
                        println!("-- seed {seed}: ANOTHER TABLE AFTER A WRITE\n{};\n{};\n-- real: {a:?}\n-- other: {b:?}\n", setup.join(";\n"), q.sql);
                    }
                    Apart::Index(index) => {
                        seen.lock().unwrap().damaged += 1;
                        let ours = &mut sides.other;
                        let before = damaged(ours, &index).await;
                        let set = shrink(done.clone(), Instant::now() + Duration::from_secs(12), async |s| {
                            ours.setup(s).await;
                            damaged(ours, &index).await.is_some()
                        });
                        let set = set.await;
                        ours.setup(&set).await;
                        let how = damaged(ours, &index).await.or(before).unwrap_or_default();
                        println!("-- seed {seed}: AN INDEX DISAGREES WITH ITS TABLE\n{};\n{how}", set.join(";\n"));
                    }
                }
                break;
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

/// What reviews found and random queries hadn't is among them.
#[test]
fn customers_queries_have_what_they_are_for() {
    let mut all = Vec::new();
    for seed in 0..60 {
        let mut r = Rng::new(seed);
        let world = usual::World::new(&mut r);
        all.extend(world.setup.iter().filter(|s| s.starts_with("CREATE")).cloned());
        all.extend((0..150).map(|_| world.query(&mut r).sql));
    }
    for what in ["REFERENCES cust (id) ON DELETE SET NULL", "CREATE TRIGGER", "'garbage'", "'2024-02-30'", "9.994", "23:59:59.6", " a JOIN ", "p.id = p.id + 1000", "REPLACE", "ON DUPLICATE", "SAVEPOINT", "SET @n = (SELECT", SECOND, "ALTER TABLE note", "SKIP LOCKED"] {
        let n = all.iter().filter(|s| s.contains(what)).count();
        println!("{n} of {} have {what}", all.len());
        assert!(n >= 5, "{what}: {n}");
    }
}

#[test]
fn every_language_has_letters() {
    let all = words::collations();
    // 22 by the old names in two character sets, 28 by the new ones in two strengths, two Japanese and a Chinese one.
    assert_eq!(all.len(), 103, "{all:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn random_queries_have_the_real_servers_answers() {
    let Ok(urls) = std::env::var("ROLL_RANDOM_URL") else { return };
    let number = |name: &str, or: u64| std::env::var(name).map_or(or, |v| v.parse().expect("a number"));
    let other = std::env::var("ROLL_RANDOM_OTHER").ok();
    let itself = other.is_none();
    let is = |name: &str| std::env::var(name).is_ok();
    let kind = if is("ROLL_RANDOM_WORDS") { Kind::Words } else if is("ROLL_RANDOM_USUAL") { Kind::Usual } else { Kind::Anything };
    // (Several seeds: one of the workers for each.)
    let seeds: Vec<u64> = std::env::var("ROLL_RANDOM_SEED").map_or(vec![1], |v| v.split(',').map(|s| s.parse().expect("a number")).collect());
    let workers = if seeds.len() > 1 { seeds.len() as u64 } else { number("ROLL_RANDOM_WORKERS", 4) };
    let until = Instant::now() + Duration::from_secs(number("ROLL_RANDOM_SECS", 30));
    let seen: Arc<Mutex<Seen>> = Arc::default();
    BEGAN.get_or_init(Instant::now);
    let mut all = Vec::new();
    for n in 0..workers {
        let url = urls.split(',').cycle().nth(n as usize).unwrap();
        let mut sides = Sides {
            real: Side::open(url, format!("roll_random_a{n}"), true).await,
            plain: Side::open(url, format!("roll_random_d{n}"), true).await,
            other: Side::open(other.as_deref().unwrap_or(url), format!("roll_random_b{n}"), false).await,
            bare: Side::open(other.as_deref().unwrap_or(url), format!("roll_random_c{n}"), false).await,
            own: false,
        };
        let same = if itself { &mut sides.other } else { &mut sides.plain };
        let said = same.session.quiet(PLAIN, true).await;
        assert!(said.starts_with("  ok"), "{said}");
        all.push(work(sides, seeds.get(n as usize).copied().unwrap_or(seeds[0] + n), workers, until, itself, kind, seen.clone()));
    }
    // (What they wait for are the servers.)
    futures::future::join_all(all).await;
    let seen = seen.lock().unwrap();
    println!("{} statements, {} differences, {} where MySQL differs with itself, {} where ours does without its indexes", seen.asked, seen.found, seen.unsure, seen.own);
    println!("{} of them writes, after which {} times an index disagreed with its table; {} times ours is like neither of MySQL's answers", seen.writes, seen.damaged, seen.neither);
    println!("the first difference after {:.1?}", seen.first.unwrap_or_default());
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
    assert!(itself || seen.found + seen.own + seen.damaged == 0, "{} differences", seen.found + seen.own + seen.damaged);
}
