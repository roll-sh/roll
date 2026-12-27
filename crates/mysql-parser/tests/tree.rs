//! What the tree promises those who read it.

use mysql_parser::ast::*;
use mysql_parser::{Mode, ParseError, parse, print};

fn statement(sql: &str) -> Statement {
    parse(sql.as_bytes(), &Mode::default()).unwrap_or_else(|e| panic!("{sql}: {e}")).statement
}

fn expr(sql: &str) -> Expr {
    let StatementKind::Do(mut exprs) = statement(&format!("DO {sql}")).kind else { panic!("{sql}") };
    exprs.remove(0)
}

#[test]
fn ways_to_say_the_same_are_one_tree() {
    for same in [
        &["a <> 1", "a != 1", "(a) <> (1)", "a /* x */ <> 1"][..],
        &["ceil(a)", "CEILING(a)"],
        &["a->'$.b'", "json_extract(a, '$.b')"],
        &["now()", "CURRENT_TIMESTAMP", "localtime()", "NOW()"],
        &["substring(a, 2, 3)", "SUBSTR(a FROM 2 FOR 3)", "mid(a, 2, 3)"],
        &["date_add(a, INTERVAL 1 DAY)", "a + INTERVAL 1 DAY", "INTERVAL 1 DAY + a", "adddate(a, 1)", "timestampadd(DAY, 1, a)"],
        &["a AND b AND c", "a && (b AND c)", "(a AND b) AND c"],
        &["cast(a AS SIGNED)", "CONVERT(a, SIGNED INTEGER)"],
        &["'ab'", "'a' 'b'", "\"ab\""],
        &["a RLIKE 'x'", "a REGEXP 'x'", "regexp_like(a, 'x')"],
        &["position('a' IN b)", "locate('a', b)", "instr(b, 'a')"],
        &["stddev(a)", "std(a)", "stddev_pop(a)"],
        &["{fn now()}", "now()"],
        &["x'41'", "0x41"],
    ] {
        for other in same {
            assert_eq!(expr(same[0]), expr(other), "{} and {other}", same[0]);
        }
    }
    assert_eq!(statement("INSERT t SET a = 1, b = 2"), statement("INSERT INTO t (a, b) VALUES (1, 2)"));
    assert_eq!(statement("INSERT INTO t VALUES ROW(1), ROW(2)"), statement("INSERT INTO t VALUES (1), (2)"));
    assert_eq!(statement("SELECT 1 FROM a JOIN b"), statement("SELECT 1 FROM a CROSS JOIN b"));
}

/// Joins without an ON go from left to right; an ON belongs to the last join that waits for one.
#[test]
fn an_on_finds_its_join() {
    for (sql, printed) in [
        ("a JOIN b JOIN c ON 1", "((`a` join `b`) join `c` on(1))"),
        ("a JOIN b JOIN c ON 1 ON 2", "(`a` join (`b` join `c` on(1)) on(2))"),
        ("a LEFT JOIN b LEFT JOIN c ON 1 ON 2", "(`a` left join (`b` left join `c` on(1)) on(2))"),
        ("a JOIN b JOIN c JOIN d ON 1 ON 2", "((`a` join `b`) join (`c` join `d` on(1)) on(2))"),
        ("a JOIN b ON 1 JOIN c ON 2, d", "(((`a` join `b` on(1)) join `c` on(2)) join `d`)"),
        ("a JOIN (b, c) ON 1", "(`a` join (`b` join `c`) on(1))"),
        ("a NATURAL JOIN b JOIN c USING (x)", "((`a` natural join `b`) join `c` using(`x`))"),
    ] {
        let StatementKind::Query(query) = statement(&format!("SELECT 1 FROM {sql}")).kind else { panic!("{sql}") };
        assert_eq!(print::query(&query, print::Style::default()), format!("select 1 AS `1` from {printed}"));
    }
}

#[test]
fn several_statements_in_one_text() {
    let sql = b"SELECT 1; /* two */ SELECT ?, ?;\nSELEC 3;  ";
    let first = parse(sql, &Mode::default()).expect("the first");
    assert_eq!(first.params, 0);
    let rest = &sql[first.next.expect("more")..];
    let second = parse(rest, &Mode::default()).expect("the second");
    assert_eq!(second.params, 2);
    let rest = &rest[second.next.expect("more")..];
    let error = parse(rest, &Mode::default()).expect_err("a syntax error");
    assert!(error.message.ends_with("near 'SELEC 3' at line 2"), "{error}");
    // Blanks and comments after the last are no statement.
    assert_eq!(parse(b"SELECT 1; -- done", &Mode::default()).expect("one").next, None);
    // PREPARE, which takes one, words its error with this.
    assert!(ParseError::syntax(b"SELECT 1; SELECT 2", 10).message.contains("near 'SELECT 2' at line 1"));
}

#[test]
fn spans_are_of_the_text() {
    let sql = "CREATE TRIGGER x BEFORE INSERT ON t FOR EACH ROW\n  SET NEW.a = nosuch.b + 'é' ;";
    let StatementKind::CreateTrigger(trigger) = statement(sql).kind else { panic!() };
    let text = |span: Span| std::str::from_utf8(span.of(sql.as_bytes())).expect("UTF-8");
    assert_eq!(text(trigger.body.span), "SET NEW.a = nosuch.b + 'é'");
    assert_eq!(text(trigger.table.name.span), "t");
    let StatementKind::Set(items) = &trigger.body.kind else { panic!() };
    let SetItem::Variable { value: Some(value), .. } = &items[0] else { panic!() };
    assert_eq!(text(value.span), "nosuch.b + 'é'");
    let ExprKind::Binary { left, right, .. } = &value.kind else { panic!() };
    assert_eq!((text(left.span), text(right.span)), ("nosuch.b", "'é'"));
}

/// A table's own expressions, as SHOW CREATE TABLE and information_schema have them (8.4.13's text).
#[test]
fn expressions_of_a_table() {
    for (sql, printed) in [
        ("a+1", "(`a` + 1)"),
        ("concat('x', a)", "concat(_utf8mb4'x',`a`)"),
        ("a > 1 AND a < 10", "((`a` > 1) and (`a` < 10))"),
        ("b LIKE 'x%' OR b REGEXP 'y'", "((`b` like _utf8mb4'x%') or regexp_like(`b`,_utf8mb4'y'))"),
        ("cast(j->'$.a' AS UNSIGNED ARRAY)", "cast(json_extract(`j`,_utf8mb4'$.a') as unsigned array)"),
        ("now() + INTERVAL 1 DAY", "(now() + interval 1 day)"),
        ("a COLLATE utf8mb4_bin", "(`a` collate utf8mb4_bin)"),
        ("if(1, 2, NULL)", "if(1,2,NULL)"),
        ("_latin1'x'", "_latin1'x'"),
        ("nosuch(a)", "`nosuch`(`a`)"),
        ("d.f('it''s')", "`d`.`f`(_utf8mb4'it\\'s')"),
        ("`a``b`", "`a``b`"),
    ] {
        assert_eq!(print::expr(&expr(sql), print::Style { charset: Some("utf8mb4"), ..Default::default() }), printed);
    }
    let StatementKind::CreateTable(table) = statement(
        "CREATE TABLE t (a BOOL, b INTEGER(5), c INT(5) ZEROFILL, d VARCHAR(3) CHARSET latin1 COLLATE latin1_bin, e DEC,
         f ENUM('a', 'b''c'), g SERIAL, h NVARCHAR(3), i FLOAT(30), j TIMESTAMP(0), k CHAR, l DOUBLE PRECISION UNSIGNED)",
    )
    .kind
    else {
        panic!()
    };
    let types: Vec<String> = table
        .elements
        .iter()
        .map(|e| match e {
            TableElement::Column(column) => print::data_type(&column.ty),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        types,
        [
            "tinyint(1)", "int", "int(5) unsigned zerofill", "varchar(3) character set latin1 collate latin1_bin",
            "decimal(10,0)", "enum('a','b''c')", "bigint unsigned", "varchar(3) character set utf8mb3", "double",
            "timestamp", "char(1)", "double unsigned",
        ]
    );
}

#[test]
fn bytes_that_are_no_text() {
    let parsed = parse(b"SELECT _binary'\xff\x00\\0', '\xe9'", &Mode::default()).expect("binary strings");
    let StatementKind::Query(query) = parsed.statement.kind else { panic!() };
    let QueryBody::Select(select) = query.body else { panic!() };
    let SelectItem::Expr { expr, .. } = &select.items[0] else { panic!() };
    let ExprKind::Literal(Literal::String { value, .. }) = &expr.kind else { panic!() };
    assert_eq!(value[..], *b"\xff\0\0");
    // A name is text.
    assert_eq!(parse(b"SELECT a\xff", &Mode::default()).expect_err("no name").code, 1300);
}

#[test]
fn a_password_is_never_shown() {
    let shown = format!("{:?}", statement("CREATE USER a IDENTIFIED BY 'hunter2'"));
    assert!(!shown.contains("hunter2") && !shown.contains("104, 117"), "{shown}");
}
