//! A script's statement as an application's driver sends it: prepared, each literal a parameter.

use super::script::skip;
use mysql_async::Value;

/// How a driver sends its numbers: as Node's mysql2 (DOUBLE), as Go's and Java's (integers), as PHP's (texts).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Numbers {
    Doubles,
    Typed,
    Texts,
}

impl Numbers {
    pub fn named(name: &str) -> Option<Numbers> {
        Some(match name {
            "doubles" => Numbers::Doubles,
            "typed" => Numbers::Typed,
            "texts" => Numbers::Texts,
            _ => return None,
        })
    }

    fn value(self, text: &str) -> Value {
        match (self, text.parse::<i64>()) {
            (Numbers::Doubles, _) => Value::Double(text.parse().unwrap()),
            (Numbers::Typed, Ok(n)) => Value::Int(n),
            _ => Value::Bytes(text.into()),
        }
    }
}

/// The values of a script's `-- with:` line.
pub fn given(line: &str) -> Vec<Value> {
    let (mut out, mut minus) = (Vec::new(), false);
    for (token, ..) in tokens(line) {
        let sign = if std::mem::take(&mut minus) { "-" } else { "" };
        out.push(match token {
            Token::Sign('-') => {
                minus = true;
                continue;
            }
            Token::Sign(',') => continue,
            Token::Number(n) => match format!("{sign}{n}").parse() {
                Ok(n) => Value::Int(n),
                Err(_) => Value::Double(format!("{sign}{n}").parse().unwrap()),
            },
            Token::Text(t) => Value::Bytes(t.into()),
            Token::Word(w) if w == "null" => Value::NULL,
            Token::Word(w) if w == "nan" => Value::Double(f64::NAN),
            Token::Word(w) if w == "infinity" => Value::Double(f64::INFINITY),
            other => panic!("-- with:{line}: {other:?}"),
        });
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Word(String),
    Number(String),
    Text(String),
    Sign(char),
    /// A quoted name, a comment, a hexadecimal number.
    Other,
}

/// `sql` with `?` for its literals, and what they were. `None` of a statement that is no query and changes no
/// rows, or has none. Literals stay where a parameter can't be, or would mean something else: types' lengths,
/// JSON_TABLE, `ORDER BY 1`, names after AS.
pub fn parameters(sql: &str, numbers: Numbers) -> Option<(String, Vec<Value>)> {
    let tokens = tokens(sql);
    let words: Vec<&str> = tokens.iter().filter_map(|t| if let Token::Word(w) = &t.0 { Some(w.as_str()) } else { None }).collect();
    let first = words.first()?;
    let makes = *first == "create" && words.iter().take(4).any(|w| *w == "table") && words.contains(&"select");
    if !makes && !["select", "with", "insert", "replace", "update", "delete", "values", "call", "do", "table"].contains(first)
        || words.contains(&"json_table")
    {
        return None;
    }
    // A new table's columns are definitions, up to its SELECT.
    let from = if makes { tokens.iter().position(|t| t.0 == Token::Word("select".into()))? } else { 0 };
    let (mut out, mut values) = (String::new(), Vec::new());
    // The parentheses around: what stands before each, and whether ORDER BY or GROUP BY was said in it.
    let mut around: Vec<(String, bool)> = vec![(String::new(), false)];
    let chars: Vec<char> = sql.chars().collect();
    let mut copied = 0;
    for (i, (token, start, end)) in tokens.iter().enumerate() {
        let before = |n: usize| i.checked_sub(n).map(|i| &tokens[i].0);
        let word = |t: Option<&Token>| if let Some(Token::Word(w)) = t { w.clone() } else { String::new() };
        let after = tokens.get(i + 1).map(|t| &t.0);
        match token {
            Token::Sign('(') => around.push((word(before(1)), false)),
            Token::Sign(')') if around.len() > 1 => _ = around.pop(),
            Token::Word(w) if w == "by" => around.last_mut().unwrap().1 = true,
            Token::Word(w) if ["limit", "having", "rows", "range", "select", "for", "union", "separator"].contains(&w.as_str()) => {
                around.last_mut().unwrap().1 = false;
            }
            _ => {}
        }
        if i < from {
            continue;
        }
        let (inside, by) = around.last().unwrap();
        let previous = word(before(1));
        let typed = ["char", "binary", "decimal", "time", "datetime", "timestamp", "varchar", "float", "now", "current_timestamp", "curtime", "sysdate", "utc_timestamp", "utc_time", "partition", "nchar"];
        let alone = *by && (previous == "by" || before(1) == Some(&Token::Sign(','))) && !matches!(after, Some(Token::Sign('+' | '-' | '*' | '/' | '%' | '=' | '<' | '>')));
        // (8.4.13 announces a definition for `GROUP_CONCAT(a ORDER BY ?)` that it never sends: every client waits for it.)
        let lost = around.iter().rposition(|(w, by)| w == "group_concat" && *by).is_some_and(|g| around[g + 1..].iter().all(|(w, _)| w.is_empty() || w == "by"));
        if lost {
            continue;
        }
        let value = match token {
            Token::Number(n) if !typed.contains(&inside.as_str()) && !alone => numbers.value(n),
            // (Two texts beside each other are one, and DATE'…' or _latin1'…' is a literal of its own.)
            Token::Text(t)
                if !matches!(before(1), Some(Token::Text(_)))
                    && !matches!(after, Some(Token::Text(_)))
                    && !previous.starts_with('_')
                    && !["as", "date", "time", "timestamp", "n", "x", "b", "separator", "escape", "collate", "set", "using"].contains(&previous.as_str())
                    && before(1) != Some(&Token::Sign('>')) =>
            {
                Value::Bytes(t.clone().into())
            }
            Token::Word(w) if w == "null" && (matches!(before(1), Some(Token::Sign('(' | ',' | '='))) || ["then", "else"].contains(&previous.as_str())) => Value::NULL,
            _ => continue,
        };
        out.extend(&chars[copied..*start]);
        out.push('?');
        copied = *end;
        values.push(value);
    }
    out.extend(&chars[copied..]);
    (!values.is_empty()).then_some((out, values))
}

/// Each with where it begins and ends.
fn tokens(sql: &str) -> Vec<(Token, usize, usize)> {
    let c: Vec<char> = sql.chars().collect();
    let (mut out, mut i) = (Vec::new(), 0);
    let name = |c: char| c.is_alphanumeric() || c == '_' || c == '$' || c == '@';
    while i < c.len() {
        let end = skip(&c, i);
        let (token, end) = if end > i {
            match c[i] {
                '\'' | '"' => (unquoted(&c[i..end]).map_or(Token::Other, Token::Text), end),
                '`' => (Token::Other, end),
                _ => {
                    i = end;
                    continue;
                }
            }
        } else if c[i].is_whitespace() {
            i += 1;
            continue;
        } else if c[i].is_ascii_digit() || c[i] == '.' && c.get(i + 1).is_some_and(char::is_ascii_digit) && !(i > 0 && (name(c[i - 1]) || c[i - 1] == '`')) {
            let mut n = i;
            while n < c.len() && (name(c[n]) || c[n] == '.' || matches!(c[n], '+' | '-') && matches!(c[n - 1], 'e' | 'E')) {
                n += 1;
            }
            let text: String = c[i..n].iter().collect();
            let plain = text.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-')) && text.parse::<f64>().is_ok();
            (if plain { Token::Number(text) } else { Token::Other }, n)
        } else if name(c[i]) {
            let n = c[i..].iter().position(|c| !name(*c)).map_or(c.len(), |n| i + n);
            (Token::Word(c[i..n].iter().collect::<String>().to_lowercase()), n)
        } else {
            (Token::Sign(c[i]), i + 1)
        };
        out.push((token, i, end));
        i = end;
    }
    out
}

/// A text without its quotes; `None` with escapes that a value can't show as they are (`\%`).
fn unquoted(c: &[char]) -> Option<String> {
    let (q, inner) = (c[0], c.get(1..c.len().checked_sub(1)?)?);
    let (mut out, mut i) = (String::new(), 0);
    while i < inner.len() {
        match inner[i] {
            '\\' => {
                i += 1;
                out.push(match inner.get(i)? {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    '0' => '\0',
                    c @ ('\\' | '\'' | '"') => *c,
                    _ => return None,
                });
            }
            x if x == q => {
                i += 1;
                out.push(q);
            }
            x => out.push(x),
        }
        i += 1;
    }
    Some(out)
}

#[test]
fn literals_become_parameters() {
    let p = |sql: &str| parameters(sql, Numbers::Typed).map(|(sql, v)| (sql, v.iter().map(|v| v.as_sql(false)).collect::<Vec<_>>().join(" ")));
    let is = |sql: &str, to: &str, values: &str| assert_eq!(p(sql), Some((to.to_string(), values.to_string())), "{sql}");
    is("SELECT a1, 'it''s' FROM t WHERE a=1.5 AND b IS NULL LIMIT 3", "SELECT a1, ? FROM t WHERE a=? AND b IS NULL LIMIT ?", "'it\\'s' '1.5' 3");
    is("INSERT INTO t2 VALUES (1, NULL, DATE'2024-01-01'), (-2, 'x', 0x10)", "INSERT INTO t2 VALUES (?, ?, DATE'2024-01-01'), (-?, ?, 0x10)", "1 NULL 2 'x'");
    is("SELECT CAST(a AS CHAR(5)) AS 'n', b + 1 FROM t GROUP BY 1, b + 1 ORDER BY 2, a LIMIT 1", "SELECT CAST(a AS CHAR(5)) AS 'n', b + ? FROM t GROUP BY 1, b + ? ORDER BY 2, a LIMIT ?", "1 1 1");
    is("CREATE TABLE m (a DECIMAL(5,2)) SELECT 1 a", "CREATE TABLE m (a DECIMAL(5,2)) SELECT ? a", "1");
    assert_eq!(p("CREATE TABLE m (a INT DEFAULT 1)"), None);
    assert_eq!(p("SELECT a FROM t"), None);
    assert_eq!(given(" 3, -2.5e0, 'x', NULL"), [Value::Int(3), Value::Double(-2.5), Value::Bytes("x".into()), Value::NULL]);
}
