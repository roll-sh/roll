//! The parser: recursive descent over the lexer's tokens, one token ahead and at times a few.
//!
//! The height of a tree and the recursion that makes it are bounded by [`Parser::grow`] and
//! [`Parser::nest`]; nothing is parsed twice, so the time is linear in the text.

mod accounts;
mod ddl;
mod dml;
mod expr;
mod functions;
mod program;
mod query;
mod session;
mod show;
mod table;
mod types;

use std::collections::VecDeque;

use crate::ast::*;
use crate::keywords::Kw;
use crate::lexer::{Lexer, Tok, Token};
use crate::{Mode, ParseError, Parsed, Room};
use bytes::Bytes;

pub use expr::{binary, call};

type Res<T> = Result<T, ParseError>;

/// Bytes that a statement's tree grows by, about, between two questions whether there is room for more.
const STEP: usize = 32 << 10;

/// A string from so many bytes on is a part of the text, if it can be: what is kept of a shorter one keeps
/// no long text.
const PIECE: usize = 4 << 10;

/// The memory a token becomes a part of, about (tests/memory.rs), but for the bytes of a literal.
fn weight(t: Token) -> usize {
    match t.kind {
        Tok::LParen | Tok::RParen | Tok::Comma | Tok::Dot | Tok::Semicolon | Tok::End | Tok::Bad => 8,
        Tok::Int | Tok::Param | Tok::Kw(Kw::NULL) => 150,
        Tok::Decimal | Tok::Float | Tok::String | Tok::NString | Tok::Hex | Tok::Bit => 150,
        Tok::Word | Tok::Quoted | Tok::Func | Tok::UserVar | Tok::SystemVar => 320 + t.end - t.start,
        Tok::Kw(Kw::SELECT) => 1800,
        Tok::Kw(_) | Tok::Hint => 200,
        _ => 40,
    }
}

pub struct Parser<'a> {
    sql: &'a [u8],
    /// The same, where literals may be parts of it.
    shared: Option<&'a Bytes>,
    mode: Mode,
    lexer: Lexer<'a>,
    /// The token to be parsed.
    tok: Token,
    /// Those after it, as far as anyone looked.
    ahead: VecDeque<Token>,
    /// Where the last parsed token ended.
    last_end: usize,
    params: u32,
    /// How many [`Parser::nest`] are open.
    depth: u32,
    /// `depth` where the innermost statement began: its own query, and none in it, may have an INTO.
    statement_depth: u32,
    /// The height of what the innermost one has made so far.
    high: u32,
    /// In a stored program's body, and what holds there.
    program: Option<program::Scope>,
    /// `SELECT … INTO … FROM`, on its way to its [`Query`].
    into: Option<SelectInto>,
    /// How long the first of a string literal's pieces is: what a column made of it is called.
    first_piece: usize,
    /// What the tokens since `room` was asked take, and whether it had none.
    weight: usize,
    /// And the bytes of literals among them.
    literals: usize,
    room: Option<Room<'a>>,
    refused: bool,
}

pub fn parse<'a>(sql: &'a [u8], shared: Option<&'a Bytes>, mode: &Mode, room: Option<Room<'a>>) -> Res<Parsed> {
    // As the server does with every text it gets.
    let blanks = sql.iter().rev().take_while(|b| **b == b';' || b.is_ascii_whitespace()).count();
    let sql = &sql[..sql.len() - blanks];
    let mut p = Parser::new(sql, shared, mode, room);
    if p.at(Tok::End) {
        p.found_room()?;
        if sql.is_empty() {
            return Err(ParseError::new(1065, "42000", "Query was empty"));
        }
        // Comments alone are a statement that does nothing.
        let statement = Statement { kind: StatementKind::Do(Vec::new()), span: Span::default() };
        return Ok(Parsed { statement, params: 0, height: 0, next: None });
    }
    let statement = p.statement();
    p.found_room()?;
    let statement = statement?;
    let mut next = None;
    if p.at(Tok::Semicolon) {
        let after = p.tok.end;
        p.advance();
        // Else the statements after it would seem not to be there.
        p.found_room()?;
        next = (!p.at(Tok::End)).then_some(after);
    } else if !p.at(Tok::End) {
        return Err(p.error());
    }
    Ok(Parsed { statement, params: p.params, height: p.high, next })
}

/// See [`crate::rows`].
pub fn rows<'a>(sql: &'a Bytes, mode: &Mode, most: usize, room: Room<'a>) -> Res<(Vec<Vec<Expr>>, usize)> {
    let mut p = Parser::new(sql, Some(sql), mode, Some(room));
    let mut out = Vec::new();
    loop {
        let row = p.value_row();
        p.found_room()?;
        out.push(row?);
        if !p.eat(Tok::Comma) {
            p.found_room()?;
            return if p.at(Tok::End) { Ok((out, sql.len())) } else { Err(p.error()) };
        }
        if p.tok.start >= most {
            return Ok((out, p.tok.start));
        }
    }
}

impl<'a> Parser<'a> {
    fn new(sql: &'a [u8], shared: Option<&'a Bytes>, mode: &Mode, room: Option<Room<'a>>) -> Parser<'a> {
        let mut lexer = Lexer::new(sql, *mode);
        let tok = lexer.next();
        let mut p = Parser {
            sql,
            shared,
            mode: *mode,
            lexer,
            tok,
            ahead: VecDeque::new(),
            last_end: 0,
            params: 0,
            depth: 0,
            statement_depth: 0,
            high: 0,
            program: None,
            into: None,
            first_piece: 0,
            weight: 0,
            literals: 0,
            room,
            refused: false,
        };
        p.weigh();
        p
    }

    // Tokens.

    fn advance(&mut self) -> Token {
        let next = self.ahead.pop_front().unwrap_or_else(|| self.lexer.next());
        let was = std::mem::replace(&mut self.tok, next);
        self.last_end = was.end;
        self.weigh();
        was
    }

    /// The token that is to be parsed is counted before anything is made of it: it may be all of the text.
    fn weigh(&mut self) {
        self.weight += weight(self.tok);
        let literal = matches!(self.tok.kind, Tok::Decimal | Tok::Float | Tok::String | Tok::NString | Tok::Hex | Tok::Bit);
        if literal && self.piece(self.tok).is_none() {
            self.literals += self.tok.end - self.tok.start;
        }
        if self.weight + self.literals >= STEP {
            self.step();
        }
    }

    /// A string as a part of the text: a long one with nothing in it that means something else.
    fn piece(&self, token: Token) -> Option<Bytes> {
        if token.kind != Tok::String || token.end - token.start < PIECE + 2 {
            return None;
        }
        let shared = self.shared?;
        let text = self.text(token);
        let (quote, inside) = (text[0], &text[1..text.len() - 1]);
        let plain = !inside.iter().any(|b| *b == quote || *b == b'\\' && !self.mode.no_backslash_escapes);
        plain.then(|| shared.slice_ref(inside))
    }

    /// Without room for more the text ends here, and with it whatever is being parsed.
    #[cold]
    fn step(&mut self) {
        let (more, literals) = (std::mem::take(&mut self.weight), std::mem::take(&mut self.literals));
        if self.refused || self.room.as_mut().is_some_and(|room| !room(more, literals)) {
            self.refused = true;
            self.lexer = Lexer::new(&[], self.mode);
            self.ahead.clear();
            self.tok = self.lexer.next();
        }
    }

    fn found_room(&self) -> Res<()> {
        if self.refused { Err(ParseError::new(1041, "HY000", "Out of memory: the statement is too large to be parsed now")) } else { Ok(()) }
    }

    /// The token `n` after the current one, 1 being the next.
    fn peek(&mut self, n: usize) -> Tok {
        while self.ahead.len() < n {
            let token = self.lexer.next();
            self.ahead.push_back(token);
        }
        self.ahead[n - 1].kind
    }

    fn at(&self, kind: Tok) -> bool {
        self.tok.kind == kind
    }

    fn at_kw(&self, kw: Kw) -> bool {
        self.tok.kind == Tok::Kw(kw)
    }

    fn at_any(&self, kws: &[Kw]) -> bool {
        matches!(self.tok.kind, Tok::Kw(kw) if kws.contains(&kw))
    }

    fn eat(&mut self, kind: Tok) -> bool {
        let there = self.at(kind);
        if there {
            self.advance();
        }
        there
    }

    fn eat_kw(&mut self, kw: Kw) -> bool {
        self.eat(Tok::Kw(kw))
    }

    fn expect(&mut self, kind: Tok) -> Res<()> {
        if self.eat(kind) { Ok(()) } else { Err(self.error()) }
    }

    fn expect_kw(&mut self, kw: Kw) -> Res<()> {
        self.expect(Tok::Kw(kw))
    }

    fn expect_kws(&mut self, kws: &[Kw]) -> Res<()> {
        kws.iter().try_for_each(|kw| self.expect_kw(*kw))
    }

    /// Those words, if the first is there; then the others must be.
    fn eat_kws(&mut self, kws: &[Kw]) -> Res<bool> {
        if !self.eat_kw(kws[0]) {
            return Ok(false);
        }
        self.expect_kws(&kws[1..])?;
        Ok(true)
    }

    /// The one of `kws` that is there, passed.
    fn eat_any(&mut self, kws: &[Kw]) -> Option<Kw> {
        match self.tok.kind {
            Tok::Kw(kw) if kws.contains(&kw) => {
                self.advance();
                Some(kw)
            }
            _ => None,
        }
    }

    fn expect_any(&mut self, kws: &[Kw]) -> Res<Kw> {
        self.eat_any(kws).ok_or_else(|| self.error())
    }

    /// `=`, where it may be left out.
    fn eat_eq(&mut self) {
        self.eat(Tok::Eq);
    }

    fn text(&self, token: Token) -> &'a [u8] {
        &self.sql[token.start..token.end]
    }

    // Errors and spans.

    /// A syntax error at the current token.
    fn error(&self) -> ParseError {
        ParseError::syntax(self.sql, self.tok.start)
    }

    fn error_at(&self, at: usize) -> ParseError {
        ParseError::syntax(self.sql, at)
    }

    /// From `start` to the last parsed token.
    fn since(&self, start: usize) -> Span {
        Span::new(start, self.last_end)
    }

    // Depth.

    /// Parses something that can hold itself. Parentheses that leave nothing in the tree nest too (some
    /// write `((a OR b) OR c)…` for hundreds of conditions), so this goes deeper than a tree is high.
    fn nest<T>(&mut self, f: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        self.depth += 1;
        if self.depth > self.mode.max_depth.saturating_mul(4) {
            return Err(self.too_deep());
        }
        let beside = std::mem::take(&mut self.high);
        let made = crate::deeper(|| f(self))?;
        self.high = self.high.max(beside);
        self.depth -= 1;
        Ok(made)
    }

    /// A node was put over what the innermost [`Parser::nest`] has made so far.
    fn grow(&mut self) -> Res<()> {
        self.high += 1;
        if self.high > self.mode.max_depth { Err(self.too_deep()) } else { Ok(()) }
    }

    fn too_deep(&self) -> ParseError {
        ParseError::new(
            1436,
            "HY000",
            format!("Thread stack overrun: the statement nests deeper than {} levels", self.mode.max_depth),
        )
    }

    // Names.

    fn at_ident(&self) -> bool {
        match self.tok.kind {
            Tok::Word | Tok::Quoted => true,
            Tok::Kw(kw) => !kw.is_reserved(),
            _ => false,
        }
    }

    fn ident(&mut self) -> Res<Ident> {
        if self.at_ident() { self.any_word() } else { Err(self.error()) }
    }

    /// The current token as a name, whatever word it is.
    fn any_word(&mut self) -> Res<Ident> {
        let token = self.advance();
        let name = match token.kind {
            Tok::Quoted => unquote(self.text(token), false),
            _ => self.text(token).to_vec(),
        };
        Ok(Ident { name: self.utf8(name)?, span: token.span() })
    }

    fn utf8(&self, bytes: Vec<u8>) -> Res<String> {
        String::from_utf8(bytes).map_err(|e| {
            let bad = e.utf8_error().valid_up_to();
            let hex: String = e.as_bytes()[bad..].iter().take(6).map(|b| format!("\\x{b:02X}")).collect();
            ParseError::new(1300, "HY000", format!("Invalid utf8mb4 character string: '{hex}'"))
        })
    }

    /// A name after a dot. (The lexer gives no keyword right after one.)
    fn after_dot(&mut self) -> Res<Ident> {
        self.expect(Tok::Dot)?;
        self.ident()
    }

    fn object_name(&mut self) -> Res<ObjectName> {
        let name = self.ident()?;
        if self.at(Tok::Dot) {
            return Ok(ObjectName { schema: Some(name), name: self.after_dot()? });
        }
        Ok(ObjectName { schema: None, name })
    }

    fn column_name(&mut self) -> Res<ColumnName> {
        let first = self.ident()?;
        self.column_after(first)
    }

    fn column_after(&mut self, first: Ident) -> Res<ColumnName> {
        if !self.at(Tok::Dot) {
            return Ok(ColumnName { schema: None, table: None, name: first });
        }
        let second = self.after_dot()?;
        if !self.at(Tok::Dot) {
            return Ok(ColumnName { schema: None, table: Some(first), name: second });
        }
        Ok(ColumnName { schema: Some(first), table: Some(second), name: self.after_dot()? })
    }

    /// `(a, b)`, one or more.
    fn idents(&mut self) -> Res<Vec<Ident>> {
        self.in_parens(|p| p.list(Self::ident))
    }

    /// A name, or a string that is one: character sets, collations, engines.
    fn ident_or_text(&mut self) -> Res<Ident> {
        if self.at(Tok::String) {
            let token = self.tok;
            let text = self.string()?;
            return Ok(Ident { name: self.utf8(text)?, span: token.span() });
        }
        self.ident()
    }

    /// `BINARY` is a character set too.
    fn charset_name(&mut self) -> Res<Ident> {
        if self.at_kw(Kw::BINARY) { self.any_word() } else { self.ident_or_text() }
    }

    /// `CHARACTER SET`, `CHAR SET` or `CHARSET`, if it is there.
    fn eat_charset(&mut self) -> Res<bool> {
        if self.eat_kw(Kw::CHARSET) {
            return Ok(true);
        }
        if self.eat_any(&[Kw::CHARACTER, Kw::CHAR]).is_some() {
            self.expect_kw(Kw::SET)?;
            return Ok(true);
        }
        Ok(false)
    }

    // Lists.

    /// One or more, between commas.
    fn list<T>(&mut self, mut item: impl FnMut(&mut Self) -> Res<T>) -> Res<Vec<T>> {
        let mut items = vec![item(self)?];
        while self.eat(Tok::Comma) {
            items.push(item(self)?);
        }
        Ok(items)
    }

    fn in_parens<T>(&mut self, f: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        self.expect(Tok::LParen)?;
        let inside = f(self)?;
        self.expect(Tok::RParen)?;
        Ok(inside)
    }

    // Literals where no expression may be.

    /// One string.
    fn string(&mut self) -> Res<Vec<u8>> {
        if !self.at(Tok::String) {
            return Err(self.error());
        }
        let token = self.advance();
        Ok(unquote(self.text(token), !self.mode.no_backslash_escapes))
    }

    /// Digits, or a hex number as the server also takes for sizes and counts.
    fn number(&mut self) -> Res<u64> {
        let token = self.tok;
        let text = std::str::from_utf8(self.text(token)).unwrap_or_default();
        let n = match token.kind {
            Tok::Int => text.parse().ok(),
            Tok::Hex => text.strip_prefix("0x").and_then(|hex| u64::from_str_radix(hex, 16).ok()),
            _ => None,
        };
        let n = n.ok_or_else(|| self.error())?;
        self.advance();
        Ok(n)
    }

    fn number32(&mut self) -> Res<u32> {
        let start = self.tok.start;
        u32::try_from(self.number()?).map_err(|_| self.error_at(start))
    }

    /// 0 or 1 (any other number is 1, as the server has it).
    fn flag(&mut self) -> Res<bool> {
        Ok(self.number()? != 0)
    }

    /// `DEFAULT` as `None`, or a value.
    fn or_default<T>(&mut self, value: impl FnOnce(&mut Self) -> Res<T>) -> Res<Option<T>> {
        if self.eat_kw(Kw::DEFAULT) { Ok(None) } else { value(self).map(Some) }
    }

    fn if_exists(&mut self) -> Res<bool> {
        self.eat_kws(&[Kw::IF, Kw::EXISTS])
    }

    fn if_not_exists(&mut self) -> Res<bool> {
        self.eat_kws(&[Kw::IF, Kw::NOT, Kw::EXISTS])
    }

    // Statements.

    fn statement(&mut self) -> Res<Statement> {
        let start = self.tok.start;
        let outer = std::mem::replace(&mut self.statement_depth, self.depth);
        let kind = self.statement_kind()?;
        self.statement_depth = outer;
        Ok(Statement { kind, span: self.since(start) })
    }

    #[inline(never)]
    fn statement_kind(&mut self) -> Res<StatementKind> {
        let Tok::Kw(kw) = self.tok.kind else {
            return if self.at(Tok::LParen) { self.query_statement() } else { Err(self.error()) };
        };
        match kw {
            Kw::SELECT | Kw::TABLE | Kw::VALUES => self.query_statement(),
            Kw::WITH => self.with_statement(),
            Kw::INSERT | Kw::REPLACE => self.insert(),
            Kw::UPDATE => self.update(None),
            Kw::DELETE => self.delete(None),
            Kw::LOAD => self.load(),
            Kw::DO => {
                self.advance();
                Ok(StatementKind::Do(self.list(Self::expr)?))
            }
            Kw::CALL => self.call(),
            Kw::HANDLER => self.handler(),
            Kw::CREATE => self.create(),
            Kw::ALTER => self.alter(),
            Kw::DROP => self.drop(),
            Kw::RENAME => self.rename(),
            Kw::TRUNCATE => {
                self.advance();
                self.eat_kw(Kw::TABLE);
                Ok(StatementKind::TruncateTable(self.object_name()?))
            }
            Kw::GRANT => self.grant(),
            Kw::REVOKE => self.revoke(),
            Kw::SET => self.set(),
            Kw::SHOW => self.show(),
            Kw::EXPLAIN | Kw::DESCRIBE | Kw::DESC => self.explain(),
            Kw::ANALYZE | Kw::OPTIMIZE | Kw::CHECK | Kw::REPAIR | Kw::CHECKSUM => self.maintenance(),
            Kw::SIGNAL | Kw::RESIGNAL => self.signal(),
            Kw::GET => self.get_diagnostics(),
            _ => self.session_statement(kw),
        }
    }
}

/// The value of a quoted token: doubled quotes are one and, with `escapes`, backslashes are undone.
pub fn unquote(token: &[u8], escapes: bool) -> Vec<u8> {
    let Some((quote, rest)) = token.split_first() else { return Vec::new() };
    let inside = &rest[..rest.len().saturating_sub(1)];
    let mut out = Vec::with_capacity(inside.len());
    let mut bytes = inside.iter().copied();
    while let Some(b) = bytes.next() {
        if b == *quote {
            bytes.next();
            out.push(b);
        } else if b == b'\\' && escapes {
            match bytes.next().unwrap_or(b'\\') {
                b'0' => out.push(0),
                b'b' => out.push(8),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'Z' => out.push(0x1a),
                // LIKE's own escapes stay whole.
                wild @ (b'%' | b'_') => out.extend([b'\\', wild]),
                other => out.push(other),
            }
        } else {
            out.push(b);
        }
    }
    out
}
