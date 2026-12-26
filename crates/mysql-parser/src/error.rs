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

    /// SQL of MySQL's that we don't have.
    pub(crate) fn unsupported(what: &str) -> ParseError {
        ParseError::new(1235, "42000", format!("This version of MySQL doesn't yet support '{what}'"))
    }
}
