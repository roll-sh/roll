//! MySQL 8.4's SQL: lexer, syntax tree, parser (docs/databases/README.md).
//!
//! Written from the reference manual's syntax chapters and by asking a real 8.4.13 server; nothing
//! here comes from MySQL's source, its grammar files or anything made from them.
//!
//! ```text
//!   text ──lexer──▶ tokens ──parser──▶ ast::Statement ──print──▶ text, as SHOW CREATE VIEW has it
//! ```
//!
//! The text is UTF-8 outside string literals and comments: a connection with another
//! `character_set_client` has its statements converted before they come here.

// A variant's size is no matter where a tree holds one of it, or has it in a box already.
#![allow(clippy::large_enum_variant)]

pub mod ast;
mod builtins;
mod error;
mod keywords;
mod lexer;
mod parser;
pub mod print;
pub mod view;

pub use error::ParseError;

/// What of the session changes how text reads: the parts of `sql_mode` that do, and a bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    /// `"…"` is a name, not a string.
    pub ansi_quotes: bool,
    /// `\` in a string is a character like any other.
    pub no_backslash_escapes: bool,
    /// `||` is CONCAT, not OR.
    pub pipes_as_concat: bool,
    /// `COUNT (*)` is a call; and the names of such functions are reserved.
    pub ignore_space: bool,
    /// NOT binds as closely as `!`.
    pub high_not_precedence: bool,
    /// `REAL` is FLOAT, not DOUBLE.
    pub real_as_float: bool,
    /// The highest tree the parser makes: expressions in expressions, queries, statements. A recursive
    /// walk of one has a stack this many calls deep. (Long lists, AND, OR and UNION aren't high.)
    pub max_depth: u32,
}

impl Default for Mode {
    fn default() -> Mode {
        Mode {
            ansi_quotes: false,
            no_backslash_escapes: false,
            pipes_as_concat: false,
            ignore_space: false,
            high_not_precedence: false,
            real_as_float: false,
            max_depth: 256,
        }
    }
}

/// One statement of a text, and where the next begins.
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    pub statement: ast::Statement,
    /// How many `?` it has.
    pub params: u32,
    /// How high its tree is, about: who clones or drops one of many levels needs the stack for them.
    pub height: u32,
    /// Where the text after its `;` begins, or `None` when nothing but blanks and comments follows.
    pub next: Option<usize>,
}

/// A word of the language's own, reserved or not: the server prints a name like it in quotes in places.
pub fn is_keyword(word: &str) -> bool {
    keywords::Kw::find(word.as_bytes()).is_some()
}

/// Parses the first statement of `sql`. A server that takes several in one text runs this one, then
/// parses `sql[next..]`: a syntax error stops only the statements from it on.
pub fn parse(sql: &[u8], mode: &Mode) -> Result<Parsed, ParseError> {
    parser::parse(sql, mode, None)
}

/// [`parse`], asking `room` every 32 KB that the statement's tree grows by, about, whether there is
/// memory for so many bytes: one letter of the text may become hundreds. 1041 if there isn't.
pub fn parse_within(sql: &[u8], mode: &Mode, room: &mut dyn FnMut(usize) -> bool) -> Result<Parsed, ParseError> {
    parser::parse(sql, mode, Some(room))
}

/// The first of the rows that are an [`ast::InsertSource::Listed`], whose text from some row on is `sql`:
/// so many as begin in its first `most` bytes, and where the next one begins, or the length of `sql`.
/// `room` as for [`parse_within`].
pub fn rows(sql: &[u8], mode: &Mode, most: usize, room: &mut dyn FnMut(usize) -> bool) -> Result<(Vec<Vec<ast::Expr>>, usize), ParseError> {
    parser::rows(sql, mode, most, room)
}

/// Calls `f`, which goes one level deeper into something, on more stack if little is left: levels are
/// bounded ([`Mode::max_depth`]), but what is left of a worker's 2 MiB when we are called isn't known.
fn deeper<T>(f: impl FnOnce() -> T) -> T {
    // More than any one level takes, unoptimised.
    const LEFT: usize = 192 << 10;
    stacker::maybe_grow(LEFT, 4 << 20, f)
}
