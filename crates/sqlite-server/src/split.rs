//! Where the statements of a SQL text end, for a text that arrives in pieces. The rules are `sqlite3_complete`'s (complete.c,
//! public domain): a semicolon ends a statement, but in a `CREATE TRIGGER` only the one after its `END` does.

#[derive(Clone, Copy, PartialEq)]
enum State {
    Start,
    Normal,
    Explain,
    Create,
    Trigger,
    /// A semicolon in a trigger, then `END`: another semicolon ends it.
    Semi,
    End,
}

/// One statement, and its first word in capitals.
#[derive(Debug, PartialEq)]
pub struct Piece<'a> {
    pub sql: &'a str,
    pub word: String,
}

/// The first complete statement of `text`, its semicolon included. `None`: it isn't all there.
pub fn first(text: &str) -> Option<Piece<'_>> {
    let b = text.as_bytes();
    let (mut state, mut i, mut word) = (State::Start, 0, String::new());
    while i < b.len() {
        let start = i;
        let token = match b[i] {
            b';' => {
                i += 1;
                ";"
            }
            c if c.is_ascii_whitespace() => {
                i += 1;
                continue;
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                i += b[i..].iter().position(|c| *c == b'\n')? + 1;
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2 + find(&b[i + 2..], b"*/")? + 2;
                continue;
            }
            quote @ (b'\'' | b'"' | b'`' | b'[') => {
                // (A doubled quote ends one string and begins the next, which comes to the same.)
                let end = if quote == b'[' { b']' } else { quote };
                i += 2 + b[i + 1..].iter().position(|c| *c == end)?;
                ""
            }
            c if c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 => {
                i += b[i..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'_' || **c == b'$' || **c >= 0x80).count();
                // (A word at the very end may go on in the next piece.)
                if i == b.len() {
                    return None;
                }
                &text[start..i]
            }
            _ => {
                i += 1;
                ""
            }
        };
        let is = |w: &str| token.eq_ignore_ascii_case(w);
        if state == State::Start && token != ";" {
            word = token.to_ascii_uppercase();
        }
        state = match state {
            State::Start if token == ";" => {
                return Some(Piece { sql: &text[..i], word });
            }
            State::Start if is("EXPLAIN") => State::Explain,
            State::Explain if is("QUERY") || is("PLAN") => State::Explain,
            State::Start | State::Explain if is("CREATE") => State::Create,
            State::Create if is("TEMP") || is("TEMPORARY") => State::Create,
            State::Create if is("TRIGGER") => State::Trigger,
            State::Start | State::Normal | State::Explain | State::Create if token == ";" => {
                return Some(Piece { sql: &text[..i], word });
            }
            State::Start | State::Normal | State::Explain | State::Create => State::Normal,
            State::End if token == ";" => return Some(Piece { sql: &text[..i], word }),
            State::Trigger | State::Semi | State::End if token == ";" => State::Semi,
            State::Semi if is("END") => State::End,
            State::Trigger | State::Semi | State::End => State::Trigger,
        };
    }
    None
}

fn find(b: &[u8], what: &[u8]) -> Option<usize> {
    b.windows(what.len()).position(|w| w == what)
}

/// Whether only space and comments are left.
pub fn blank(text: &str) -> bool {
    let mut rest = text.trim_start();
    loop {
        rest = if let Some(line) = rest.strip_prefix("--") {
            line.split_once('\n').map_or("", |(_, r)| r)
        } else if let Some(comment) = rest.strip_prefix("/*") {
            comment.split_once("*/").map_or("", |(_, r)| r)
        } else {
            return rest.is_empty();
        }
        .trim_start();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_end_where_sqlite_says() {
        let text = "-- a; comment\nINSERT INTO t VALUES ('a;b''c;', \"x;\", [y;]) /* ; */ ;;\n \
                    create temp trigger r after insert on t begin select ';'; update t set a = case when 1 then 2 end; end ; \
                    EXPLAIN SELECT 1;SELECT 'é;' ; SELECT 2";
        let mut rest = text;
        let mut seen = vec![];
        while let Some(p) = first(rest) {
            seen.push((p.word.clone(), p.sql.trim().len()));
            // Cut anywhere before its end, it isn't complete.
            let whole = p.sql.len();
            for cut in (0..whole).filter(|i| rest.is_char_boundary(*i)) {
                assert!(first(&rest[..cut]).is_none_or(|p| p.sql.len() < whole), "{:?}", &rest[..cut]);
            }
            rest = &rest[whole..];
        }
        let words: Vec<_> = seen.iter().map(|(w, _)| w.as_str()).collect();
        assert_eq!(words, ["INSERT", "", "CREATE", "EXPLAIN", "SELECT"]);
        assert_eq!(rest, " SELECT 2");
        assert!(blank(" -- no\n /* sql */ ") && !blank(rest));
    }
}
