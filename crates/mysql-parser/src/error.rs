//! What the parser answers when it can't: the server's code, SQLSTATE and wording.

/// An error of the parser's, as a client sees it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("ERROR {code} ({sqlstate}): {message}")]
pub struct ParseError {
    pub code: u16,
    pub sqlstate: &'static str,
    pub message: String,
}

impl ParseError {
    pub(crate) fn new(code: u16, sqlstate: &'static str, message: impl Into<String>) -> ParseError {
        ParseError { code, sqlstate, message: message.into() }
    }

    /// The server's 1064, about the text from `at` on. Also for a caller that wants no second
    /// statement (PREPARE): it is an error where [`crate::Parsed::next`] begins.
    pub fn syntax(sql: &[u8], at: usize) -> ParseError {
        const WHAT: &str = "You have an error in your SQL syntax; check the manual that corresponds to your MySQL \
                            server version for the right syntax to use";
        ParseError::near(WHAT, sql, at)
    }

    /// A 1064 with words of its own.
    pub(crate) fn near(what: &str, sql: &[u8], at: usize) -> ParseError {
        let at = at.min(sql.len());
        let line = 1 + sql[..at].iter().filter(|b| **b == b'\n').count();
        let near = &sql[at..sql.len().min(at + NEAR)];
        // What is no UTF-8, as a character cut in two, shows byte by byte.
        let mut text = String::with_capacity(near.len());
        for chunk in near.utf8_chunks() {
            text.push_str(chunk.valid());
            text.extend(chunk.invalid().iter().map(|b| char::from(*b)));
        }
        ParseError::new(1064, "42000", format!("{what} near '{text}' at line {line}"))
    }

    /// SQL of MySQL's that we, or the server itself, don't have.
    pub(crate) fn unsupported(what: &str) -> ParseError {
        ParseError::new(1235, "42000", format!("This version of MySQL doesn't yet support '{what}'"))
    }
}

/// How many bytes of the text an error shows.
const NEAR: usize = 80;
