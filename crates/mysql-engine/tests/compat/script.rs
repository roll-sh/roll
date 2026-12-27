//! A script: SQL statements as the `mysql` client reads them (`;`, `DELIMITER`), with sessions.
//!
//! ```text
//! -- volatile: CREATE_TIME        the next statement's columns whose values differ each time
//! -- unordered                    the next statement's rows come in no order (SELECTs without
//! -- ordered                      ORDER BY are unordered by themselves)
//! -- unasked                      nobody asks SHOW WARNINGS after the next statement: that changes what
//!                                 FOUND_ROWS(), @@warning_count and the like say then
//! -- with: 3, 2.5e0, 'x', NULL    the next statement is prepared and gets these parameters, as from a driver:
//!                                 an integer, a DOUBLE (so NAN and INFINITY), a text
//! s2: BEGIN;                      in session s2 (s1 when nothing is said)
//! s2 waits: UPDATE t SET a = 1;   it has to wait for another session
//! s2 finishes;                    now it has its answer
//! s2 leaves;                      the connection closes
//! ```

use mysql_async::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Run,
    Waits,
    Finishes,
    Leaves,
}

#[derive(Debug, Clone)]
pub struct Statement {
    pub session: String,
    pub kind: Kind,
    pub sql: String,
    pub volatile: Vec<String>,
    pub ordered: bool,
    pub unasked: bool,
    pub with: Option<Vec<Value>>,
    /// Names the statement in records and in pending.txt, also after others were added around it.
    pub id: String,
}

pub fn parse(text: &str) -> Vec<Statement> {
    let mut seen = std::collections::HashMap::new();
    let mut out = Vec::new();
    for (sql, hints) in split(text) {
        let (session, kind, sql) = session(&sql);
        let mut volatile = Vec::new();
        let mut ordered = is_ordered(&sql);
        let mut unasked = false;
        let mut with = None;
        for hint in hints {
            if let Some(names) = hint.strip_prefix("volatile:") {
                volatile.extend(names.split_whitespace().map(str::to_lowercase));
            } else if hint == "unordered" {
                ordered = false;
            } else if hint == "ordered" {
                ordered = true;
            } else if hint == "unasked" {
                unasked = true;
            } else if let Some(values) = hint.strip_prefix("with:") {
                with = Some((values.trim().to_string(), super::params::given(values)));
            }
        }
        let mut key = format!("{session} {kind:?} {sql}");
        if let Some((values, _)) = &with {
            key += &format!(" with {values}");
        }
        let with = with.map(|(_, values)| values);
        let nth = seen.entry(key.clone()).and_modify(|n| *n += 1).or_insert(0);
        let id = format!("{:08x}", fnv(&format!("{key} {nth}")));
        out.push(Statement { session, kind, sql, volatile, ordered, unasked, with, id });
    }
    out
}

fn fnv(s: &str) -> u32 {
    s.bytes().fold(0x811c_9dc5, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193))
}

fn session(sql: &str) -> (String, Kind, String) {
    let all = || ("s1".to_string(), Kind::Run, sql.to_string());
    let digits = sql.strip_prefix('s').map_or(0, |r| r.bytes().take_while(u8::is_ascii_digit).count());
    if digits == 0 {
        return all();
    }
    let (name, rest) = sql.split_at(1 + digits);
    let (kind, sql) = match rest {
        " finishes" => (Kind::Finishes, ""),
        " leaves" => (Kind::Leaves, ""),
        _ => match (rest.strip_prefix(':'), rest.strip_prefix(" waits:")) {
            (Some(sql), _) => (Kind::Run, sql),
            (_, Some(sql)) => (Kind::Waits, sql),
            _ => return all(),
        },
    };
    (name.to_string(), kind, sql.trim().to_string())
}

/// Whether the statement says in which order its rows come: ORDER BY outside parentheses, or any
/// statement that isn't a query (SHOW, CHECK TABLE, CALL …).
fn is_ordered(sql: &str) -> bool {
    let mut words = Vec::new();
    let (mut depth, mut word) = (0i32, String::new());
    for (c, plain) in marked(sql) {
        if plain && (c.is_alphanumeric() || c == '_') {
            word.push(c.to_ascii_lowercase());
            continue;
        }
        if depth == 0 && !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        word.clear();
        match c {
            '(' if plain => depth += 1,
            ')' if plain => depth -= 1,
            _ => {}
        }
    }
    if depth == 0 && !word.is_empty() {
        words.push(word);
    }
    let query = sql.starts_with('(')
        || words.first().is_some_and(|w| ["select", "with", "table", "values"].contains(&w.as_str()));
    !query || words.windows(2).any(|w| w == ["order", "by"])
}

/// Every character, and whether it is outside quotes and comments.
fn marked(sql: &str) -> Vec<(char, bool)> {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let end = skip(&chars, i);
        if end > i {
            out.extend(chars[i..end].iter().map(|c| (*c, false)));
            i = end;
        } else {
            out.push((chars[i], true));
            i += 1;
        }
    }
    out
}

/// The end of the quoted text or comment that starts at `i`, or `i`. `/*! … */` is SQL.
pub fn skip(c: &[char], i: usize) -> usize {
    let at = |n: usize| c.get(n).copied();
    let line = |from: usize| c[from..].iter().position(|c| *c == '\n').map_or(c.len(), |n| from + n);
    match c[i] {
        q @ ('\'' | '"' | '`') => {
            let mut n = i + 1;
            while let Some(x) = at(n) {
                match x {
                    '\\' if q != '`' => n += 1,
                    x if x == q && at(n + 1) == Some(q) => n += 1,
                    x if x == q => return n + 1,
                    _ => {}
                }
                n += 1;
            }
            c.len()
        }
        '#' => line(i),
        '-' if at(i + 1) == Some('-') && at(i + 2).is_none_or(char::is_whitespace) => line(i),
        '/' if at(i + 1) == Some('*') && !matches!(at(i + 2), Some('!' | '+')) => {
            (i + 2..c.len()).find(|n| at(*n) == Some('*') && at(n + 1) == Some('/')).map_or(c.len(), |n| n + 2)
        }
        _ => i,
    }
}

/// Statements with the `-- hint` lines written before each.
fn split(text: &str) -> Vec<(String, Vec<String>)> {
    let c: Vec<char> = text.chars().collect();
    let mut delimiter = vec![';'];
    let (mut out, mut hints, mut now) = (Vec::new(), Vec::new(), String::new());
    let mut i = 0;
    while i < c.len() {
        let fresh = now.trim().is_empty();
        if fresh && c[i..].iter().take(10).collect::<String>().eq_ignore_ascii_case("delimiter ") {
            let end = c[i..].iter().position(|c| *c == '\n').map_or(c.len(), |n| i + n);
            delimiter = c[i + 10..end].iter().collect::<String>().trim().chars().collect();
            i = end;
            continue;
        }
        if c[i..].starts_with(&delimiter) {
            if !fresh {
                out.push((now.trim().to_string(), std::mem::take(&mut hints)));
            }
            now.clear();
            i += delimiter.len();
            continue;
        }
        let end = skip(&c, i).max(i + 1);
        let piece: String = c[i..end].iter().collect();
        match piece.strip_prefix("--") {
            Some(hint) if fresh => hints.push(hint.trim().to_string()),
            _ => now.push_str(&piece),
        }
        i = end;
    }
    if !now.trim().is_empty() {
        out.push((now.trim().to_string(), hints));
    }
    out
}

#[test]
fn a_script_splits_as_the_client_reads_it() {
    let s = parse(
        "-- about\nSELECT ';' -- x;\n, \"a\\\";\";\ns2 waits: UPDATE t SET a=1;\ns2 finishes;\nDELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END//\nDELIMITER ;\n-- volatile: Create_time\nSHOW TABLE STATUS; SELECT (SELECT 1 ORDER BY 1); SELECT a FROM t ORDER BY a; SELECT 1; SELECT 1",
    );
    assert_eq!(s.len(), 9);
    assert_eq!((s[1].session.as_str(), s[1].kind, s[1].sql.as_str()), ("s2", Kind::Waits, "UPDATE t SET a=1"));
    assert_eq!(s[2].kind, Kind::Finishes);
    assert_eq!(s[3].sql, "CREATE PROCEDURE p() BEGIN SELECT 1; END");
    assert_eq!(s[4].volatile, ["create_time"]);
    assert_eq!(s.iter().map(|s| s.ordered).collect::<Vec<_>>(), [false, true, true, true, true, false, true, false, false]);
    assert_ne!(s[7].id, s[8].id);
}
