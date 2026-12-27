//! Expressions: one loop over operators by how closely they bind ([`Parser::operand`] is what stands
//! between them), as the manual's "Operator Precedence" has it and the server confirms.

use super::*;

// How closely each binds. A side of an operator is parsed at the level it may hold.
const OR: u8 = 1;
const XOR: u8 = 2;
const AND: u8 = 3;
/// `NOT x`, a prefix.
const NOT: u8 = 4;
/// `IS TRUE`, which can't be chained.
const TRUTH: u8 = 5;
/// `=`, `<`…, `IS NULL`: from left to right.
const COMPARE: u8 = 6;
/// `IN`, `LIKE`, `BETWEEN`…: their left side is no predicate itself.
const PREDICATE: u8 = 7;
const BIT_OR: u8 = 8;
const BIT_AND: u8 = 9;
const SHIFT: u8 = 10;
const ADD: u8 = 11;
const MULTIPLY: u8 = 12;
const BIT_XOR: u8 = 13;
/// `||` under PIPES_AS_CONCAT.
const CONCAT: u8 = 14;
/// What `-`, `~`, `!` and `BINARY` stand before.
const UNARY: u8 = 15;
const COLLATE: u8 = 16;

/// What a pair of parentheses holds.
pub enum Paren {
    Query(Query),
    /// One or more.
    Exprs(Vec<Expr>),
}

impl Parser<'_> {
    pub fn expr(&mut self) -> Res<Expr> {
        // A literal alone, as nearly all of a long VALUES or IN are, has nothing to climb for.
        let literal = matches!(self.tok.kind, Tok::Int | Tok::Decimal | Tok::Float | Tok::String | Tok::Kw(Kw::NULL));
        if literal && matches!(self.peek(1), Tok::Comma | Tok::RParen) {
            let span = self.tok.span();
            self.high = self.high.max(1);
            return Ok(Expr { kind: ExprKind::Literal(self.literal()?), span });
        }
        self.expr_at(OR, None)
    }

    /// Operators that bind no closer than `|`: what BETWEEN, IN… have on their left.
    pub fn bit_expr(&mut self) -> Res<Expr> {
        self.expr_at(BIT_OR, None)
    }

    /// What LIKE has on its right: an operand, or several with `||` as CONCAT.
    pub fn pattern(&mut self) -> Res<Expr> {
        self.expr_at(CONCAT, None)
    }

    /// An operand, with its COLLATE.
    pub fn simple_expr(&mut self) -> Res<Expr> {
        self.expr_at(UNARY, None)
    }

    pub fn exprs(&mut self) -> Res<Vec<Expr>> {
        self.list(Self::expr)
    }

    /// An expression of operators that bind at least as closely as `min`. `first` is its first
    /// operand, if it was parsed already.
    fn expr_at(&mut self, min: u8, first: Option<Expr>) -> Res<Expr> {
        // What was made of it before is under these operators.
        let under = if first.is_some() { self.high } else { 0 };
        self.nest(|p| {
            p.high = under;
            p.operators(min, first)
        })
    }

    fn operators(&mut self, min: u8, first: Option<Expr>) -> Res<Expr> {
        let start = first.as_ref().map_or(self.tok.start, |e| e.span.start as usize);
        let (mut left, mut max) = match first {
            Some(expr) => (expr, COLLATE),
            None => self.operand(min)?,
        };
        while let Some(level) = self.operator()? {
            // Over `max`, it would take a part of `left` that is closed: `a IN (1) + 1`.
            if level < min || level > max {
                break;
            }
            let kind = self.apply(level, left)?;
            // Three or more were a list on one side already, which is no higher for it.
            if !matches!(&kind, ExprKind::And(parts) | ExprKind::Or(parts) if parts.len() > 2) {
                self.grow()?;
            }
            left = Expr { kind, span: self.since(start) };
            max = match level {
                // An interval ends its sum: `d + INTERVAL 1 DAY * 2` is `(d + INTERVAL 1 DAY) * 2`.
                ADD if matches!(left.kind, ExprKind::DateAdd { .. }) => BIT_XOR,
                TRUTH => AND,
                PREDICATE => COMPARE,
                _ => level,
            };
        }
        Ok(left)
    }

    /// How closely the operator that is there binds.
    fn operator(&mut self) -> Res<Option<u8>> {
        Ok(Some(match self.tok.kind {
            Tok::PipePipe if self.mode.pipes_as_concat => CONCAT,
            Tok::PipePipe | Tok::Kw(Kw::OR) => OR,
            Tok::Kw(Kw::XOR) => XOR,
            Tok::AmpAmp | Tok::Kw(Kw::AND) => AND,
            Tok::Kw(Kw::IS) => {
                let null = Tok::Kw(Kw::NULL);
                let is_null = self.peek(1) == null || self.peek(1) == Tok::Kw(Kw::NOT) && self.peek(2) == null;
                if is_null { COMPARE } else { TRUTH }
            }
            Tok::Eq | Tok::NullSafeEq | Tok::Ne | Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge => COMPARE,
            Tok::Kw(Kw::NOT) => PREDICATE,
            Tok::Kw(Kw::IN | Kw::LIKE | Kw::BETWEEN | Kw::REGEXP | Kw::RLIKE | Kw::SOUNDS | Kw::MEMBER) => {
                PREDICATE
            }
            Tok::Pipe => BIT_OR,
            Tok::Amp => BIT_AND,
            Tok::Shl | Tok::Shr => SHIFT,
            Tok::Plus | Tok::Minus => ADD,
            Tok::Star | Tok::Slash | Tok::Percent | Tok::Kw(Kw::DIV | Kw::MOD) => MULTIPLY,
            Tok::Caret => BIT_XOR,
            Tok::Kw(Kw::COLLATE) => COLLATE,
            _ => return Ok(None),
        }))
    }

    /// The operator that is there, and what it has on its right.
    #[inline(never)]
    fn apply(&mut self, level: u8, left: Expr) -> Res<ExprKind> {
        match level {
            OR | AND => {
                self.advance();
                let right = self.expr_at(level + 1, None)?;
                Ok(if level == OR { or(left, right) } else { and(left, right) })
            }
            TRUTH => self.is_truth(left),
            COMPARE => self.comparison(left),
            PREDICATE => self.predicate(left),
            ADD => self.add(left),
            CONCAT => {
                self.advance();
                let right = self.expr_at(level + 1, None)?;
                Ok(call("concat", vec![left, right]))
            }
            COLLATE => {
                self.advance();
                Ok(ExprKind::Collate { expr: Box::new(left), collation: self.charset_name()? })
            }
            _ => {
                let op = match self.advance().kind {
                    Tok::Kw(Kw::XOR) => BinaryOp::Xor,
                    Tok::Pipe => BinaryOp::BitOr,
                    Tok::Amp => BinaryOp::BitAnd,
                    Tok::Shl => BinaryOp::Shl,
                    Tok::Shr => BinaryOp::Shr,
                    Tok::Star => BinaryOp::Mul,
                    Tok::Slash => BinaryOp::Div,
                    Tok::Kw(Kw::DIV) => BinaryOp::IntDiv,
                    Tok::Caret => BinaryOp::BitXor,
                    _ => BinaryOp::Mod,
                };
                let right = self.expr_at(level + 1, None)?;
                Ok(binary(op, left, right))
            }
        }
    }

    fn is_truth(&mut self, left: Expr) -> Res<ExprKind> {
        self.advance();
        let not = self.eat_kw(Kw::NOT);
        let value = match self.expect_any(&[Kw::TRUE, Kw::FALSE, Kw::UNKNOWN])? {
            Kw::TRUE => Some(true),
            Kw::FALSE => Some(false),
            _ => None,
        };
        Ok(ExprKind::IsTruth { expr: Box::new(left), value, not })
    }

    fn comparison(&mut self, left: Expr) -> Res<ExprKind> {
        let left = Box::new(left);
        let token = self.advance();
        let op = match token.kind {
            Tok::Kw(_) => {
                let not = self.eat_kw(Kw::NOT);
                self.expect_kw(Kw::NULL)?;
                return Ok(ExprKind::IsNull { expr: left, not });
            }
            Tok::Eq => BinaryOp::Eq,
            Tok::NullSafeEq => BinaryOp::NullSafeEq,
            Tok::Ne => BinaryOp::Ne,
            Tok::Lt => BinaryOp::Lt,
            Tok::Le => BinaryOp::Le,
            Tok::Gt => BinaryOp::Gt,
            _ => BinaryOp::Ge,
        };
        if self.at_any(&[Kw::ALL, Kw::ANY, Kw::SOME]) && self.peek(1) == Tok::LParen {
            if op == BinaryOp::NullSafeEq {
                return Err(self.error_at(token.start));
            }
            let all = self.at_kw(Kw::ALL);
            self.advance();
            return Ok(ExprKind::Quantified { op, all, left, query: Box::new(self.subquery()?) });
        }
        let right = Box::new(self.expr_at(PREDICATE, None)?);
        Ok(ExprKind::Binary { op, left, right })
    }

    fn predicate(&mut self, left: Expr) -> Res<ExprKind> {
        let not = self.eat_kw(Kw::NOT);
        let expr = Box::new(left);
        let words: &[Kw] = if not {
            &[Kw::IN, Kw::LIKE, Kw::BETWEEN, Kw::REGEXP, Kw::RLIKE]
        } else {
            &[Kw::IN, Kw::LIKE, Kw::BETWEEN, Kw::REGEXP, Kw::RLIKE, Kw::SOUNDS, Kw::MEMBER]
        };
        let start = expr.span.start as usize;
        Ok(match self.expect_any(words)? {
            Kw::IN => {
                self.expect(Tok::LParen)?;
                match self.paren()? {
                    Paren::Query(query) => ExprKind::InQuery { expr, query: Box::new(query), not },
                    Paren::Exprs(list) => ExprKind::InList { expr, list, not },
                }
            }
            Kw::LIKE => {
                let pattern = Box::new(self.pattern()?);
                let escape = if self.eat_kw(Kw::ESCAPE) { Some(Box::new(self.pattern()?)) } else { None };
                ExprKind::Like { expr, pattern, escape, not }
            }
            Kw::BETWEEN => {
                let low = Box::new(self.bit_expr()?);
                self.expect_kw(Kw::AND)?;
                let high = Box::new(self.expr_at(PREDICATE, None)?);
                ExprKind::Between { expr, low, high, not }
            }
            Kw::SOUNDS => {
                self.expect_kw(Kw::LIKE)?;
                let right = self.bit_expr()?;
                let sound = |e: Expr| Expr { span: e.span, kind: call("soundex", vec![e]) };
                binary(BinaryOp::Eq, sound(*expr), sound(right))
            }
            Kw::MEMBER => {
                self.eat_kw(Kw::OF);
                let array = Box::new(self.in_parens(Self::simple_expr)?);
                ExprKind::MemberOf { value: expr, array }
            }
            _ => {
                let pattern = self.bit_expr()?;
                let matches = call("regexp_like", vec![*expr, pattern]);
                if not {
                    self.grow()?;
                    ExprKind::Not(Box::new(Expr { kind: matches, span: self.since(start) }))
                } else {
                    matches
                }
            }
        })
    }

    /// `+` and `-`, whose right side may be an interval.
    fn add(&mut self, left: Expr) -> Res<ExprKind> {
        let subtract = self.advance().kind == Tok::Minus;
        let right = if self.at_kw(Kw::INTERVAL) {
            match self.interval()? {
                Interval::Amount(amount, unit) => {
                    return Ok(ExprKind::DateAdd { date: Box::new(left), amount: Box::new(amount), unit, subtract });
                }
                Interval::Function(expr) => self.expr_at(MULTIPLY, Some(expr))?,
            }
        } else {
            self.expr_at(MULTIPLY, None)?
        };
        Ok(binary(if subtract { BinaryOp::Sub } else { BinaryOp::Add }, left, right))
    }

    /// `INTERVAL n unit`, or a call of the function `INTERVAL(n, a, b)`.
    fn interval(&mut self) -> Res<Interval> {
        let start = self.advance().start;
        let amount = if self.eat(Tok::LParen) {
            let first = match self.paren()? {
                Paren::Query(query) => ExprKind::Subquery(Box::new(query)),
                Paren::Exprs(mut args) if args.len() == 1 => args.remove(0).kind,
                Paren::Exprs(args) => {
                    let kind = call("interval", args);
                    return Ok(Interval::Function(Expr { kind, span: self.since(start) }));
                }
            };
            let first = Expr { kind: first, span: self.since(start) };
            self.expr_at(OR, Some(first))?
        } else {
            self.expr()?
        };
        Ok(Interval::Amount(amount, self.interval_unit()?))
    }

    /// What stands between operators, and how close an operator may bind to its right.
    #[inline(never)]
    fn operand(&mut self, min: u8) -> Res<(Expr, u8)> {
        let start = self.tok.start;
        let mut max = COLLATE;
        let kind = match self.tok.kind {
            Tok::Kw(Kw::NOT) if !self.mode.high_not_precedence => {
                if min > NOT {
                    return Err(self.error());
                }
                self.advance();
                max = AND;
                ExprKind::Not(Box::new(self.expr_at(NOT, None)?))
            }
            Tok::Bang | Tok::Kw(Kw::NOT) => {
                self.advance();
                ExprKind::Not(Box::new(self.simple_expr()?))
            }
            Tok::Minus | Tok::Tilde => {
                let op = if self.advance().kind == Tok::Minus { UnaryOp::Neg } else { UnaryOp::BitNot };
                ExprKind::Unary { op, expr: Box::new(self.simple_expr()?) }
            }
            // It changes nothing, not even the column's name.
            Tok::Plus => {
                self.advance();
                return Ok((self.simple_expr()?, max));
            }
            Tok::Kw(Kw::BINARY) => {
                self.advance();
                let expr = Box::new(self.simple_expr()?);
                ExprKind::Cast { expr, ty: CastType::Binary(None), array: false, at_zone: None }
            }
            Tok::Kw(Kw::INTERVAL) => match self.interval()? {
                Interval::Function(expr) => return Ok((expr, max)),
                Interval::Amount(amount, unit) => {
                    self.expect(Tok::Plus)?;
                    // It takes all it can, and is an operand like any other then.
                    let date = Box::new(self.expr_at(NOT, None)?);
                    ExprKind::DateAdd { date, amount: Box::new(amount), unit, subtract: false }
                }
            },
            Tok::LBrace => {
                let expr = self.odbc()?;
                match expr.kind {
                    ExprKind::Literal(Literal::Temporal { .. }) => expr.kind,
                    _ => return Ok((expr, max)),
                }
            }
            Tok::LParen => {
                self.advance();
                match self.paren()? {
                    Paren::Query(query) => ExprKind::Subquery(Box::new(query)),
                    Paren::Exprs(mut list) if list.len() == 1 => return Ok((list.remove(0), max)),
                    Paren::Exprs(list) => ExprKind::Row(list),
                }
            }
            _ => self.primary()?,
        };
        self.grow()?;
        Ok((Expr { kind, span: self.since(start) }, max))
    }

    /// What is in the parentheses whose `(` was just parsed, and their `)`. A query in parentheses of
    /// its own may be the whole of it, the first part of a longer query, or an expression's operand:
    /// what follows it tells.
    pub fn paren(&mut self) -> Res<Paren> {
        self.nest(|p| {
            let start = p.tok.start;
            if p.at_query() {
                let query = p.query()?;
                p.expect(Tok::RParen)?;
                return Ok(Paren::Query(query));
            }
            let mut first = None;
            if p.eat(Tok::LParen) {
                let kind = match p.paren()? {
                    Paren::Query(query) if p.at_query_tail() => {
                        let query = p.query_after(query)?;
                        p.expect(Tok::RParen)?;
                        return Ok(Paren::Query(query));
                    }
                    Paren::Query(query) if p.eat(Tok::RParen) => return Ok(Paren::Query(query)),
                    Paren::Query(query) => ExprKind::Subquery(Box::new(query)),
                    Paren::Exprs(mut list) if list.len() == 1 => list.remove(0).kind,
                    Paren::Exprs(list) => ExprKind::Row(list),
                };
                first = Some(Expr { kind, span: p.since(start) });
            }
            let first = match first {
                None => p.expr()?,
                first => p.expr_at(OR, first)?,
            };
            let mut list = vec![first];
            while p.eat(Tok::Comma) {
                list.push(p.expr()?);
            }
            p.expect(Tok::RParen)?;
            Ok(Paren::Exprs(list))
        })
    }

    /// `(query)`, where nothing else may be.
    pub fn subquery(&mut self) -> Res<Query> {
        self.expect(Tok::LParen)?;
        if !self.at_query() && !self.at(Tok::LParen) {
            return Err(self.error());
        }
        let query = self.query()?;
        self.expect(Tok::RParen)?;
        Ok(query)
    }

    /// Literals, names, calls and the rest.
    fn primary(&mut self) -> Res<ExprKind> {
        match self.tok.kind {
            Tok::Param => {
                if self.program.is_some() {
                    return Err(self.error());
                }
                self.advance();
                self.params += 1;
                Ok(ExprKind::Param(self.params - 1))
            }
            Tok::UserVar => {
                let name = self.user_var()?;
                if self.eat(Tok::Assign) {
                    return Ok(ExprKind::AssignUserVar { name, value: Box::new(self.expr()?) });
                }
                Ok(ExprKind::UserVar(name))
            }
            Tok::SystemVar => self.system_var(),
            Tok::Func | Tok::Kw(_) => self.word(),
            Tok::Word | Tok::Quoted => self.name(),
            _ => self.literal().map(ExprKind::Literal),
        }
    }

    /// A literal without a sign; TRUE, FALSE and NULL are.
    #[inline(never)]
    pub fn literal(&mut self) -> Res<Literal> {
        let token = self.tok;
        let text = std::str::from_utf8(self.text(token)).unwrap_or_default();
        Ok(match token.kind {
            Tok::Int => {
                self.advance();
                match text.parse() {
                    Ok(n) => Literal::Int(n),
                    Err(_) => Literal::Decimal(text.to_owned()),
                }
            }
            Tok::Decimal => {
                self.advance();
                Literal::Decimal(text.to_owned())
            }
            Tok::Float => {
                self.advance();
                if !text.parse::<f64>().is_ok_and(f64::is_finite) {
                    let message = format!("Illegal double '{text}' value found during parsing");
                    return Err(ParseError::new(1367, "22007", message));
                }
                Literal::Float(text.to_owned())
            }
            Tok::String => Literal::String { value: self.strings()?, charset: None },
            Tok::NString => {
                self.advance();
                let mut value = unquote(&self.text(token)[1..], !self.mode.no_backslash_escapes);
                let first = value.len();
                while self.at(Tok::String) {
                    value.extend(self.string()?);
                }
                self.first_piece = first;
                let name = "utf8mb3".to_owned();
                Literal::String { value: value.into(), charset: Some(Ident { name, span: Span::new(token.start, token.start + 1) }) }
            }
            Tok::Hex | Tok::Bit => self.binary_literal(None),
            Tok::Introducer(name) => {
                self.advance();
                let charset = Some(Ident { name: name.to_owned(), span: token.span() });
                match self.tok.kind {
                    Tok::String => Literal::String { value: self.strings()?, charset },
                    Tok::Hex | Tok::Bit => self.binary_literal(charset),
                    _ => return Err(self.error()),
                }
            }
            Tok::Kw(Kw::NULL) => {
                self.advance();
                Literal::Null
            }
            Tok::Kw(kw @ (Kw::TRUE | Kw::FALSE)) => {
                self.advance();
                Literal::Bool(kw == Kw::TRUE)
            }
            Tok::Kw(kw @ (Kw::DATE | Kw::TIME | Kw::TIMESTAMP)) if self.peek(1) == Tok::String => {
                self.advance();
                let kind = match kw {
                    Kw::DATE => TemporalKind::Date,
                    Kw::TIME => TemporalKind::Time,
                    _ => TemporalKind::Timestamp,
                };
                Literal::Temporal { kind, value: self.string()? }
            }
            _ => return Err(self.error()),
        })
    }

    /// Neighbouring strings, as one.
    fn strings(&mut self) -> Res<Bytes> {
        let piece = self.piece(self.tok);
        if let Some(piece) = piece.filter(|_| self.peek(1) != Tok::String) {
            self.advance();
            self.first_piece = piece.len();
            return Ok(piece);
        }
        let mut value = self.string()?;
        let first = value.len();
        while self.at(Tok::String) {
            value.extend(self.string()?);
        }
        self.first_piece = first;
        Ok(value.into())
    }

    fn binary_literal(&mut self, charset: Option<Ident>) -> Literal {
        let token = self.advance();
        let text = self.text(token);
        // `0x41`, `x'41'`
        let digits = &text[2..text.len() - (text[1] == b'\'') as usize];
        let digit = |b: &u8| (*b as char).to_digit(16).unwrap_or(0) as u8;
        if token.kind == Tok::Hex {
            let (odd, pairs) = digits.split_at(digits.len() % 2);
            let value = odd.iter().map(digit).chain(pairs.chunks(2).map(|p| digit(&p[0]) << 4 | digit(&p[1])));
            return Literal::Hex { value: value.collect::<Vec<u8>>().into(), charset };
        }
        let (odd, bytes) = digits.split_at(digits.len() % 8);
        let byte = |bits: &[u8]| bits.iter().fold(0, |n, b| n << 1 | digit(b));
        let first = (!odd.is_empty()).then(|| byte(odd));
        let value = first.into_iter().chain(bytes.chunks(8).map(byte)).collect::<Vec<u8>>().into();
        Literal::Bit { value, bits: digits.len() as u32, charset }
    }

    /// The name of the `@name` that is there.
    pub fn user_var(&mut self) -> Res<Ident> {
        if !self.at(Tok::UserVar) {
            return Err(self.error());
        }
        let token = self.advance();
        let text = &self.text(token)[1..];
        let name = match text.first() {
            Some(b'\'' | b'"' | b'`') => unquote(text, text[0] != b'`' && !self.mode.no_backslash_escapes),
            _ => text.to_vec(),
        };
        Ok(Ident { name: self.utf8(name)?, span: token.span() })
    }

    fn system_var(&mut self) -> Res<ExprKind> {
        self.advance();
        let mut scope = None;
        if let Tok::Kw(kw @ (Kw::GLOBAL | Kw::SESSION | Kw::LOCAL)) = self.tok.kind {
            self.advance();
            scope = Some(if kw == Kw::GLOBAL { Scope::Global } else { Scope::Session });
        }
        let name = if scope.is_some() { self.after_dot()? } else { self.ident()? };
        if self.at(Tok::Dot) {
            return Ok(ExprKind::SystemVar { scope, base: Some(name), name: self.after_dot()? });
        }
        Ok(ExprKind::SystemVar { scope, base: None, name })
    }

    /// ODBC's `{d '2020-01-01'}`, `{fn now()}`; any other word is passed over.
    fn odbc(&mut self) -> Res<Expr> {
        self.advance();
        let word = self.ident()?;
        let expr = self.expr()?;
        self.expect(Tok::RBrace)?;
        let kind = match word.name.to_ascii_lowercase().as_str() {
            "d" => Some(TemporalKind::Date),
            "t" => Some(TemporalKind::Time),
            "ts" => Some(TemporalKind::Timestamp),
            _ => None,
        };
        let span = expr.span;
        let kind = match (kind, expr.kind) {
            (Some(kind), ExprKind::Literal(Literal::String { value, charset: None })) => {
                ExprKind::Literal(Literal::Temporal { kind, value: value.into() })
            }
            (_, other) => other,
        };
        Ok(Expr { kind, span })
    }

    /// A column, or a function that is no keyword.
    pub fn name(&mut self) -> Res<ExprKind> {
        if self.peek(1) == Tok::LParen {
            return self.named_function();
        }
        let start = self.tok.start;
        let first = self.ident()?;
        if self.at(Tok::Dot) && self.peek(2) == Tok::LParen {
            let name = ObjectName { schema: Some(first), name: self.after_dot()? };
            return Ok(ExprKind::Func { name, args: self.args(0, usize::MAX)? });
        }
        let column = ExprKind::Column(self.column_after(first)?);
        let arrow = self.tok.kind;
        if !matches!(arrow, Tok::Arrow | Tok::ArrowArrow) {
            return Ok(column);
        }
        let column = Expr { kind: column, span: self.since(start) };
        self.advance();
        let path = self.tok.start;
        let value = self.string()?;
        let path = Expr { kind: ExprKind::Literal(Literal::String { value: value.into(), charset: None }), span: self.since(path) };
        let extract = call("json_extract", vec![column, path]);
        self.grow()?;
        if arrow == Tok::Arrow {
            return Ok(extract);
        }
        self.grow()?;
        Ok(call("json_unquote", vec![Expr { kind: extract, span: self.since(start) }]))
    }
}

enum Interval {
    Amount(Expr, IntervalUnit),
    Function(Expr),
}

pub fn binary(op: BinaryOp, left: Expr, right: Expr) -> ExprKind {
    ExprKind::Binary { op, left: Box::new(left), right: Box::new(right) }
}

/// A call of a built-in function.
pub fn call(name: &str, args: Vec<Expr>) -> ExprKind {
    let span = args.first().map_or(Span::default(), |a| a.span);
    let name = Ident { name: name.to_owned(), span };
    ExprKind::Func { name: ObjectName { schema: None, name }, args }
}

fn and(left: Expr, right: Expr) -> ExprKind {
    let part = |e: Expr| match e.kind {
        ExprKind::And(parts) => parts,
        kind => vec![Expr { kind, span: e.span }],
    };
    let mut parts = part(left);
    parts.extend(part(right));
    ExprKind::And(parts)
}

fn or(left: Expr, right: Expr) -> ExprKind {
    let part = |e: Expr| match e.kind {
        ExprKind::Or(parts) => parts,
        kind => vec![Expr { kind, span: e.span }],
    };
    let mut parts = part(left);
    parts.extend(part(right));
    ExprKind::Or(parts)
}
