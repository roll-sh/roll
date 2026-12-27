//! The parser against what a real 8.4.13 answered (tests/ask.py records it): statements that
//! WordPress, Laravel, Rails, Django, Prisma and mysqldump send, the manual's syntax, every keyword in
//! every kind of place, and views as the server prints them.

use std::path::Path;

use mysql_parser::ast::*;
use mysql_parser::{Mode, ParseError, Parsed, parse, print, view};

fn read(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn mode(names: &str) -> Mode {
    let mut mode = Mode::default();
    for name in names.split(',') {
        match name {
            "ANSI_QUOTES" => mode.ansi_quotes = true,
            "NO_BACKSLASH_ESCAPES" => mode.no_backslash_escapes = true,
            "PIPES_AS_CONCAT" => mode.pipes_as_concat = true,
            "IGNORE_SPACE" => mode.ignore_space = true,
            "HIGH_NOT_PRECEDENCE" => mode.high_not_precedence = true,
            "REAL_AS_FLOAT" => mode.real_as_float = true,
            "ANSI" => {
                (mode.ansi_quotes, mode.pipes_as_concat) = (true, true);
                (mode.ignore_space, mode.real_as_float) = (true, true);
            }
            _ => {}
        }
    }
    mode
}

/// The statements of a file, each with its mode and the server's answer.
fn asked(name: &str) -> Vec<(Mode, String, String)> {
    let sql = read(&format!("{name}.sql"));
    let answers = read(&format!("{name}.out"));
    let mut current = Mode::default();
    let mut statements = Vec::new();
    for block in sql.strip_suffix('\n').unwrap_or(&sql).split("\n--;\n") {
        let mut block = block;
        if let Some(rest) = block.strip_prefix("--mode") {
            let (names, rest) = rest.split_once('\n').unwrap_or((rest, ""));
            current = mode(names.trim());
            block = rest;
        }
        statements.push((current, block.to_owned()));
    }
    assert_eq!(statements.len(), answers.lines().count(), "{name}: record it again");
    statements.into_iter().zip(answers.lines()).map(|((m, s), a)| (m, s, a.to_owned())).collect()
}

/// What PREPARE makes of a text: a second statement is an error where it begins.
fn prepare(sql: &str, mode: &Mode) -> Result<Parsed, ParseError> {
    let parsed = parse(sql.as_bytes(), mode)?;
    match parsed.next {
        Some(next) => {
            let blank = sql[next..].len() - sql[next..].trim_start().len();
            Err(ParseError::syntax(sql.as_bytes(), next + blank))
        }
        None => Ok(parsed),
    }
}

/// The server's errors that are the parser's to find, and not a matter of what exists.
const PARSERS: &[u16] = &[
    1064, 1065, 1221, 1235, 1248, 1303, 1308, 1309, 1310, 1313, 1319, 1320, 1323, 1327, 1331, 1332, 1333, 1337, 1338,
    1350, 1367, 1407, 1525, 1630, 1641, 1791, 1800, 1801, 1818, 3953, 3954, 6037,
];

/// Statements we answer otherwise than the server, and why.
const DIFFERENT: &[(&str, &str)] = &[
    ("SELECT {ts 'x'} FROM t", "no time: the server falls back to the string, which the parser can't know"),
    ("CREATE PROCEDURE p() BEGIN SELECT ?; END", "PREPARE's own error; as a query it is 1064, as ours"),
];

fn holds(corpus: &str) {
    let wrong = differences(asked(&format!("corpus/{corpus}")), corpus);
    assert!(wrong.is_empty(), "{} differ:\n\n{}", wrong.len(), wrong.join("\n\n"));
}

/// Generated statements (tests/generate.py says how): `GENERATED=<directory> cargo test … generated -- --ignored`.
#[test]
#[ignore = "needs a directory of generated statements and the server's answers"]
fn generated() {
    let dir = std::env::var("GENERATED").expect("GENERATED");
    let mut wrong = differences(asked(&format!("{dir}/statements")), "statements");
    wrong.extend(view_differences(asked(&format!("{dir}/views"))).0);
    println!("{} differ:\n\n{}", wrong.len(), wrong.join("\n\n"));
}

fn differences(statements: Vec<(Mode, String, String)>, corpus: &str) -> Vec<String> {
    let mut wrong = Vec::new();
    for (mode, sql, answer) in statements {
        if DIFFERENT.iter().any(|(other, _)| *other == sql) {
            continue;
        }
        let ours = prepare(&sql, &mode);
        let (code, rest) = answer.split_once(' ').expect("a code");
        let expected = match code {
            "ok" => Ok(rest.parse::<u32>().expect("parameters")),
            code if PARSERS.contains(&code.parse().expect("a code")) => {
                let (state, message) = rest.split_once(' ').expect("a state");
                let message: String = serde_json::from_str(message).expect("a message");
                // The parser knows no current database.
                let message = message.replace(&format!("ask_{corpus}."), "");
                Err(format!("ERROR {code} ({state}): {message}"))
            }
            // It parsed.
            _ => Ok(ours.as_ref().map_or(0, |p| p.params)),
        };
        let ours_kind = ours.as_ref().ok().map(|p| p.statement.kind.clone());
        let got = ours.map(|p| p.params).map_err(|e| e.to_string());
        // Of statements nobody wrote, not all is told: an unknown variable or character set shows before
        // the syntax error after it, and what we don't support we don't read to its end.
        let certain = matches!(code, "ok" | "1064" | "1146" | "1054" | "1049" | "1295");
        let read = !matches!(ours_kind, Some(StatementKind::Unsupported(_)));
        if got != expected && (corpus != "statements" || certain && read && got.is_ok() != expected.is_ok()) {
            wrong.push(format!("{sql}\n    server: {expected:?}  [{answer}]\n    ours:   {got:?}"));
        }
    }
    wrong
}

#[test]
fn wordpress() {
    holds("wordpress");
}

#[test]
fn laravel() {
    holds("laravel");
}

#[test]
fn rails() {
    holds("rails");
}

#[test]
fn django() {
    holds("django");
}

#[test]
fn prisma_and_other_orms() {
    holds("prisma");
}

#[test]
fn mysqldump() {
    holds("mysqldump");
}

#[test]
fn the_manual() {
    holds("manual");
}

#[test]
fn stored_programs() {
    holds("program");
}

#[test]
fn sql_modes() {
    holds("modes");
}

/// Reserved words are the server's, and so is where the others can't be: every keyword as a name of
/// each kind, a function, a type, a unit…
#[test]
fn every_keyword_in_every_place() {
    let recorded = read("keywords.txt");
    let forms: Vec<&str> = recorded.lines().filter_map(|l| l.strip_prefix("form ")).collect();
    let words: Vec<(&str, &str)> =
        recorded.lines().filter(|l| !l.starts_with(['#']) && !l.starts_with("form ")).filter_map(|l| l.split_once(' ')).collect();
    assert_eq!(words.len(), 734);
    let mut wrong = Vec::new();
    for (word, answers) in words {
        // Two reserved words the server takes as labels, though they begin statements.
        let odd = ["ALTER", "UNLOCK"].contains(&word);
        for (form, answer) in forms.iter().zip(answers.chars()).filter(|(form, _)| !(odd && form.contains("%s:"))) {
            let sql = form.replace("%s", word);
            let ours = prepare(&sql, &Mode::default());
            let refused = ours.as_ref().is_err_and(|e| e.code == 1064);
            if refused != (answer == 'x') {
                wrong.push(format!("{sql}: the server {}", if refused { "takes it" } else { "refuses it" }));
            }
        }
    }
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
}

// Views.

/// What the engine's binder does to the views' queries, as far as their one table needs it: each
/// column says its table, the first of the FROM it is in.
fn bind(query: &mut Query) {
    for table in query.with.iter_mut().flat_map(|w| &mut w.tables) {
        bind(&mut table.query);
    }
    fn expr(e: &mut Expr, table: &str) {
        if let ExprKind::Column(ColumnName { schema, table: t, .. }) = &mut e.kind {
            *schema = None;
            t.get_or_insert_with(|| Ident { name: table.to_owned(), span: Span::default() });
        }
        if let ExprKind::Match { columns, .. } = &mut e.kind {
            for c in columns {
                c.table.get_or_insert_with(|| Ident { name: table.to_owned(), span: Span::default() });
            }
        }
        if let Some(query) = e.query_mut() {
            bind(query);
        }
        e.children_mut(&mut |child| expr(child, table));
    }
    let select = match &mut query.body {
        QueryBody::Select(select) => select,
        QueryBody::SetOperation(operation) => {
            for body in std::iter::once(&mut operation.first).chain(operation.rest.iter_mut().map(|arm| &mut arm.body)) {
                let values = QueryBody::Values(Vec::new());
                let span = Span::default();
                let mut part = Query {
                    with: None,
                    body: std::mem::replace(body, values),
                    order_by: Vec::new(),
                    limit: None,
                    locking: Vec::new(),
                    into: None,
                    span,
                };
                bind(&mut part);
                *body = part.body;
            }
            return;
        }
        QueryBody::Nested(query) => return bind(query),
        _ => return,
    };
    for table in &mut select.from {
        if let TableRefKind::Derived { query, .. } = &mut table.kind {
            bind(query);
        }
    }
    let table = match select.from.first().map(|t| &t.kind) {
        Some(TableRefKind::Table(t)) => t.alias.as_ref().unwrap_or(&t.name.name).name.clone(),
        Some(TableRefKind::Derived { alias, .. }) => alias.name.clone(),
        _ => "t".to_owned(),
    };
    for item in &mut select.items {
        if let SelectItem::Expr { expr: e, .. } = item {
            expr(e, &table);
        }
    }
    let conditions = select.filter.iter_mut().chain(&mut select.having);
    conditions.chain(&mut select.group_by).chain(query.order_by.iter_mut().map(|o| &mut o.expr)).for_each(|e| expr(e, &table));
    select.windows.iter_mut().for_each(|(_, spec)| spec.children_mut(&mut |e| expr(e, &table)));
}

/// The server's names for columns without an alias, and the text it keeps of a view.
#[test]
fn views_print_as_the_servers_do() {
    let (wrong, names_seen, views_seen) = view_differences(asked("views"));
    assert!(wrong.is_empty(), "{} differ:\n\n{}", wrong.len(), wrong.join("\n\n"));
    assert!(names_seen > 900 && views_seen > 600, "{names_seen} names, {views_seen} views");
}

/// Each that differs, and how many names and views there were.
fn view_differences(statements: Vec<(Mode, String, String)>) -> (Vec<String>, u32, u32) {
    let (mut wrong, mut names_seen, mut views_seen) = (Vec::new(), 0, 0);
    for (mode, sql, answer) in statements {
        let (names, kept): (Option<Vec<String>>, Option<String>) = serde_json::from_str(&answer).expect("an answer");
        let Some(names) = names.filter(|_| DIFFERENT.iter().all(|(other, _)| *other != sql)) else { continue };
        let mut query = match prepare(&sql, &mode) {
            Ok(Parsed { statement: Statement { kind: StatementKind::Query(query), .. }, .. }) => *query,
            Err(e) if e.code == 1235 => continue,
            other => {
                wrong.push(format!("{sql}\n    ours: {other:?}"));
                continue;
            }
        };
        let mut first = &query.body;
        while let QueryBody::SetOperation(operation) = first {
            first = &operation.first;
        }
        if let QueryBody::Select(select) = first {
            let ours: Option<Vec<String>> = select
                .items
                .iter()
                .map(|item| match item {
                    SelectItem::Expr { name, .. } => Some(name.clone()),
                    SelectItem::Wildcard { .. } => None,
                })
                .collect();
            if let Some(ours) = ours.filter(|_| query.into.is_none()) {
                names_seen += 1;
                if ours != names {
                    wrong.push(format!("{sql}\n    server: {names:?}\n    ours:   {ours:?}"));
                }
            }
        }
        let Some(kept) = kept else { continue };
        bind(&mut query);
        view::canonical(&mut query);
        let ours = print::query(&query, print::Style::default());
        views_seen += 1;
        if ours != kept && !BINDERS.iter().any(|part| sql.contains(part)) {
            wrong.push(format!("{sql}\n    server: {kept}\n    ours:   {ours}"));
        }
    }
    (wrong, names_seen, views_seen)
}

/// Views, by a part of their statement, whose text needs more than the parser has.
const BINDERS: &[&str] = &[
    // The connection's character set, and what a type is.
    "as char)", "as char(10))", "as char binary)", "char)", "char(10))", "character(10))", "N'abc'", "n'a", "0xE9", "json_value",
    " time(d)", " time (d)", "timestamp(d)", "timestamp (d)", "{ts 'x'}", "varchar(10) path",
    // `*`, the case of columns, aliases, positions, USING, NATURAL, and what is unused.
    "SELECT A ", "t.A ", "SELECT * FROM t", "select * from t", ".* ", "* from c)", "table t", "natural", "using (a", "group by 1",
    "order by 1", "order by z", "group by q", "rollup order by", "rollup having s", "column_0", "values(", "values (",
    " window w as ()", "from t window w as (order by a)", "1 window w as", "w2 as (w)", "(values row(1,2)) x",
    // The same said otherwise.
    "trim('a' from", "char(77", "char(1 using", "as binary(2))", "name_const", "all (select 1) = 1", "(j) = 1",
    "index(t ib)", "join lateral", "not exists (select 1) and 1", "limit 5) limit 1", "(select 2 union all select 3)",
];

/// A printed query parses to what was printed.
#[test]
fn printing_and_parsing_again_gives_the_same() {
    let mut wrong = Vec::new();
    let mut seen = 0;
    let files = ["wordpress", "laravel", "rails", "django", "prisma", "manual"].map(|f| format!("corpus/{f}"));
    for (mode, sql, _) in files.iter().map(String::as_str).chain(["views"]).flat_map(asked) {
        let Ok(parsed) = prepare(&sql, &mode) else { continue };
        let StatementKind::Query(query) = parsed.statement.kind else { continue };
        if query.into.is_some() {
            continue;
        }
        seen += 1;
        let once = print::query(&query, print::Style::default());
        let again = match prepare(&once, &Mode::default()) {
            Ok(Parsed { statement: Statement { kind: StatementKind::Query(again), .. }, .. }) => again,
            other => {
                wrong.push(format!("{sql}\n    printed: {once}\n    parsed:  {other:?}"));
                continue;
            }
        };
        let twice = print::query(&again, print::Style::default());
        if once != twice {
            wrong.push(format!("{sql}\n    once:  {once}\n    twice: {twice}"));
        }
    }
    assert!(wrong.is_empty(), "{} differ:\n\n{}", wrong.len(), wrong.join("\n\n"));
    assert!(seen > 1000, "{seen}");
}
