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
pub struct Piece {
    pub sql: String,
    pub word: String,
}

/// What the scan is in the middle of.
#[derive(Clone, Copy, PartialEq)]
enum In {
    Between,
    /// A word that began here.
    Word(usize),
    /// Something quoted, up to this. (A doubled quote ends one and begins the next, which comes to the same.)
    Quoted(u8),
    /// A `-` or a `/`, which may begin a comment.
    Maybe(u8),
    Line,
    /// A comment, and whether its last character was a `*`.
    Block(bool),
}

/// Cuts a text into statements. Every byte is looked at once, however the text arrives.
pub struct Splitter {
    text: String,
    /// Where the statement begins that isn't over yet, and how far it was looked at.
    from: usize,
    at: usize,
    inside: In,
    state: State,
    word: Option<String>,
}

impl Splitter {
    pub fn new() -> Self {
        Splitter { text: String::new(), from: 0, at: 0, inside: In::Between, state: State::Start, word: None }
    }

    pub fn push(&mut self, more: &str) {
        self.text.drain(..self.from);
        self.at -= self.from;
        if let In::Word(began) = &mut self.inside {
            *began -= self.from;
        }
        self.from = 0;
        self.text.push_str(more);
    }

    /// What isn't a complete statement yet.
    pub fn rest(&self) -> &str {
        &self.text[self.from..]
    }

    /// The next complete statement, its semicolon included.
    pub fn next(&mut self) -> Option<Piece> {
        while let Some(c) = self.text.as_bytes().get(self.at).copied() {
            let at = self.at;
            self.at += 1;
            match self.inside {
                In::Quoted(end) => {
                    if c == end {
                        self.inside = In::Between;
                    }
                    continue;
                }
                In::Line => {
                    if c == b'\n' {
                        self.inside = In::Between;
                    }
                    continue;
                }
                In::Block(star) => {
                    self.inside = if star && c == b'/' { In::Between } else { In::Block(c == b'*') };
                    continue;
                }
                In::Maybe(first) => {
                    if c == first && c == b'-' {
                        self.inside = In::Line;
                        continue;
                    }
                    if first == b'/' && c == b'*' {
                        self.inside = In::Block(false);
                        continue;
                    }
                    self.inside = In::Between;
                    self.token("");
                }
                In::Word(from) => {
                    if c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80 {
                        continue;
                    }
                    self.inside = In::Between;
                    let word = self.text[from..at].to_ascii_uppercase();
                    self.token(&word);
                }
                In::Between => {}
            }
            match c {
                b';' => {
                    if self.end() {
                        let sql = self.text[self.from..self.at].to_string();
                        self.from = self.at;
                        return Some(Piece { sql, word: self.word.take().unwrap_or_default() });
                    }
                }
                b'-' | b'/' => self.inside = In::Maybe(c),
                // (A byte order mark is a space to SQLite, wherever it is.)
                0xef if self.text.as_bytes()[self.at..].starts_with(&[0xbb, 0xbf]) => self.at += 2,
                b'\'' | b'"' | b'`' | b'[' => {
                    self.inside = In::Quoted(if c == b'[' { b']' } else { c });
                    self.token("");
                }
                c if c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 => self.inside = In::Word(at),
                c if c.is_ascii_whitespace() => {}
                _ => self.token(""),
            }
        }
        None
    }

    /// Anything but a semicolon; a word in capitals, or nothing.
    fn token(&mut self, word: &str) {
        self.word.get_or_insert_with(|| word.to_string());
        self.state = match (self.state, word) {
            (State::Start, "EXPLAIN") | (State::Explain, "QUERY" | "PLAN") => State::Explain,
            (State::Start | State::Explain, "CREATE") | (State::Create, "TEMP" | "TEMPORARY") => State::Create,
            (State::Create, "TRIGGER") => State::Trigger,
            (State::Start | State::Normal | State::Explain | State::Create, _) => State::Normal,
            (State::Semi, "END") => State::End,
            (State::Trigger | State::Semi | State::End, _) => State::Trigger,
        };
    }

    /// A semicolon: whether it ends the statement.
    fn end(&mut self) -> bool {
        let ends = !matches!(self.state, State::Trigger | State::Semi);
        self.state = if ends { State::Start } else { State::Semi };
        ends
    }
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
        let text = "-- a; comment\nINSERT INTO t VALUES ('a;b''c;', \"x;\", [y;]) /* ; **/ ;;\n \
                    create temp trigger r after insert on t begin select ';'; update t set a = case when 1 then 2 end; end ; \
                    EXPLAIN SELECT 1;SELECT 'é;' - 1 / 2 ; SELECT 2";
        let cut = |size: usize| {
            let (mut s, mut all, mut from) = (Splitter::new(), vec![], 0);
            while from < text.len() {
                let to = (from + size..).find(|i| *i >= text.len() || text.is_char_boundary(*i)).unwrap().min(text.len());
                s.push(&text[from..to]);
                from = to;
                all.extend(std::iter::from_fn(|| s.next()));
            }
            (all, s.rest().to_string())
        };
        let (all, rest) = cut(text.len());
        assert_eq!(all.iter().map(|p| p.word.as_str()).collect::<Vec<_>>(), ["INSERT", "", "CREATE", "EXPLAIN", "SELECT"]);
        assert_eq!(all.iter().map(|p| p.sql.as_str()).collect::<String>() + &rest, text);
        assert_eq!(rest, " SELECT 2");
        // However it arrives, it's cut at the same places.
        for size in 1..9 {
            assert_eq!(cut(size), (all.iter().map(|p| Piece { sql: p.sql.clone(), word: p.word.clone() }).collect(), rest.clone()), "{size}");
        }
        assert!(blank(" -- no\n /* sql */ ") && !blank(&rest));
    }
}
