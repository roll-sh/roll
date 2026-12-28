//! Everything that can hold itself, as deep as the parser goes and beyond, in every statement that computes, keeps
//! or explains it. What is too deep is an error of one statement: a stack that ends would end the whole process, and
//! with it every other database of the node.
//!
//! With `ROLL_STACK=tight` (`pnpm test:mysql` runs it so) every look at what is left of the stack fetches a new one
//! of half of what it asks for: who takes more than that until the next look ends, whatever the thread has.

mod support;

use support::Server;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

/// What people write at the most, and has to work.
const USUAL: usize = 30;

/// How deep: the usual, the most of these that the parser takes, some less for what is around it, and too many.
fn depths(sql: impl Fn(usize) -> String) -> [usize; 4] {
    let takes = |n: usize| mysql_parser::parse(sql(n).as_bytes(), &Default::default()).is_ok();
    let (mut most, mut too_many) = (USUAL, 1_100);
    assert!(takes(most) && !takes(too_many), "{}", sql(1));
    while most + 1 < too_many {
        let n = (most + too_many) / 2;
        if takes(n) { most = n } else { too_many = n }
    }
    [USUAL, most - 8, most, 1_100]
}

/// Around `1`: before it and after it.
const EXPRESSIONS: [(&str, &str); 24] = [
    ("-(", ")"), ("NOT (", ")"), ("1+(", ")"), ("(", ")+1"), ("1=(1 AND ", ")"), ("(0 OR 1=", ")"), ("CONCAT(", ",'')"), ("IF(1,", ",2)"), ("COALESCE(NULL,", ")"), ("CASE WHEN ", " THEN 1 END"),
    ("CASE 1 WHEN 1 THEN ", " END"), ("CAST(", " AS SIGNED)"), ("1 IN (2,", ")"), ("1 BETWEEN 0 AND (", ")"), ("(", ") IS NOT NULL"), ("GREATEST(1,", ")"), ("(", ") LIKE '1'"), ("(1,2)=(1,(", "))"),
    ("JSON_LENGTH(JSON_ARRAY(", "))"), ("DATE '2020-01-01' + INTERVAL (", ") DAY > 0"), ("(SELECT ", ")"), ("EXISTS (SELECT ", ")"), ("1 IN (SELECT ", ")"), ("(SELECT MAX(id) FROM t WHERE id=", ")"),
];

/// Around `SELECT id FROM t`.
const QUERIES: [(&str, &str); 10] = [
    ("SELECT id FROM (", ") x"), ("(", ")"), ("SELECT 1 AS id UNION (", ")"), ("SELECT x.id FROM t LEFT JOIN (", ") x ON x.id = t.id"), ("WITH a AS (", ") SELECT id FROM a"),
    // (The most steps of a plan for one level of text.)
    ("SELECT DISTINCT MAX(x.id) + 0 AS id FROM (", ") x JOIN t ON t.id = x.id WHERE t.n > 0 GROUP BY t.s HAVING MAX(x.id) > 0 ORDER BY 1 LIMIT 9"),
    ("SELECT id FROM t WHERE id IN (", ")"), ("SELECT MAX(id) AS id FROM (", ") x GROUP BY id"), ("SELECT id FROM t WHERE id = ANY (", ")"), ("SELECT y.id FROM t, LATERAL (", ") y WHERE t.id = 1"),
];

/// `{}` is the expression, `#` a number of its own.
const STATEMENTS: [&str; 25] = [
    "SELECT {}", "SELECT id FROM t WHERE {} ORDER BY {}", "SELECT {}, SUM(id) FROM t GROUP BY {} HAVING {} WITH ROLLUP", "SELECT SUM({}) OVER (PARTITION BY {}) FROM t", "EXPLAIN SELECT id FROM t WHERE {}",
    "EXPLAIN FORMAT=TREE SELECT id FROM t WHERE {}", "SET @a = {}", "PREPARE s FROM 'SELECT 1 FROM t WHERE 1={}'", "EXECUTE s", "INSERT INTO t VALUES (#, {}, '') ON DUPLICATE KEY UPDATE n = {}", "UPDATE t SET n = {} WHERE {}",
    "DELETE FROM t WHERE id > 9 AND {}", "CREATE VIEW v# AS SELECT id, {} AS e FROM t WHERE {}", "SELECT * FROM v#; SHOW CREATE VIEW v#", "SELECT x.e FROM v# x JOIN v# y ON x.id = y.id WHERE x.e = 1",
    "CREATE TABLE g# (id INT PRIMARY KEY, a INT AS ({}) STORED, b INT DEFAULT ({}), CHECK ({}))", "INSERT INTO g# (id) VALUES (1); SHOW CREATE TABLE g#; ALTER TABLE g# ADD c INT", "CREATE TABLE i# (id INT PRIMARY KEY, KEY ((id + {})))", "INSERT INTO i# VALUES (1); SELECT * FROM i# WHERE id = 1",
    "CREATE TABLE q# (id INT) PARTITION BY HASH (id + {}) PARTITIONS 2", "CREATE TRIGGER w# BEFORE UPDATE ON k FOR EACH ROW SET NEW.n = {}", "UPDATE k SET n = 5; DROP TRIGGER w#",
    "CREATE FUNCTION f#(a INT) RETURNS INT DETERMINISTIC RETURN {}", "SELECT f#(1) FROM t; SHOW CREATE FUNCTION f#", "CREATE PROCEDURE p#() BEGIN IF {} THEN SELECT {}; END IF; END; CALL p#()",
];

/// Around `SELECT 1;`, in a procedure.
const BLOCKS: [(&str, &str); 6] = [
    ("BEGIN ", "END; "), ("IF 1 THEN ", "END IF; "), ("REPEAT ", "UNTIL 1 END REPEAT; "), ("CASE 1 WHEN 1 THEN ", "END CASE; "), ("BEGIN DECLARE x INT DEFAULT 1; ", "END; "),
    ("BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN END; ", "END; "),
];

fn around(open: &str, middle: &str, close: &str, depth: usize) -> String {
    format!("{}{middle}{}", open.repeat(depth), close.repeat(depth))
}

/// Runs them on a worker, whose stack is what it is in rolld, and says what isn't as it should be.
async fn wrong(s: &Server, of: String, statements: Vec<(String, bool)>) -> Vec<String> {
    let mut c = s.connect(Some("test")).await;
    let mut out = Vec::new();
    // What could be made can be used, however high it is.
    let mut made = false;
    for (sql, works) in statements {
        if true {
            // What was running when the process ended is what one wants to know.
            eprintln!("{of}: {}", sql.chars().take(90).collect::<String>());
        }
        let began = std::time::Instant::now();
        let said = c.run(&sql).await;
        if began.elapsed().as_secs() > 1 {
            eprintln!("{:.1?}: {of}: {}", began.elapsed(), sql.chars().take(90).collect::<String>());
        }
        let broke = said.lines().any(|l| l.starts_with("1105 ") || made && sql.len() < 300 && !sql.starts_with("CREATE") && l.starts_with("1436 ") && l.contains("the statement nests"));
        if sql.starts_with("CREATE") {
            made = said.lines().all(|l| l.starts_with("ok"));
        }
        if broke || works && said.lines().any(|l| l.split(' ').next().is_some_and(|n| n.len() == 4 && n.parse::<u16>().is_ok())) {
            out.push(format!("{of}: {}: {said}", sql.chars().take(90).collect::<String>()));
        }
    }
    if c.run("SELECT 'here'").await != "here" {
        out.push(format!("{of}: the connection is gone"));
    }
    out
}

async fn all(cases: Vec<(String, Vec<(String, bool)>)>) {
    if std::env::var_os("LIST").is_some() { for c in &cases { println!("CASE {}", c.0); } return }
    let only = std::env::var("ONLY").ok();
    let cases: Vec<_> = cases.into_iter().filter(|c| only.as_ref().is_none_or(|o| *o == c.0)).collect();
    let s = std::sync::Arc::new(Server::start().await);
    s.connect(Some("test")).await.run("CREATE TABLE t (id INT PRIMARY KEY, n INT, s TEXT); INSERT INTO t VALUES (1, 1, 'a'), (2, 2, 'b'); CREATE TABLE k (id INT PRIMARY KEY, n INT); INSERT INTO k VALUES (1, 1)").await;
    let mut tasks = tokio::task::JoinSet::new();
    let next = std::sync::Arc::new(tokio::sync::Mutex::new(cases.into_iter()));
    for _ in 0..4 {
        let (s, next) = (s.clone(), next.clone());
        tasks.spawn(async move {
            let mut out = Vec::new();
            loop {
                let Some((of, statements)) = next.lock().await.next() else { return out };
                out.extend(wrong(&s, of, statements).await);
            }
        });
    }
    let wrong = tasks.join_all().await.concat();
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn expressions() {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().on_thread_start(say_where).build().unwrap().block_on(async { tokio::spawn(expressions_()).await.unwrap() })
}
async fn expressions_() {
    let mut cases = Vec::new();
    for (i, (open, close)) in EXPRESSIONS.iter().enumerate() {
        for (j, depth) in depths(|n| format!("SELECT {}", around(open, "1", close, n))).into_iter().enumerate() {
            let e = around(open, "1", close, depth);
            let number = (100 * (i + 1) + j).to_string();
            let list = STATEMENTS.iter().enumerate().map(|(n, s)| {
                let e = if s.starts_with("PREPARE") { e.replace('\'', "''") } else { e.clone() };
                (s.replace('#', &number).replace("{}", &e), n == 0 && depth == USUAL)
            });
            cases.push((format!("{open}…{close} {depth} deep"), list.collect()));
        }
    }
    all(cases).await;
}

#[test]
fn queries_and_programs() {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().on_thread_start(say_where).build().unwrap().block_on(async { tokio::spawn(queries_and_programs_()).await.unwrap() })
}
async fn queries_and_programs_() {
    let mut cases = Vec::new();
    for (i, (open, close)) in QUERIES.iter().enumerate() {
        // (More than 63 are too many for the binder, also where the parser takes them.)
        let deep = depths(|n| around(open, "SELECT id FROM t", close, n));
        for (j, depth) in [USUAL, 62.min(deep[2]), deep[2], deep[3]].into_iter().enumerate() {
            let q = around(open, "SELECT id FROM t", close, depth);
            let n = 100 * (i + 1) + j;
            let list = [
                q.clone(), format!("EXPLAIN {q}"), format!("EXPLAIN FORMAT=TREE {q}"), format!("CREATE VIEW q{n} AS {q}"), format!("SELECT a.id FROM q{n} a JOIN q{n} b ON a.id = b.id; SHOW CREATE VIEW q{n}"),
                format!("INSERT INTO k (id) SELECT id + {n} FROM ({q}) z"), format!("DELETE FROM k WHERE id > 1 AND id IN ({q})"), format!("CREATE TABLE c{n} AS {q}"), format!("PREPARE s FROM '{q}'"), "EXECUTE s".into(),
                format!("CREATE FUNCTION h{n}() RETURNS INT READS SQL DATA RETURN (SELECT MAX(id) FROM ({q}) z)"), format!("SELECT h{n}()"),
            ];
            cases.push((format!("{open}…{close} {depth} deep"), list.into_iter().map(|q| (q, false)).collect()));
        }
    }
    for (i, (open, close)) in BLOCKS.iter().enumerate() {
        for (j, depth) in depths(|n| format!("CREATE PROCEDURE p() BEGIN {} END", around(open, "SELECT 1; ", close, n))).into_iter().enumerate() {
            let n = 100 * (i + 1) + j;
            let body = around(open, "SELECT 1; ", close, depth);
            let list = vec![(format!("CREATE PROCEDURE b{n}() BEGIN {body} END"), depth == USUAL), (format!("CALL b{n}(); SHOW CREATE PROCEDURE b{n}"), depth == USUAL)];
            cases.push((format!("{open}…{close} {depth} deep"), list));
        }
    }
    // Joins that hold each other, and in a row.
    for n in [2, 30, 60, 61, 62, 250, 2_000] {
        let right = (0..n).rev().fold("t z".to_string(), |q, i| format!("t a{i} LEFT JOIN ({q}) ON a{i}.id = 1"));
        let left = (0..n).fold("t z".to_string(), |q, i| format!("{q} LEFT JOIN t a{i} ON a{i}.id = z.id"));
        for (way, from) in [("right", right), ("left", left)] {
            let list = ["SELECT z.id FROM", "EXPLAIN FORMAT=TREE SELECT z.id FROM", &format!("CREATE VIEW j{way}{n} AS SELECT z.id FROM"), "UPDATE k, t SET k.n = 2 WHERE k.id IN (SELECT z.id FROM"];
            let list = list.iter().map(|s| (format!("{s} {from}{}", if s.starts_with("UPDATE") { ")" } else { "" }), n == 30)).collect();
            cases.push((format!("{n} joins to the {way}"), list));
        }
        let nested = around("COLUMNS (NESTED PATH '$' ", "COLUMNS (a FOR ORDINALITY)", ")", n);
        cases.push((format!("JSON_TABLE {n} deep"), vec![(format!("SELECT * FROM JSON_TABLE('1', '$' {nested}) x"), false)]));
        let doc = around("[", "1", "]", n);
        let list = ["SELECT JSON_DEPTH('@')", "SELECT JSON_PRETTY('@'), CAST('@' AS JSON) = CAST('@' AS JSON), JSON_SEARCH('@', 'all', '1'), JSON_EXTRACT('@', '$**[0]'), JSON_CONTAINS('@', '1'), JSON_MERGE_PRESERVE('@', '@'), JSON_MERGE_PATCH('@', '@')",
            "SELECT DISTINCT CAST('@' AS JSON) FROM t ORDER BY 1", "SELECT JSON_SCHEMA_VALID(CONCAT('{\"items\":', '@', '}'), '@')"];
        cases.push((format!("a document {n} deep"), list.iter().map(|s| (s.replace('@', &doc), n == 30)).collect()));
        let group = around("(", "a", ")", n);
        cases.push((format!("a pattern {n} deep"), vec![(format!("SELECT 'a' REGEXP '{group}', REGEXP_REPLACE('a', '{}', 'b')", around("(?:", "a", "|b)*", n)), n == 30)]));
    }
    all(cases).await;
}

/// Definitions that name each other: the text of each is short.
#[test]
fn definitions_of_definitions() {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().on_thread_start(say_where).build().unwrap().block_on(async { tokio::spawn(definitions_of_definitions_()).await.unwrap() })
}
async fn definitions_of_definitions_() {
    let mut views = vec![("CREATE VIEW x0 AS SELECT id, n FROM t".to_string(), true)];
    let mut merged = vec![("CREATE VIEW u0 AS SELECT id, n FROM t; CREATE VIEW o0 AS SELECT id FROM t".to_string(), true)];
    // Each names the one before three times: as one expression the last would have 3^26 parts.
    let mut doubled = vec![("CREATE VIEW d0 AS SELECT id, n FROM t".to_string(), true)];
    let mut functions = vec![("CREATE FUNCTION y0() RETURNS INT DETERMINISTIC RETURN 1".to_string(), true)];
    let mut triggers = vec![("CREATE TABLE z0 (id INT)".to_string(), true)];
    let mut generated = vec!["c0 INT".to_string()];
    for i in 1..320 {
        let of = i - 1;
        // (Every other one can't be merged into its reader.)
        views.push((format!("CREATE VIEW x{i} AS SELECT {}id, n + 1 AS n FROM x{of}", if i % 2 == 0 { "DISTINCT " } else { "" }), i <= 62));
        merged.push((format!("CREATE VIEW u{i} AS SELECT id, n + 1 AS n FROM u{of}; CREATE VIEW o{i} AS SELECT x.id FROM t LEFT JOIN o{of} x ON x.id = t.id"), i <= 62));
        if i <= 26 {
            doubled.push((format!("CREATE VIEW d{i} AS SELECT id, IF(n > 0, n, n) AS n FROM d{of}"), true));
        }
        functions.push((format!("CREATE FUNCTION y{i}() RETURNS INT DETERMINISTIC RETURN y{of}() + 1"), true));
        triggers.push((format!("CREATE TABLE z{i} (id INT); CREATE TRIGGER zz{i} AFTER INSERT ON z{i} FOR EACH ROW INSERT INTO z{of} VALUES (NEW.id)"), true));
        generated.push(format!("c{i} INT AS (c{of} + 1)"));
    }
    for i in [30, 60, 100, 200, 299, 319] {
        merged.push((format!("SELECT * FROM u{i}; SELECT * FROM u{i} a JOIN u{i} b ON a.n = b.n; SELECT COUNT(*) FROM o{i}; EXPLAIN SELECT * FROM o{i}"), i <= 60));
        views.push((format!("SELECT * FROM x{i}; EXPLAIN FORMAT=TREE SELECT * FROM x{i} a JOIN x{i} b ON a.id = b.id"), i == 30));
        functions.push((format!("SELECT y{i}()"), i == 30));
        triggers.push((format!("INSERT INTO z{i} VALUES (1)"), i == 30));
    }
    views.push(("SELECT COUNT(*) FROM information_schema.views".into(), false));
    doubled.extend(["SELECT * FROM d26 WHERE id = 1", "SELECT a.n FROM d26 a JOIN d26 b ON a.id = b.id WHERE a.n > 0 ORDER BY a.n", "EXPLAIN SELECT * FROM d26", "CREATE TABLE dd AS SELECT * FROM d26", "UPDATE d7 SET id = 3 WHERE n = 2; UPDATE t SET id = 2 WHERE id = 3"].map(|q| (q.to_string(), true)));
    doubled.push((format!("SELECT * FROM {}", around("(SELECT id, IF(n > 0, n, n) AS n FROM ", "t", ") x", 60)), true));
    // Usual sizes of what is kept, as dumps have them.
    let n = 200;
    let (sum, ors) = (vec!["n"; n].join(" + "), format!("{}n = 0{}", "(".repeat(n), (1..=n).map(|i| format!(" OR n = {i})")).collect::<String>()));
    let (ifs, case) = (around("IF(n = 9, 1, ", "0", ")", n), format!("CASE {} END", (0..2_500).map(|i| format!("WHEN n = {} THEN {i}", i + 5)).collect::<Vec<_>>().join(" ")));
    let usual = [
        format!("CREATE VIEW e1 AS SELECT id, {sum} AS a, {ifs} AS b, {case} AS c FROM t WHERE {ors}"), "SELECT a, b, c FROM e1 WHERE id = 1; SHOW CREATE VIEW e1".into(), "CREATE VIEW e2 AS SELECT id, a + a AS a FROM e1".into(), "SELECT a FROM e2".into(),
        format!("CREATE PROCEDURE e3(n INT) BEGIN IF {ors} THEN SELECT {sum}, {ifs}; END IF; END"), "CALL e3(1)".into(), format!("CREATE FUNCTION e4(n INT) RETURNS INT DETERMINISTIC RETURN {sum} + {ifs}"), "SELECT e4(1)".into(),
        format!("CREATE TABLE e5 (id INT PRIMARY KEY, n INT, a INT AS ({sum}) STORED, b INT AS ({ifs}), CHECK ({ors} OR n > 0))"), "INSERT INTO e5 (id, n) VALUES (1, 1); SELECT a, b FROM e5; SHOW CREATE TABLE e5".into(),
        format!("CREATE TRIGGER e6 BEFORE INSERT ON e5 FOR EACH ROW SET NEW.n = (SELECT {} FROM t WHERE id = 1)", sum.replace('n', "t.n")), "INSERT INTO e5 (id, n) VALUES (2, 1); SELECT n FROM e5 WHERE id = 2".into(),
    ].map(|q| (q, true)).to_vec();
    // As many as in MySQL, and what it says of more.
    views.push(("SELECT SUM(n) FROM x62".into(), true));
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 1), (2, 2)").await;
    for (sql, _) in views.iter().take(64) {
        assert_eq!(c.run(sql).await, "ok 0", "{sql}");
    }
    let too_many = "1473 Too high level of nesting for select";
    assert_eq!([c.run("SELECT SUM(n) FROM x62").await, c.run("SELECT SUM(n) FROM x63").await], ["127", too_many]);
    for (open, close) in [("(SELECT * FROM (SELECT ", " AS a) x)"), ("EXISTS (SELECT id FROM t WHERE ", ")")] {
        let each = if open.contains("AS") || open.contains("FROM (") { 2 } else { 1 };
        let said = [62 / each, 64 / each + 1].map(|n| format!("SELECT {}", around(open, "1", close, n)));
        assert_eq!([c.run(&said[0]).await, c.run(&said[1]).await], ["1", too_many], "{open}");
    }
    // One that would name itself can't be made: what it names is gone while it is.
    assert_eq!(c.run("CREATE VIEW c1 AS SELECT 1 AS a; CREATE VIEW c2 AS SELECT a FROM c1; ALTER VIEW c1 AS SELECT a FROM c2").await.lines().last().unwrap(), "1146 Table 'test.c1' doesn't exist");
    let generated = vec![(format!("CREATE TABLE gg ({}); INSERT INTO gg (c0) VALUES (1); SELECT c319 FROM gg; UPDATE gg SET c0 = 2", generated.join(", ")), false)];
    all(vec![("views of views".into(), views), ("views that are taken into their readers".into(), merged), ("views that name the one before twice".into(), doubled), ("usual lengths in what is kept".into(), usual), ("functions that call functions".into(), functions), ("triggers that fire triggers".into(), triggers), ("columns of columns".into(), generated)]).await;
}

/// A line of text whose work doubled with each level would keep a worker busy for ever. (`doubling.rs` goes through
/// every way to nest, and says which grow.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_doubles_with_each_level() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 1), (2, 2)").await;
    let mut texts: Vec<String> = [
        ("(", " BETWEEN 0 AND 1)"), ("((1, ", ") IN ((1, 1), (id, 2)))"), ("((1, 2) IN ((", ", 2), (3, 4)))"), ("(SELECT (1, 2) IN ((3, 4), (", ", 2)))"), ("(SELECT ", " GROUP BY 1)"), ("(SELECT ", " AS a ORDER BY a)"), ("(SELECT ", " AS a FROM t GROUP BY a HAVING a + 1 > 0 LIMIT 1)"),
        ("(SELECT ", " AS a HAVING a > 0 ORDER BY a)"),
    ].iter().map(|(open, close)| format!("SELECT LENGTH({}) FROM t", around(open, "1", close, 60))).collect();
    // (A condition on `z` would make inner joins of them.)
    texts.push(format!("SELECT 1 FROM t z {} LIMIT 1", (0..60).map(|i| format!("NATURAL RIGHT JOIN t b{i}")).collect::<Vec<_>>().join(" ")));
    let ctes: Vec<String> = (0..60).map(|i| format!("c{} AS (SELECT x.a FROM c{i} x JOIN c{i} y ON x.a = y.a)", i + 1)).collect();
    for explain in ["", "EXPLAIN ", "EXPLAIN FORMAT=TREE "] {
        texts.push(format!("{explain}WITH c0 AS (SELECT 1 AS a), {} SELECT * FROM c60", ctes.join(", ")));
    }
    // (With `ROLL_STACK` each step is on a stack of its own, and takes fifty times as long.)
    let most = std::time::Duration::from_secs(if std::env::var_os("ROLL_STACK").is_some() { 300 } else { 20 });
    for sql in texts {
        let began = std::time::Instant::now();
        let killer = c.0.killer();
        let (over, hears) = std::sync::mpsc::channel::<()>();
        // From a thread of its own: the workers may be at work.
        let late = std::thread::spawn(move || if hears.recv_timeout(most).is_err() {
            killer.kill_query();
            if hears.recv_timeout(most).is_err() {
                eprintln!("a statement goes on for ever, though it was killed");
                std::process::exit(101);
            }
        });
        let said = c.run(&sql).await;
        over.send(()).ok();
        late.join().unwrap();
        println!("{:.1?} {}", began.elapsed(), sql.chars().take(60).collect::<String>());
        assert!(!said.starts_with("1317"), "{sql}");
    }
}

#[unsafe(no_mangle)]
extern "C" fn on_overflow(_: libc::c_int, _: *mut libc::siginfo_t, _: *mut libc::c_void) {
    unsafe extern "C" {
        fn _Unwind_Backtrace(f: extern "C" fn(*mut libc::c_void, *mut libc::c_void) -> i32, arg: *mut libc::c_void) -> i32;
        fn _Unwind_GetIP(c: *mut libc::c_void) -> usize;
        fn _Unwind_GetCFA(c: *mut libc::c_void) -> usize;
    }
    extern "C" fn one(c: *mut libc::c_void, _: *mut libc::c_void) -> i32 {
        unsafe { eprintln!("F {:x} {:x}", _Unwind_GetIP(c), _Unwind_GetCFA(c)) };
        0
    }
    eprintln!("AT {:x}", on_overflow as *const () as usize);
    unsafe { _Unwind_Backtrace(one, std::ptr::null_mut()); libc::_exit(3) }
}

fn say_where() {
    unsafe {
        let size = 64 << 20;
        let at = libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0);
        let alt = libc::stack_t { ss_sp: at, ss_flags: 0, ss_size: size };
        assert_eq!(libc::sigaltstack(&alt, std::ptr::null_mut()), 0);
        let mut a: libc::sigaction = std::mem::zeroed();
        a.sa_sigaction = on_overflow as *const () as usize;
        a.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        for s in [libc::SIGSEGV, libc::SIGBUS] { libc::sigaction(s, &a, std::ptr::null_mut()); }
    }
}
