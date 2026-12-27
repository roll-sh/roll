//! Texts nobody wrote in good faith: noise, depth and length.

use std::time::{Duration, Instant};

use mysql_parser::ast::StatementKind;
use mysql_parser::{Mode, parse, print, view};

/// A repeatable source of numbers (xorshift).
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

const PIECES: &[&str] = &[
    "SELECT", "FROM", "WHERE", "(", ")", "(", ")", ",", ",", ".", ";", "*", "a", "b", "t", "1", "'x'", "\"y\"", "`z`", "@v", "@@g",
    "?", "=", "<", "AND", "OR", "NOT", "IN", "LIKE", "BETWEEN", "IS", "NULL", "INTERVAL", "DAY", "+", "-", "||", "->", "UNION",
    "ALL", "ORDER", "BY", "GROUP", "LIMIT", "JOIN", "LEFT", "ON", "USING", "AS", "CASE", "WHEN", "THEN", "END", "VALUES", "ROW",
    "WITH", "RECURSIVE", "INSERT", "INTO", "UPDATE", "SET", "DELETE", "CREATE", "TABLE", "INT", "PRIMARY", "KEY", "ALTER", "ADD",
    "DROP", "PARTITION", "BEGIN", "IF", "LOOP", "DECLARE", "PROCEDURE", "FUNCTION", "RETURNS", "RETURN", "count(", "cast(", "CHAR",
    "OVER", "WINDOW", "JSON_TABLE", "COLUMNS", "PATH", "GRANT", "TO", "SHOW", "EXPLAIN", "/*!80000", "*/", "/*", "/*!99999", "--",
    "\n", "0x4", "x'41'", "b'1'", "_utf8mb4", "N'a'", "1e5", ".5", "{", "}", "d", ":=", ":", "é", "\\", "'", "\"", "`", "\0", "DATE",
];

#[test]
fn noise_never_panics() {
    let mut numbers = Numbers(0x5eed_1234_9abc_def1);
    let mut parsed = 0;
    for round in 0..60_000 {
        let mut sql = String::from(["SELECT ", "", "CREATE PROCEDURE p() BEGIN ", "SELECT * FROM "][round % 4]);
        for _ in 0..1 + numbers.below(14) {
            sql.push_str(PIECES[numbers.below(PIECES.len())]);
            if numbers.below(5) > 0 {
                sql.push(' ');
            }
        }
        let mode = Mode {
            ansi_quotes: numbers.below(4) == 0,
            pipes_as_concat: numbers.below(4) == 0,
            no_backslash_escapes: numbers.below(4) == 0,
            ignore_space: numbers.below(4) == 0,
            high_not_precedence: numbers.below(4) == 0,
            ..Mode::default()
        };
        if let Ok(p) = parse(sql.as_bytes(), &mode) {
            parsed += 1;
            if let StatementKind::Query(query) = p.statement.kind {
                let _ = print::query(&query, print::Style::default());
            }
        }
    }
    assert!(parsed > 1000, "only {parsed} of them parse: the noise finds nothing");
}

/// Real statements with bytes changed, cut and doubled.
#[test]
fn damaged_statements_never_panic() {
    let mut numbers = Numbers(0xfeed_4321_1234_5678);
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/corpus");
    let mut statements = Vec::new();
    for entry in std::fs::read_dir(dir).expect("the corpus") {
        let path = entry.expect("a file").path();
        if path.extension().is_some_and(|e| e == "sql") {
            let text = std::fs::read(&path).expect("a file");
            statements.extend(String::from_utf8(text).expect("UTF-8").split("\n--;\n").map(|s| s.as_bytes().to_vec()));
        }
    }
    for statement in &statements {
        for _ in 0..40 {
            let mut sql = statement.clone();
            for _ in 0..1 + numbers.below(3) {
                if sql.is_empty() {
                    break;
                }
                let at = numbers.below(sql.len());
                match numbers.below(4) {
                    0 => sql[at] = numbers.below(256) as u8,
                    1 => sql.truncate(at),
                    2 => drop(sql.remove(at)),
                    _ => {
                        let end = (at + numbers.below(20)).min(sql.len());
                        let part = sql[at..end].to_vec();
                        sql.splice(at..at, part);
                    }
                }
            }
            let _ = parse(&sql, &Mode::default());
        }
    }
}

/// Runs `f` with the stack a tokio worker has.
fn on_a_small_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().stack_size(2 << 20).spawn(f).expect("a thread").join().expect("no overflow");
}

/// Everything that can hold itself, nested as deep as the parser goes and far beyond.
#[test]
fn depth_is_an_error_not_an_overflow() {
    // The most of what takes three, two and one levels each, one more, and parentheses alone. (Where each level gets a
    // stack of its own they are slow, and those between say nothing more.)
    const MOST: &[usize] = &[84, 126, 254, 256, 1_000];
    const ALL: &[usize] = &[1, 20, 40, 60, 84, 85, 100, 126, 127, 128, 200, 253, 254, 255, 256, 257, 300, 1_000, 1_030, 20_000];
    let depths = if std::env::var_os("ROLL_STACK").is_some() { MOST } else { ALL };
    on_a_small_stack(move || {
        let nested: &[(&str, &str, &str, &str)] = &[
            ("SELECT ", "(", "1", ")"),
            ("SELECT ", "-", "1", ""),
            ("SELECT ", "NOT ", "1", ""),
            ("SELECT ", "1+", "1", ""),
            ("SELECT ", "1 + (", "1", ")"),
            ("SELECT ", "1 = (1 AND ", "1", ")"),
            ("SELECT ", "(", "1", ")+1"),
            ("SELECT ", "(", "1", ") IS NULL"),
            ("SELECT ", "(", "1", ") LIKE '1'"),
            ("SELECT ", "(", "1", ") IN (1, 2)"),
            ("SELECT ", "a IN (1, (", "1", ")+1)"),
            ("SELECT * FROM t WHERE ", "((", "1", ") = 1 AND b) OR c"),
            ("SELECT ", "(1, ", "1", ") = (1, 1)"),
            ("SELECT ", "concat(", "1", ")"),
            ("SELECT ", "interval(1, ", "1", ")"),
            ("SELECT ", "interval (", "1", ") day + a"),
            ("SELECT ", "CASE WHEN ", "1", " THEN 1 END"),
            ("SELECT ", "CASE 1 WHEN 1 THEN ", "1", " END"),
            ("SELECT ", "(SELECT ", "1", ")"),
            ("SELECT ", "a IN (SELECT ", "1", ")"),
            ("SELECT ", "@a := ", "1", ""),
            ("SELECT ", "a BETWEEN 1 AND ", "1", ""),
            ("SELECT ", "{x ", "1", "}"),
            ("SELECT ", "sum(1) OVER (ORDER BY ", "1", ")"),
            ("SELECT * FROM ", "(", "t", ")"),
            ("SELECT * FROM ", "(", "t", " JOIN t)"),
            ("SELECT * FROM ", "(SELECT * FROM ", "t", ") x"),
            ("SELECT * FROM ", "t JOIN ", "t", " ON 1"),
            ("SELECT * FROM ", "{oj ", "t", "}"),
            ("", "(", "SELECT 1", ")"),
            ("", "(SELECT 1) UNION (", "SELECT 1", ")"),
            ("", "SELECT 1 INTERSECT (SELECT 2 UNION ", "SELECT 1", ")"),
            ("", "WITH a AS (", "SELECT 1", ") SELECT 1"),
            ("SELECT * FROM JSON_TABLE('1', '$' ", "COLUMNS (NESTED PATH '$' ", "COLUMNS (a FOR ORDINALITY)", ")"),
            ("CREATE PROCEDURE p() ", "BEGIN ", "SELECT 1", "; END"),
            ("CREATE PROCEDURE p() ", "IF 1 THEN ", "SELECT 1", "; END IF"),
            ("CREATE PROCEDURE p() ", "BEGIN DECLARE EXIT HANDLER FOR 1 ", "SELECT 1", "; END"),
            ("CREATE PROCEDURE p() ", "LOOP ", "SELECT 1", "; END LOOP"),
            ("", "EXPLAIN ", "SELECT 1", ""),
        ];
        for (start, open, middle, close) in nested {
            for &depth in depths {
                let end = if start.contains("JSON_TABLE") { ") x" } else { "" };
                let sql = format!("{start}{}{middle}{}{end}", open.repeat(depth), close.repeat(depth));
                match parse(sql.as_bytes(), &Mode::default()) {
                    Ok(parsed) => {
                        assert!(depth <= 1024, "{open} {depth} deep");
                        if let StatementKind::Query(query) = &parsed.statement.kind {
                            let _ = print::query(query, print::Style::default());
                        }
                        assert_eq!(parsed.clone(), parsed);
                    }
                    Err(e) if e.code == 1436 => assert!(depth > 40, "{open}: {depth} is too deep already"),
                    Err(e) => assert!(depth > 1, "{sql}: {e}"),
                }
            }
        }
    });
}

/// What stands before an operator in parentheses is under it like what comes after: [`Mode::max_depth`] holds for both, and
/// everything that goes through a tree trusts it.
#[test]
fn height_counts_on_both_sides() {
    on_a_small_stack(|| {
        for (open, close) in [("(", ")+1"), ("1+(", ")"), ("(", ") IS NULL"), ("(", ") BETWEEN 1 AND 2"), ("((", ")*2)"), ("(", ") = 1"), ("(", " AND a) = 1"), ("@a IN (3, (", ")+1)")] {
            let deep = |n: usize| parse(format!("SELECT {}1{}", open.repeat(n), close.repeat(n)).as_bytes(), &Mode::default()).map(|p| p.height).map_err(|e| e.code);
            assert_eq!(deep(300), Err(1436), "{open}…{close}");
            let (low, high) = (deep(50).unwrap(), deep(100).unwrap());
            assert!(low >= 50 && high >= low + 50, "{open}…{close}: {low}, {high}");
        }
        for (open, close) in [("(", " JOIN t)"), ("(t JOIN ", ")"), ("(", " LEFT JOIN t ON 1)"), ("(SELECT * FROM ", ") x")] {
            let deep = |n: usize| parse(format!("SELECT * FROM {}t{}", open.repeat(n), close.repeat(n)).as_bytes(), &Mode::default()).map(|p| p.height).map_err(|e| e.code);
            assert_eq!(deep(300), Err(1436), "{open}…{close}");
            assert!(deep(60).unwrap() >= deep(30).unwrap() + 30, "{open}…{close}");
        }
    });
}

/// What people do write long isn't deep: conditions, unions, lists.
#[test]
fn long_is_not_deep() {
    on_a_small_stack(|| {
        // Arel's way with many ORs.
        let sql = format!("SELECT 1 FROM t WHERE {}a = 0{}", "(".repeat(900), " OR a = 1)".repeat(900));
        assert!(parse(sql.as_bytes(), &Mode::default()).is_ok());
        let sql = format!("SELECT 1 FROM t WHERE {}a = 0{}", "(a = 1 AND ".repeat(300), ")".repeat(300));
        assert!(parse(sql.as_bytes(), &Mode::default()).is_ok());
        for (start, part, end) in [
            ("SELECT 1 FROM t WHERE a = 0", " OR a = 1", ""),
            ("SELECT 1 FROM t WHERE a = 0", " AND a = 1", ""),
            ("SELECT 1", " UNION ALL SELECT 1", ""),
            ("SELECT a IN (0", ", 1", ")"),
            ("INSERT INTO t VALUES (0, 'a')", ", (1, 'b')", ""),
            ("SELECT concat('a'", ", 'b'", ")"),
            ("SELECT CASE a", " WHEN 1 THEN 2", " END"),
        ] {
            let sql = format!("{start}{}{end}", part.repeat(20_000));
            let parsed = parse(sql.as_bytes(), &Mode::default()).unwrap_or_else(|e| panic!("{start}…: {e}"));
            assert_eq!(parsed.clone(), parsed);
        }
    });
}

/// Twice the text takes about twice the time, for texts made to take more. For 32 times the text a
/// quadratic parser takes 1,024 times as long; a busy machine makes a linear one look like 100.
#[test]
fn time_is_linear() {
    // Names that must differ from each other.
    let names = |n: usize| (0..n).map(|i| format!(", v{i}")).collect::<String>();
    let took = |n: usize| {
        let sql = format!("CREATE PROCEDURE p() BEGIN DECLARE v{} INT; END", names(n));
        let begun = Instant::now();
        parse(sql.as_bytes(), &Mode::default()).expect("a procedure");
        let sql = format!("SELECT 1{}", ", 1".repeat(n));
        let StatementKind::Query(mut query) = parse(sql.as_bytes(), &Mode::default()).expect("a query").statement.kind else {
            panic!()
        };
        view::canonical(&mut query);
        begun.elapsed()
    };
    let (small, large) = (took(2_000), took(64_000));
    assert!(large < small * 256 + Duration::from_millis(20), "names: {small:?}, then {large:?}");

    let texts: &[(&str, &str, &str)] = &[
        ("INSERT INTO t VALUES (0)", ", (1, 'it''s', 2.5, NULL)", ""),
        ("SELECT 1", " /*!80000 + 1 */ /*!99999 x */, 1", ""),
        ("SELECT 1 ", "/*", ""),
        ("SELECT 1 ", "/*!99999 /*", ""),
        ("SELECT 1 FROM t WHERE a", " OR (a AND b)", ""),
        ("SELECT 1 ", "'a", ""),
        ("SELECT 'a'", " 'b'", ""),
        ("SELECT 1 FROM t", " JOIN t", ""),
        ("SELECT ", "((((", ""),
        ("SELECT /*+ ", "BKA(t) ", "*/ 1"),
        ("SELECT /*+ ", "BKA(", "*/ 1"),
        ("CREATE TABLE t (a INT", ", b INT NOT NULL DEFAULT 1", ")"),
    ];
    for (start, part, end) in texts {
        let took = |times: usize| {
            let sql = format!("{start}{}{end}", part.repeat(times));
            (0..3)
                .map(|_| {
                    let begun = Instant::now();
                    let _ = parse(sql.as_bytes(), &Mode::default());
                    begun.elapsed()
                })
                .min()
                .unwrap_or_default()
        };
        let (small, large) = (took(2_000), took(64_000));
        assert!(large < small * 256 + Duration::from_millis(20), "{part:?}: {small:?}, then {large:?}");
    }
}
