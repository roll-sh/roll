//! Enough of SQL's expressions to write test cases in: read, bound and evaluated through the
//! crate's public API as the engine does it.

use mysql_types::func::{self, Arg, Call, Volatility};
use mysql_types::temporal::{parse_datetime, parse_time};
use mysql_types::{Charset, Coercibility, Collation, Decimal, Env, Error, Kind, Result, Type, Value};

pub enum Expr {
    /// A constant, and its text as the server prints it.
    Const(Arg, String),
    /// A table's column `c` and what it holds.
    Column(Value, Type),
    Call(Call, Vec<Expr>),
}

impl Expr {
    pub fn ty(&self) -> &Type {
        match self {
            Expr::Const(a, _) => &a.ty,
            Expr::Column(_, t) => t,
            Expr::Call(c, _) => &c.ty,
        }
    }

    pub fn nullable(&self) -> bool {
        match self {
            Expr::Const(a, _) => a.nullable,
            Expr::Column(..) => true,
            Expr::Call(c, _) => c.nullable,
        }
    }

    pub fn eval(&self, env: &mut Env) -> Result<Value> {
        let (c, args) = match self {
            Expr::Const(a, _) => return Ok(a.value.clone().unwrap_or_default()),
            Expr::Column(v, _) => return Ok(v.clone()),
            Expr::Call(c, args) => (c, args),
        };
        // The branches a CASE doesn't take aren't evaluated: the engine's part.
        let truth = |e: &Expr, v: &Value, env: &mut Env| mysql_types::cast::to_bool(v, e.ty(), env).map(|b| b == Some(true));
        let mut v: Vec<Value> = Vec::with_capacity(args.len());
        match c.name() {
            "if" => {
                v = vec![args[0].eval(env)?, Value::Null, Value::Null];
                let i = if truth(&args[0], &v[0], &mut env.clone())? { 1 } else { 2 };
                v[i] = args[i].eval(env)?;
            }
            "case" => {
                v.resize(args.len(), Value::Null);
                let mut i = 0;
                while i + 1 < args.len() {
                    v[i] = args[i].eval(env)?;
                    if truth(&args[i], &v[i], &mut env.clone())? {
                        v[i + 1] = args[i + 1].eval(env)?;
                        break;
                    }
                    i += 2;
                }
                if i + 1 == args.len() {
                    v[i] = args[i].eval(env)?;
                }
            }
            "coalesce" | "ifnull" => {
                for a in args {
                    let x = if v.iter().any(|x| !x.is_null()) { Value::Null } else { a.eval(env)? };
                    v.push(x);
                }
            }
            "and" | "or" => {
                for a in args {
                    let x = a.eval(env)?;
                    let stop = mysql_types::cast::to_bool(&x, a.ty(), &mut env.clone())? == Some(c.name() == "or");
                    v.push(x);
                    if stop {
                        return Ok(Value::Int((c.name() == "or") as i64));
                    }
                }
            }
            _ => for a in args {
                v.push(a.eval(env)?);
            },
        }
        c.eval(&v, env)
    }

    /// What a function that takes this one learns of it.
    fn arg(&self, env: &Env) -> Arg {
        match self {
            Expr::Const(a, _) => a.clone(),
            Expr::Column(_, t) => Arg::column(t.clone(), true),
            Expr::Call(c, _) => {
                let mut scratch = env.clone();
                let value = if self.constant() { self.eval(&mut scratch).ok() } else { None };
                c.as_arg(value)
            }
        }
    }

    fn constant(&self) -> bool {
        match self {
            Expr::Const(..) => true,
            Expr::Column(..) => false,
            Expr::Call(c, a) => c.volatility() == Volatility::Immutable && a.iter().all(Expr::constant),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Num(String),
    Text(Vec<u8>),
    Bits(Vec<u8>),
    Sym(&'static str),
}

const SYMS: [&str; 25] = ["->>", "<=>", "->", "<=", ">=", "<>", "!=", "<<", ">>", "+", "-", "*", "/", "%", "(", ")", ",", "=", "<", ">", "&", "|", "^", "~", "."];

fn lex(s: &str) -> Vec<(Tok, usize)> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let at = i;
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let tok = if b[i] == b'\'' {
            let mut t = Vec::new();
            i += 1;
            while b[i] != b'\'' || b.get(i + 1) == Some(&b'\'') {
                if b[i] == b'\\' {
                    i += 1;
                    match b[i] {
                        b'n' => t.push(b'\n'),
                        b't' => t.push(b'\t'),
                        b'0' => t.push(0),
                        c => t.push(c),
                    }
                } else {
                    t.push(b[i]);
                    i += (b[i] == b'\'') as usize;
                }
                i += 1;
            }
            i += 1;
            Tok::Text(t)
        } else if matches!(b[i], b'x' | b'b') && b.get(i + 1) == Some(&b'\'') {
            let end = i + 2 + s[i + 2..].find('\'').unwrap();
            let (digits, base) = (&s[i + 2..end], if b[i] == b'x' { 16 } else { 2 });
            let per = if base == 16 { 2 } else { 8 };
            let digits = format!("{}{digits}", "0".repeat((per - digits.len() % per) % per));
            i = end + 1;
            Tok::Bits((0..digits.len()).step_by(per).map(|k| u8::from_str_radix(&digits[k..k + per], base).unwrap()).collect())
        } else if b[i].is_ascii_digit() || b[i] == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                i += 1;
            }
            if i < b.len() && b[i] == b'e' {
                i += 2;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            Tok::Num(s[at..i].into())
        } else if b[i].is_ascii_alphabetic() || b[i] == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            Tok::Word(s[at..i].to_ascii_lowercase())
        } else {
            let sym = SYMS.iter().find(|y| s[i..].starts_with(**y)).unwrap_or_else(|| panic!("{s}: {i}"));
            i += sym.len();
            Tok::Sym(sym)
        };
        out.push((tok, at));
    }
    out
}

struct Parser<'a> {
    toks: Vec<(Tok, usize)>,
    at: usize,
    env: &'a Env,
    source: &'a str,
    column: Option<(Value, Type)>,
}

pub fn parse(s: &str, env: &Env) -> Result<Expr> {
    parse_over(s, None, env)
}

/// [`parse`], where `c` is a column that holds a value.
pub fn parse_over(s: &str, column: Option<(Value, Type)>, env: &Env) -> Result<Expr> {
    let mut p = Parser { toks: lex(s), at: 0, env, source: s, column };
    let e = p.expr(0)?;
    assert_eq!(p.at, p.toks.len(), "{s}: not read to its end");
    Ok(e)
}

fn text_literal(b: Vec<u8>, c: Collation) -> Expr {
    let n = c.charset().chars(&b) as u32;
    let text = format!("'{}'", c.charset().decode_lossy(&b));
    Expr::Const(Arg::constant(Value::bytes(b), Type::varchar(n, c)), text)
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at).map(|t| &t.0)
    }

    fn sym(&mut self, s: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Sym(x)) if *x == s);
        self.at += hit as usize;
        hit
    }

    fn word(&mut self, w: &str) -> bool {
        let hit = matches!(self.peek(), Some(Tok::Word(x)) if x == w);
        self.at += hit as usize;
        hit
    }

    fn need(&mut self, s: &str) {
        assert!(self.sym(s) || self.word(s), "expected {s} at {:?}", self.peek());
    }

    fn name(&mut self) -> String {
        match self.toks.get(self.at) {
            Some((Tok::Word(w), _)) => {
                self.at += 1;
                w.clone()
            }
            t => panic!("expected a name at {t:?}"),
        }
    }

    fn call(&self, name: &str, args: Vec<Expr>) -> Result<Expr> {
        let bound = args.iter().map(|a| a.arg(self.env)).collect();
        let mut call = func::resolve(name, bound, self.env)?;
        call.text = format!("{name}({})", args.iter().map(|a| self.shown(a)).collect::<Vec<_>>().join(","));
        Ok(Expr::Call(call, args))
    }

    fn named(&self, name: &str) -> Expr {
        text_literal(name.to_ascii_uppercase().into_bytes(), Collation::DEFAULT)
    }

    fn expr(&mut self, min: u8) -> Result<Expr> {
        let mut left = if min <= 4 && self.word("not") {
            let e = self.expr(4)?;
            self.call("not", vec![e])?
        } else {
            self.unary()?
        };
        loop {
            let from = self.at;
            let negated = self.word("not");
            let Some(t) = self.peek().cloned() else { return Ok(left) };
            let (op, power) = match &t {
                Tok::Word(w) => match w.as_str() {
                    "or" => ("or", 1),
                    "xor" => ("xor", 2),
                    "and" => ("and", 3),
                    "between" => ("between", 5),
                    "is" => ("is", 6),
                    "in" => ("in", 6),
                    "like" => ("like", 6),
                    "regexp" => ("regexp", 6),
                    "member" => ("member of", 6),
                    "div" => ("div", 11),
                    "mod" => ("%", 11),
                    "collate" => ("collate", 14),
                    _ => return Ok(left),
                },
                Tok::Sym(s) => match *s {
                    "=" | "<=>" | "<" | "<=" | ">" | ">=" | "<>" => (*s, 6),
                    "!=" => ("<>", 6),
                    "|" => ("|", 7),
                    "&" => ("&", 8),
                    "<<" | ">>" => (*s, 9),
                    "+" | "-" => (*s, 10),
                    "*" | "/" | "%" => (*s, 11),
                    "^" => ("^", 12),
                    _ => return Ok(left),
                },
                _ => return Ok(left),
            };
            if power < min || power == min && min != 0 && !matches!(op, "between") {
                self.at = from;
                return Ok(left);
            }
            self.at += 1;
            left = match op {
                "between" => {
                    let lo = self.expr(6)?;
                    self.need("and");
                    let hi = self.expr(6)?;
                    self.call("between", vec![left, lo, hi])?
                }
                "is" => {
                    let not = self.word("not");
                    let what = self.name();
                    let e = self.call(if what == "null" && not { "is not null" } else { match what.as_str() { "null" => "is null", "true" => "is true", _ => "is false" } }, vec![left])?;
                    if not && what != "null" { self.call("not", vec![e])? } else { e }
                }
                "in" => {
                    self.need("(");
                    let mut args = vec![left];
                    args.extend(self.list()?);
                    self.call("in", args)?
                }
                "like" => {
                    let p = self.expr(6)?;
                    let mut args = vec![left, p];
                    if self.word("escape") {
                        args.push(self.unary()?);
                    }
                    self.call("like", args)?
                }
                "member of" => {
                    self.need("of");
                    self.need("(");
                    let l = self.list()?;
                    self.call("member of", [left].into_iter().chain(l).collect())?
                }
                "collate" => {
                    let c = Collation::by_name(&self.name())?;
                    self.collate(left, c)?
                }
                "+" | "-" if self.word("interval") => {
                    let (n, u) = self.interval()?;
                    self.call(if op == "+" { "date_add" } else { "date_sub" }, vec![left, n, u])?
                }
                _ => {
                    let r = self.expr(power)?;
                    let (a, b) = (self.shown(&left), self.shown(&r));
                    let mut e = self.call(op, vec![left, r])?;
                    if let Expr::Call(c, _) = &mut e {
                        c.text = format!("({a} {} {b})", if op == "div" { "DIV" } else { op });
                    }
                    e
                }
            };
            if negated {
                left = self.call("not", vec![left])?;
            }
        }
    }

    fn collate(&self, e: Expr, c: Collation) -> Result<Expr> {
        let had = e.ty().clone();
        let a = func::collate(e.arg(self.env), c, self.env)?;
        Ok(match e {
            Expr::Const(k, t) if had.is_string() => Expr::Const(Arg { value: k.value, ..a }, t),
            Expr::Call(mut call, args) if had.is_string() => {
                call.ty = a.ty;
                call.coercibility = a.coercibility;
                Expr::Call(call, args)
            }
            Expr::Column(v, _) if had.is_string() => Expr::Column(v, a.ty),
            e => {
                let mut call = func::cast_to(e.arg(self.env), a.ty, self.env)?;
                call.coercibility = Coercibility::Explicit;
                Expr::Call(call, vec![e])
            }
        })
    }

    /// An expression as errors show it.
    fn shown(&self, e: &Expr) -> String {
        match e {
            Expr::Const(_, t) => t.clone(),
            Expr::Column(..) => "`t`.`t`.`c`".into(),
            Expr::Call(c, _) => c.text.clone(),
        }
    }

    fn interval(&mut self) -> Result<(Expr, Expr)> {
        let n = self.expr(6)?;
        let u = self.name();
        Ok((n, self.named(&u)))
    }

    /// Arguments up to the closing parenthesis.
    fn list(&mut self) -> Result<Vec<Expr>> {
        let mut args = Vec::new();
        if self.sym(")") {
            return Ok(args);
        }
        loop {
            args.push(self.expr(0)?);
            if !self.sym(",") {
                self.need(")");
                return Ok(args);
            }
        }
    }

    fn unary(&mut self) -> Result<Expr> {
        if self.sym("-") {
            // A number's sign is part of it.
            if let Some(Tok::Num(n)) = self.peek().cloned() {
                self.at += 1;
                return Ok(number(&n, true));
            }
            let e = self.unary()?;
            let text = format!("-({})", self.shown(&e));
            let mut e = self.call("neg", vec![e])?;
            if let Expr::Call(c, _) = &mut e {
                c.text = text;
            }
            return Ok(e);
        }
        if self.sym("~") {
            let e = self.unary()?;
            return self.call("~", vec![e]);
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Expr> {
        let t = self.toks[self.at].0.clone();
        self.at += 1;
        match t {
            Tok::Num(n) => Ok(number(&n, false)),
            Tok::Text(b) => Ok(text_literal(b, self.env.collation)),
            Tok::Bits(b) => {
                // b'…' and x'…' differ in their text alone, which the lexer has dropped.
                let hex = self.source.as_bytes()[self.toks[self.at - 1].1] == b'x';
                let text = format!("0x{}", b.iter().map(|x| format!("{x:02X}")).collect::<String>());
                Ok(Expr::Const(Arg { coercibility: Coercibility::Literal, ..Arg::constant(Value::bytes(b.clone()), Type::bits_literal(b.len() as u32, hex)) }, text))
            }
            Tok::Sym("(") => {
                let e = self.expr(0)?;
                self.need(")");
                Ok(e)
            }
            Tok::Word(w) => self.named_thing(w),
            t => panic!("unexpected {t:?}"),
        }
    }

    fn named_thing(&mut self, w: String) -> Result<Expr> {
        if let (true, Some(Tok::Text(b) | Tok::Bits(b))) = (w.starts_with('_') || matches!(w.as_str(), "date" | "time" | "timestamp"), self.peek().cloned()) {
            self.at += 1;
            if let Some(cs) = w.strip_prefix('_') {
                return Ok(text_literal(b, Collation::default_of(Charset::by_name(cs)?)));
            }
            return temporal_literal(&w, &b);
        }
        match w.as_str() {
            "c" if self.column.is_some() => {
                let (v, t) = self.column.clone().unwrap();
                return Ok(Expr::Column(v, t));
            }
            "null" => return Ok(Expr::Const(Arg::constant(Value::Null, Type::new(Kind::Null)), "NULL".into())),
            "true" | "false" => return Ok(Expr::Const(Arg::constant(Value::Int((w == "true") as i64), Type { length: 1, ..Type::new(Kind::BigInt) }), w)),
            "case" => {
                let subject = if self.peek() == Some(&Tok::Word("when".into())) { None } else { Some(self.at) };
                let mut args = Vec::new();
                if subject.is_some() {
                    self.expr(0)?;
                }
                while self.word("when") {
                    let cond = self.expr(0)?;
                    args.push(match subject {
                        None => cond,
                        Some(at) => {
                            let here = std::mem::replace(&mut self.at, at);
                            let x = self.expr(0)?;
                            self.at = here;
                            self.call("=", vec![x, cond])?
                        }
                    });
                    self.need("then");
                    args.push(self.expr(0)?);
                }
                if self.word("else") {
                    args.push(self.expr(0)?);
                }
                self.need("end");
                return self.call("case", args);
            }
            _ => {}
        }
        self.need("(");
        let name = w.as_str();
        match name {
            "cast" => {
                let e = self.expr(0)?;
                self.need("as");
                let from = self.toks[self.at].1;
                let ty = self.cast_type()?;
                let until = self.toks[self.at].1;
                self.need(")");
                let mut call = func::cast_to(e.arg(self.env), ty, self.env)?;
                call.text = format!("cast({} as {})", self.shown(&e), &self.source[from..until]);
                Ok(Expr::Call(call, vec![e]))
            }
            "convert" => {
                let e = self.expr(0)?;
                self.need("using");
                let cs = Charset::by_name(&self.name())?;
                self.need(")");
                Ok(Expr::Call(func::using(e.arg(self.env), cs, self.env)?, vec![e]))
            }
            "date_add" | "adddate" | "date_sub" | "subdate" => {
                let d = self.expr(0)?;
                self.need(",");
                if !self.word("interval") {
                    let n = self.expr(0)?;
                    self.need(")");
                    return self.call(name, vec![d, n]);
                }
                let (n, u) = self.interval()?;
                self.need(")");
                self.call(name, vec![d, n, u])
            }
            "timestampadd" | "timestampdiff" | "get_format" => {
                let u = self.name();
                self.need(",");
                let mut args = vec![self.named(&u)];
                args.extend(self.list()?);
                self.call(name, args)
            }
            "extract" => {
                let u = self.name();
                self.need("from");
                let e = self.expr(0)?;
                self.need(")");
                self.call(name, vec![self.named(&u), e])
            }
            "trim" => {
                let f = if self.word("leading") { "ltrim" } else if self.word("trailing") { "rtrim" } else {
                    self.word("both");
                    "trim"
                };
                let mut args = vec![self.expr(0)?];
                if self.word("from") {
                    args.insert(0, self.expr(0)?);
                }
                self.need(")");
                self.call(f, args)
            }
            _ => {
                let args = self.list()?;
                self.call(name, args)
            }
        }
    }

    fn cast_type(&mut self) -> Result<Type> {
        let w = self.name();
        let mut n = Vec::new();
        if self.sym("(") {
            loop {
                match self.toks[self.at].0.clone() {
                    Tok::Num(x) => n.push(x.parse::<u32>().unwrap()),
                    t => panic!("{t:?}"),
                }
                self.at += 1;
                if !self.sym(",") {
                    self.need(")");
                    break;
                }
            }
        }
        let at = |i: usize| n.get(i).copied();
        Ok(match w.as_str() {
            "signed" => Type::int(Kind::BigInt, false),
            "unsigned" => Type::int(Kind::BigInt, true),
            "decimal" => Type::decimal(at(0).unwrap_or(10), at(1).unwrap_or(0) as u8),
            "double" => Type::double(),
            "float" => Type::new(Kind::Float),
            "char" => Type::varchar(at(0).unwrap_or(u32::MAX), self.env.collation),
            "binary" => match at(0) {
                Some(n) => Type::string(Kind::Char, n, Collation::BINARY),
                None => Type::varchar(u32::MAX, Collation::BINARY),
            },
            "date" => Type::new(Kind::Date),
            "datetime" => Type::temporal(Kind::DateTime, at(0).unwrap_or(0) as u8),
            "time" => Type::temporal(Kind::Time, at(0).unwrap_or(0) as u8),
            "year" => Type::new(Kind::Year),
            "json" => Type { collation: Collation::UTF8MB4_BIN, ..Type::new(Kind::Json) },
            _ => return Err(Error::unsupported(w)),
        })
    }
}

/// A column's type as CREATE TABLE has it.
pub fn column_type(s: &str) -> Result<Type> {
    let (name, rest) = s.split_at(s.find(['(', ' ']).unwrap_or(s.len()));
    let inside = rest.strip_prefix('(').map(|r| &r[..r.find(')').unwrap()]);
    let n: Vec<u32> = inside.map(|r| r.split(',').filter_map(|x| x.parse().ok()).collect()).unwrap_or_default();
    let unsigned = s.ends_with(" unsigned");
    let text = if s.ends_with("latin1") { Collation::by_name("latin1_swedish_ci")? } else { Collation::DEFAULT };
    let members = || inside.unwrap().split(',').map(|m| m.trim_matches('\'').as_bytes().to_vec()).collect();
    let first = n.first().copied().unwrap_or(0);
    Ok(match name {
        "tinyint" => Type::int(Kind::TinyInt, unsigned),
        "int" => Type::int(Kind::Int, unsigned),
        "bigint" => Type::int(Kind::BigInt, unsigned),
        "decimal" => Type { unsigned, ..Type::decimal(n[0], n[1] as u8) },
        "float" => Type::new(Kind::Float),
        "double" if n.is_empty() => Type::double(),
        "double" => Type { length: n[0], scale: n[1] as u8, ..Type::double() },
        "bit" => Type { length: first, ..Type::new(Kind::Bit) },
        "year" => Type::new(Kind::Year),
        "text" => Type::string(Kind::Text, 65_535, text),
        "date" => Type::new(Kind::Date),
        "datetime" => Type::temporal(Kind::DateTime, first as u8),
        "timestamp" => Type::temporal(Kind::Timestamp, first as u8),
        "time" => Type::temporal(Kind::Time, first as u8),
        "char" => Type::string(Kind::Char, first, text),
        "varchar" => Type::varchar(first, text),
        "binary" => Type::string(Kind::Char, first, Collation::BINARY),
        "varbinary" => Type::varchar(first, Collation::BINARY),
        "tinytext" => Type::string(Kind::TinyText, 255, text),
        "enum" => Type::members(Kind::Enum, members(), text),
        "set" => Type::members(Kind::Set, members(), text),
        "json" => Type::new(Kind::Json),
        _ => panic!("{s}"),
    })
}

fn number(s: &str, neg: bool) -> Expr {
    let text = if neg { format!("-{s}") } else { s.to_string() };
    let shown = if neg { format!("-({s})") } else { s.to_string() };
    if s.contains('e') {
        return Expr::Const(Arg::constant(Value::Real(text.parse().unwrap()), Type { length: s.len() as u32, ..Type::double() }), shown);
    }
    if !s.contains('.') {
        let length = text.len() as u32 + !neg as u32;
        if let Ok(n) = text.parse::<i64>() {
            return Expr::Const(Arg::constant(Value::Int(n), Type { length, ..Type::new(Kind::BigInt) }), shown);
        }
        if let Ok(n) = text.parse::<u64>() {
            return Expr::Const(Arg::constant(Value::UInt(n), Type { length: length - 1, ..Type::int(Kind::BigInt, true) }), shown);
        }
    }
    let d = Decimal::parse(text.as_bytes()).unwrap().0;
    Expr::Const(Arg::constant(Value::Decimal(d), Type::decimal(d.int_digits().max(1) + d.scale() as u32, d.scale())), shown)
}

fn temporal_literal(kind: &str, b: &[u8]) -> Result<Expr> {
    let bad = || Error::new(1525, format!("Incorrect {} value: '{}'", if kind == "timestamp" { "DATETIME".into() } else { kind.to_uppercase() }, String::from_utf8_lossy(b)));
    let (v, t) = match kind {
        "time" => {
            let p = parse_time(b).ok_or_else(bad)?;
            (Value::Time(p.value), Type::temporal(Kind::Time, p.fsp))
        }
        _ => {
            let p = parse_datetime(b).filter(|p| p.value.is_real()).ok_or_else(bad)?;
            (Value::DateTime(p.value), if kind == "date" { Type::new(Kind::Date) } else { Type::temporal(Kind::DateTime, p.fsp) })
        }
    };
    Ok(Expr::Const(Arg::constant(v, t), format!("{}'{}'", kind.to_uppercase(), String::from_utf8_lossy(b))))
}
