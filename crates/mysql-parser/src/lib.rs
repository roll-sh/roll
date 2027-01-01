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

use bytes::Bytes;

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

/// A word that is a name only in quotes, or after a dot.
pub fn is_reserved(word: &str) -> bool {
    keywords::Kw::find(word.as_bytes()).is_some_and(keywords::Kw::is_reserved)
}

/// One of these before a `(` isn't read as a function of a schema's, unless the schema or quotes say so.
pub fn is_grammars_call(word: &str) -> bool {
    is_keyword(word) || lexer::is_spaceless(word.as_bytes())
}

/// Parses the first statement of `sql`. A server that takes several in one text runs this one, then
/// parses `sql[next..]`: a syntax error stops only the statements from it on.
pub fn parse(sql: &[u8], mode: &Mode) -> Result<Parsed, ParseError> {
    parser::parse(sql, None, mode, None)
}

/// Asked every 32 KB that a statement's tree grows by, about, whether there is memory for so many bytes, and
/// for so many of literals' own: those a plan has in common with the tree.
pub type Room<'a> = &'a mut (dyn FnMut(usize, usize) -> bool + 'a);

/// [`parse`] within `room`: one letter of the text may become hundreds of bytes. 1041 if there is none.
pub fn parse_within(sql: &[u8], mode: &Mode, room: Room<'_>) -> Result<Parsed, ParseError> {
    parser::parse(sql, None, mode, Some(room))
}

/// [`parse_within`] whose long strings are parts of `sql` where they can be: nothing is copied of them, and
/// the text stays for as long as they do.
pub fn parse_shared(sql: &Bytes, mode: &Mode, room: Room<'_>) -> Result<Parsed, ParseError> {
    parser::parse(sql, Some(sql), mode, Some(room))
}

/// The first of the rows that are an [`ast::InsertSource::Listed`], whose text from some row on is `sql`:
/// so many as begin in its first `most` bytes, and where the next one begins, or the length of `sql`.
/// As [`parse_shared`].
pub fn rows(sql: &Bytes, mode: &Mode, most: usize, room: Room<'_>) -> Result<(Vec<Vec<ast::Expr>>, usize), ParseError> {
    parser::rows(sql, mode, most, room)
}

/// Calls `f`, which goes one level deeper into something, on more stack if little is left: levels are
/// bounded ([`Mode::max_depth`]), but what is left of a worker's 2 MiB when we are called isn't known.
fn deeper<T>(f: impl FnOnce() -> T) -> T {
    // Twice what is taken until the next level asks, unoptimised. The most isn't what one parses with (some 60 KB): a level
    // that fails drops what it had made, as high as a tree can be.
    const LEFT: usize = 512 << 10;
    // Tests see to that (`ROLL_STACK=tight`): every level gets the half, and whoever takes more ends there.
    #[cfg(debug_assertions)]
    if *TIGHT {
        return stacker::grow(LEFT / 2, f);
    }
    stacker::maybe_grow(LEFT, 4 << 20, f)
}

#[cfg(debug_assertions)]
static TIGHT: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("ROLL_STACK").is_some_and(|v| v == "tight"));
