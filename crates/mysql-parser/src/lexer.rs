//! Text to tokens, one at a time: a statement of a long text costs only itself.

use crate::Mode;
use crate::ast::Span;
use crate::keywords::{self, Kw};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    /// The end of the text.
    End,
    /// An unquoted name that is no keyword.
    Word,
    /// A name in backticks, or in double quotes under ANSI_QUOTES.
    Quoted,
    Kw(Kw),
    /// The name of a function that is one only when `(` follows at once (`count(`): the manual's
    /// "Function Name Parsing and Resolution".
    Func,
    /// `@name`, `@'name'`, or `@` alone, whose name is empty.
    UserVar,
    /// `@@`
    SystemVar,
    Int,
    /// Digits with a point.
    Decimal,
    /// With an exponent.
    Float,
    String,
    /// `N'…'`
    NString,
    /// `X'…'`, `0x…`
    Hex,
    /// `B'…'`, `0b…`
    Bit,
    /// `_utf8mb4`: its charset, by the server's name.
    Introducer(&'static str),
    /// `?`
    Param,
    /// `/*+ … */`, only right after the word that may have hints.
    Hint,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Comma,
    Dot,
    Semicolon,
    Colon,
    /// `:=`
    Assign,
    Eq,
    NullSafeEq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Tilde,
    Bang,
    Pipe,
    PipePipe,
    Amp,
    AmpAmp,
    Caret,
    Shl,
    Shr,
    /// `->`
    Arrow,
    /// `->>`
    ArrowArrow,
    /// What no token begins with, or one that doesn't end: a syntax error where it starts.
    Bad,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: Tok,
    pub start: usize,
    pub end: usize,
}

impl Token {
    pub fn span(&self) -> Span {
        Span::new(self.start, self.end)
    }
}

/// What `/*!NNNNN` is held against: 8.4.13.
const VERSION: u32 = 80413;

pub struct Lexer<'a> {
    sql: &'a [u8],
    mode: Mode,
    at: usize,
    /// In a `/*! … */` whose contents count.
    in_version: bool,
    /// The last token was a dot that touches this one, so a word is a name whatever it says.
    after_dot: bool,
    /// The last token was `@@`, after which the server skips no blanks.
    after_system: bool,
    /// The last token was a word that may have hints after it.
    hints: bool,
    /// Ranges a name made of the text leaves out: `/*!80000`, its `*/`, and whole skipped comments.
    pub markers: Vec<(usize, usize)>,
}

impl<'a> Lexer<'a> {
    pub fn new(sql: &'a [u8], mode: Mode) -> Lexer<'a> {
        Lexer {
            sql,
            mode,
            at: 0,
            in_version: false,
            after_dot: false,
            after_system: false,
            hints: false,
            markers: Vec::new(),
        }
    }

    /// Goes on from `at`, where a token begins and no `/*! … */` is open.
    pub fn from(sql: &'a [u8], mode: Mode, at: usize) -> Lexer<'a> {
        Lexer { at, ..Lexer::new(sql, mode) }
    }

    pub fn in_version(&self) -> bool {
        self.in_version
    }

    fn byte(&self, i: usize) -> u8 {
        self.sql.get(i).copied().unwrap_or(0)
    }

    pub fn next(&mut self) -> Token {
        let before = self.at;
        let blanks = if self.after_system { Ok(()) } else { self.skip_blanks() };
        self.after_dot &= self.at == before;
        let start = self.at;
        let kind = match blanks {
            Ok(()) => self.token(),
            Err(Unclosed) => {
                self.at = self.sql.len();
                Tok::Bad
            }
        };
        self.after_dot = kind == Tok::Dot;
        self.after_system = kind == Tok::SystemVar;
        self.hints =
            matches!(kind, Tok::Kw(Kw::SELECT | Kw::INSERT | Kw::REPLACE | Kw::UPDATE | Kw::DELETE));
        Token { kind, start, end: self.at }
    }

    /// Moves to the next token. If a comment there doesn't end, `at` is where it begins.
    fn skip_blanks(&mut self) -> Result<(), Unclosed> {
        loop {
            match self.byte(self.at) {
                b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => self.at += 1,
                b'#' => self.skip_line(),
                // `--` begins a comment only before a blank or a control character, or at the end.
                b'-' if self.byte(self.at + 1) == b'-'
                    && self.sql.get(self.at + 2).is_none_or(|b| *b <= b' ' || *b == 0x7f) =>
                {
                    self.skip_line()
                }
                b'*' if self.in_version && self.byte(self.at + 1) == b'/' => {
                    self.in_version = false;
                    self.markers.push((self.at, self.at + 2));
                    self.at += 2;
                }
                b'/' if self.byte(self.at + 1) == b'*' => {
                    let start = self.at;
                    if self.byte(start + 2) == b'!' {
                        let digits = self.sql[start + 3..].iter().take(6).take_while(|b| b.is_ascii_digit()).count();
                        // Six digits need a blank after them; else the version is the first five.
                        let digits = match digits {
                            6 if self.byte(start + 9).is_ascii_whitespace() => 6,
                            5 | 6 => 5,
                            _ => 0,
                        };
                        let version =
                            self.sql[start + 3..start + 3 + digits].iter().fold(0, |n, d| n * 10 + (d - b'0') as u32);
                        if version <= VERSION {
                            self.in_version = true;
                            self.at = start + 3 + digits;
                            self.markers.push((start, self.at));
                            continue;
                        }
                        self.at = self.comment_end(start + 2, true)?;
                        self.markers.push((start, self.at));
                    } else if self.byte(start + 2) == b'+' && self.hints {
                        return Ok(());
                    } else {
                        self.at = self.comment_end(start + 2, false)?;
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    fn skip_line(&mut self) {
        let rest = &self.sql[self.at..];
        self.at += rest.iter().position(|b| *b == b'\n').map_or(rest.len(), |i| i + 1);
    }

    /// Where the comment whose text begins at `at` ends; `nested` ones may hold others.
    fn comment_end(&self, mut at: usize, nested: bool) -> Result<usize, Unclosed> {
        while at + 1 < self.sql.len() {
            match (self.sql[at], self.sql[at + 1]) {
                (b'*', b'/') => return Ok(at + 2),
                (b'/', b'*') if nested => at = self.comment_end(at + 2, false)?,
                _ => at += 1,
            }
        }
        Err(Unclosed)
    }

    fn token(&mut self) -> Tok {
        let start = self.at;
        let Some(&first) = self.sql.get(start) else {
            // An open `/*!80000` is an error at the end of the text.
            return if self.in_version { Tok::Bad } else { Tok::End };
        };
        // Some clients send the NUL that ends their string (mysqlslap).
        if first == 0 && self.sql[start..].iter().all(|b| *b == 0) {
            return if self.in_version { Tok::Bad } else { Tok::End };
        }
        let second = self.byte(start + 1);
        let third = self.byte(start + 2);
        let (kind, len) = match first {
            b'\'' => return self.quoted(b'\'', Tok::String),
            b'"' if self.mode.ansi_quotes => return self.quoted(b'"', Tok::Quoted),
            b'"' => return self.quoted(b'"', Tok::String),
            b'`' => return self.quoted(b'`', Tok::Quoted),
            b'n' | b'N' if second == b'\'' && !self.after_dot => {
                self.at += 1;
                return self.quoted(b'\'', Tok::NString);
            }
            b'x' | b'X' if second == b'\'' && !self.after_dot => {
                return self.digits(Tok::Hex, |b| b.is_ascii_hexdigit());
            }
            b'b' | b'B' if second == b'\'' && !self.after_dot => {
                return self.digits(Tok::Bit, |b| matches!(b, b'0' | b'1'));
            }
            b'0'..=b'9' if !self.after_dot => return self.number(),
            b'.' if second.is_ascii_digit() && !self.word_before(start) => return self.number(),
            b if is_word(b) => return self.word(),
            b'@' if second == b'@' => (Tok::SystemVar, 2),
            b'@' => return self.user_var(),
            b'/' if second == b'*' => {
                // Only a hint gets here.
                let Ok(end) = self.comment_end(start + 3, false) else { return Tok::Bad };
                self.at = end;
                return Tok::Hint;
            }
            b'(' => (Tok::LParen, 1),
            b')' => (Tok::RParen, 1),
            b'{' => (Tok::LBrace, 1),
            b'}' => (Tok::RBrace, 1),
            b',' => (Tok::Comma, 1),
            b'.' => (Tok::Dot, 1),
            b';' => (Tok::Semicolon, 1),
            b':' if second == b'=' => (Tok::Assign, 2),
            b':' => (Tok::Colon, 1),
            b'?' if !is_word(second) => (Tok::Param, 1),
            b'=' => (Tok::Eq, 1),
            b'<' if second == b'=' && third == b'>' => (Tok::NullSafeEq, 3),
            b'<' if second == b'=' => (Tok::Le, 2),
            b'<' if second == b'>' => (Tok::Ne, 2),
            b'<' if second == b'<' => (Tok::Shl, 2),
            b'<' => (Tok::Lt, 1),
            b'>' if second == b'=' => (Tok::Ge, 2),
            b'>' if second == b'>' => (Tok::Shr, 2),
            b'>' => (Tok::Gt, 1),
            b'!' if second == b'=' => (Tok::Ne, 2),
            // One NOT, not two: `!!5` is 0.
            b'!' if second == b'!' => (Tok::Bang, 2),
            b'!' => (Tok::Bang, 1),
            b'+' => (Tok::Plus, 1),
            b'-' if second == b'>' && third == b'>' => (Tok::ArrowArrow, 3),
            b'-' if second == b'>' => (Tok::Arrow, 2),
            b'-' => (Tok::Minus, 1),
            b'*' => (Tok::Star, 1),
            b'/' => (Tok::Slash, 1),
            b'%' => (Tok::Percent, 1),
            b'~' => (Tok::Tilde, 1),
            b'|' if second == b'|' => (Tok::PipePipe, 2),
            b'|' => (Tok::Pipe, 1),
            b'&' if second == b'&' => (Tok::AmpAmp, 2),
            b'&' => (Tok::Amp, 1),
            b'^' => (Tok::Caret, 1),
            _ => (Tok::Bad, 1),
        };
        self.at += len;
        kind
    }

    /// An unquoted name ends right before `at`, so a dot there qualifies: `t.1`.
    fn word_before(&self, at: usize) -> bool {
        at > 0 && is_word(self.sql[at - 1])
    }

    fn quoted(&mut self, quote: u8, kind: Tok) -> Tok {
        let escapes = quote != b'`' && kind != Tok::Quoted && !self.mode.no_backslash_escapes;
        let start = self.at;
        let mut i = start + 1;
        while let Some(&b) = self.sql.get(i) {
            if b == b'\\' && escapes {
                i += 2;
            } else if b != quote {
                i += 1;
            } else if self.byte(i + 1) == quote {
                i += 2;
            } else {
                self.at = i + 1;
                return kind;
            }
        }
        self.at = self.sql.len();
        Tok::Bad
    }

    /// `x'…'` and `b'…'`.
    fn digits(&mut self, kind: Tok, digit: fn(&u8) -> bool) -> Tok {
        let from = self.at + 2;
        let n = self.sql[from..].iter().take_while(|b| digit(b)).count();
        self.at = from + n;
        if self.byte(self.at) != b'\'' || kind == Tok::Hex && n % 2 == 1 {
            return Tok::Bad;
        }
        self.at += 1;
        kind
    }

    fn number(&mut self) -> Tok {
        let start = self.at;
        let run = |from: usize, digit: fn(&u8) -> bool| {
            from + self.sql[from.min(self.sql.len())..].iter().take_while(|b| digit(b)).count()
        };
        if self.byte(start) == b'0' {
            for (letter, kind, digit) in [
                (b'x', Tok::Hex, (|b| b.is_ascii_hexdigit()) as fn(&u8) -> bool),
                (b'b', Tok::Bit, |b| matches!(b, b'0' | b'1')),
            ] {
                let end = run(start + 2, digit);
                if self.byte(start + 1) == letter && end > start + 2 && !is_word(self.byte(end)) {
                    self.at = end;
                    return kind;
                }
            }
        }
        let whole = run(start, u8::is_ascii_digit);
        let point = self.byte(whole) == b'.';
        let end = if point { run(whole + 1, u8::is_ascii_digit) } else { whole };
        if matches!(self.byte(end), b'e' | b'E') {
            let digits = end + 1 + matches!(self.byte(end + 1), b'+' | b'-') as usize;
            let exponent = run(digits, u8::is_ascii_digit);
            if exponent > digits {
                self.at = exponent;
                return Tok::Float;
            }
        }
        if point {
            self.at = end;
            return Tok::Decimal;
        }
        // `1a` is a name, and `1e`.
        if is_word(self.byte(end)) {
            return self.word();
        }
        self.at = end;
        Tok::Int
    }

    fn word(&mut self) -> Tok {
        let start = self.at;
        let len = self.sql[start..].iter().take_while(|b| is_word(**b)).count();
        self.at += len;
        let word = &self.sql[start..self.at];
        // Right before a dot and a name, too, every word is a name: `select.a`. (`@@global.a` isn't one.)
        let qualifies = self.byte(self.at) == b'.' && is_word(self.byte(self.at + 1)) && !self.after_system;
        if self.after_dot || qualifies {
            return Tok::Word;
        }
        if word[0] == b'_'
            && let Some(charset) = keywords::introducer(word)
        {
            return Tok::Introducer(charset);
        }
        let after = if self.mode.ignore_space {
            self.at + self.sql[self.at..].iter().take_while(|b| b.is_ascii_whitespace()).count()
        } else {
            self.at
        };
        if self.byte(after) == b'(' && is_spaceless(word) {
            return Tok::Func;
        }
        match Kw::find(word) {
            Some(kw) => Tok::Kw(kw),
            // `$$` begins nothing: the server keeps it.
            None if word.starts_with(b"$$") => Tok::Bad,
            None => Tok::Word,
        }
    }

    fn user_var(&mut self) -> Tok {
        self.at += 1;
        if matches!(self.byte(self.at), b'\'' | b'"' | b'`') {
            return match self.quoted(self.byte(self.at), Tok::UserVar) {
                Tok::Bad => Tok::Bad,
                _ => Tok::UserVar,
            };
        }
        self.at += self.sql[self.at..].iter().take_while(|b| is_word(**b) || **b == b'.').count();
        Tok::UserVar
    }
}

/// A comment without its `*/`.
struct Unclosed;

/// Letters, digits, `_`, `$` and everything beyond ASCII.
pub fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

/// The functions whose name must touch its `(`, unless IGNORE_SPACE.
const SPACELESS: &[&str] = &[
    "ADDDATE", "BIT_AND", "BIT_OR", "BIT_XOR", "CAST", "COUNT", "CURDATE", "CURTIME", "DATE_ADD",
    "DATE_SUB", "EXTRACT", "GROUP_CONCAT", "JSON_ARRAYAGG", "JSON_OBJECTAGG", "MAX", "MID", "MIN", "NOW",
    "POSITION", "SESSION_USER", "STD", "STDDEV", "STDDEV_POP", "STDDEV_SAMP", "ST_COLLECT", "SUBDATE",
    "SUBSTR", "SUBSTRING", "SUM", "SYSDATE", "SYSTEM_USER", "TRIM", "VARIANCE", "VAR_POP", "VAR_SAMP",
];

pub fn is_spaceless(word: &[u8]) -> bool {
    SPACELESS.iter().any(|f| f.as_bytes().eq_ignore_ascii_case(word))
}
