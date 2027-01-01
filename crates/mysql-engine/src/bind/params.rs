//! What a parameter is. MySQL gives each one a type when the statement is prepared, from what stands beside it, and
//! makes what a client sends one of that type: a text that is a number is calculated with exactly beside an integer or a
//! DECIMAL, and as a double beside a double. (PHP sends every number as a text.) All of this is as 8.4.13 answers.
//!
//! A parameter is *open* until somebody says what it is, and so is what is made of open ones alone: `? + ?`, `-?`,
//! `COALESCE(?, ?)`. Whoever binds operands together ([`Binder::operands`]) binds those first that have a type, and
//! settles the others by it. What nobody settles has a default: a text by itself, a double in arithmetic.
//!
//! Only a number's type changes the value. Beside a text, a date, a year, bits or JSON it is what was sent, which those
//! read as they read a literal; so is one that is assigned to a column as it is.
//!
//! What is sent beside a DATE and is none is NULL to a query: `d BETWEEN '' AND '2024-02-29'` finds nothing. But one value
//! there that has a time too (or is the number 0) makes a DATETIME of what MySQL took for a DATE, and it prepares the statement
//! anew, with every value as what it is. Then a text that is no date comes before all days, `d BETWEEN '' AND '2024-02-29 12:00'`
//! finds what is up to then, and a 5 is a number ([`Binder::anew`]). (`d = ''` is an error then. Here it finds nothing. And
//! '2024-02-30' as the lower end finds nothing there where an index is asked, and is before all days without one: here always.)
//!
//! **Not the same**: a statement that runs again with another type is prepared anew by MySQL, and stays so. After a double
//! it calculates with doubles whatever is sent later. Here each run is by itself.

use super::*;
use mysql_parser::ast::{AggregateFunc, CastType, IntervalUnit};
use mysql_types::{Decimal, Kind, cast};

/// How the operands that have a type say what the others are.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum By {
    /// The first of them.
    First,
    /// The type they have together.
    Together,
    /// The same, but beside a DECIMAL a text that was sent and is no number stays one where nothing is made of it: IF and CASE hand it on to the client.
    Choice,
}

/// Where a parameter stands that has to be a date.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Sits {
    /// Beside nothing that it is compared with: whoever takes it says what is wrong with it.
    #[default]
    Free,
    /// It is compared with one other: a day that its month hasn't got lies after the last one.
    One,
    /// In a list or between two: that is no date there.
    Several,
    /// In COALESCE, CASE, NULLIF and their like, in a strict change: whichever row needs it finds out what is wrong with it.
    Among,
}

pub(super) fn whole(unsigned: bool) -> Type {
    Type { length: 21, ..Type::int(Kind::BigInt, unsigned) }
}

pub(super) fn exact() -> Type {
    Type::decimal(65, 30)
}

pub(super) fn double() -> Type {
    Type::double()
}

/// The type of a parameter beside something of this type.
fn beside(ty: &Type, text: Type) -> Type {
    match ty.kind {
        Kind::Year | Kind::Bit | Kind::Json | Kind::Date => ty.clone(),
        Kind::Time => Type::temporal(Kind::Time, 6),
        Kind::DateTime | Kind::Timestamp => Type::temporal(ty.kind, 6),
        Kind::Decimal => exact(),
        Kind::Float | Kind::Double => double(),
        _ if ty.is_integer() && !ty.literal_bits => whole(ty.unsigned),
        _ => text,
    }
}

/// The value that was sent as one of a number's type, and what it isn't if it says none.
fn number(v: &Value, ty: &Type, want: &Type, env: &mut Env) -> Result<(Value, Type, Option<&'static str>), Error> {
    let is_text = ty.is_string() && !ty.literal_bits;
    let (text, name) = match want.kind {
        Kind::Double => (is_text.then(|| cast::to_text(v, ty, env)), "DOUBLE"),
        Kind::Decimal => (is_text.then(|| cast::to_text(v, ty, env)), "DECIMAL"),
        _ => (is_text.then(|| cast::to_text(v, ty, env)), "INTEGER"),
    };
    let as_exact = |d: Decimal| -> Value {
        let most = Decimal::max(65, 30);
        // (With the digits it has: what shows more of them pads it.)
        let d = if d.scale() > 30 { d.round(30).unwrap_or(if d.is_negative() { -most } else { most }) } else { d };
        Value::Decimal(if d.abs() > most { if d.is_negative() { -most } else { most } } else { d })
    };
    let Some(text) = text else {
        // A double stays one, and a date what it is.
        return Ok(match (v, want.kind) {
            (Value::Null, _) => (Value::Null, want.clone(), None),
            (Value::Real(_), _) => (v.clone(), double(), None),
            (Value::Int(_) | Value::UInt(_) | Value::Decimal(_), Kind::Double) => (Value::Real(cast::to_f64(v, ty, env)?), double(), None),
            (Value::Int(_) | Value::UInt(_), Kind::Decimal) | (Value::Decimal(_), _) => (as_exact(cast::to_decimal(v, ty, env)?), exact(), None),
            (Value::Int(n), _) if want.unsigned && *n >= 0 => (Value::UInt(*n as u64), want.clone(), None),
            (Value::Int(_), _) => (v.clone(), whole(false), None),
            (Value::UInt(_), _) => (v.clone(), whole(true), None),
            _ => (v.clone(), ty.clone(), None),
        });
    };
    let s = text.trim_ascii();
    if want.kind == Kind::Double {
        let (r, all) = cast::parse_real(s);
        return Ok((Value::Real(r), double(), (!all && !s.is_empty()).then_some(name)));
    }
    let (d, read, clamped) = Decimal::parse_clamped(s).unwrap_or((Decimal::ZERO, 0, false));
    let wrong = (read < s.len() || read == 0).then_some(name);
    if want.kind == Kind::Decimal {
        return Ok((as_exact(if clamped { Decimal::max(65, 0) } else { d }), exact(), wrong));
    }
    // One below 0 is a DECIMAL there, and so is what no integer holds.
    let integer = |d: &Decimal| d.to_i128().filter(|n| if want.unsigned { u64::try_from(*n).is_ok() } else { i64::try_from(*n).is_ok() });
    let of = |n: i128| if want.unsigned { Value::UInt(n as u64) } else { Value::Int(n as i64) };
    if wrong.is_some() {
        let whole = d.truncate(0).ok().and_then(|d| integer(&d)).unwrap_or(0);
        return Ok((of(whole), want.clone(), wrong));
    }
    let digits = s.strip_prefix(b"+").or(s.strip_prefix(b"-")).unwrap_or(s).iter().all(u8::is_ascii_digit);
    Ok(match integer(&d).filter(|n| digits && *n >= 0) {
        Some(n) => (of(n), want.clone(), None),
        None => (as_exact(if clamped { Decimal::max(65, 0) } else { d }), exact(), None),
    })
}

/// A date, a time or bits that were sent and are none, in a strict change: whichever row gets to it ends that. (What is no
/// number, or no year, ends it at once, on an empty table too.)
fn refused(message: String, ty: Type) -> Expr {
    typing::of(ExprKind::Refused(message.into()), ty, false)
}

impl Binder<'_> {
    fn text_type(&self) -> Type {
        Type::varchar(if self.settings.executes == PREPARE { 0 } else { 16_383 }, self.types.env.collation)
    }

    /// What MySQL says at prepare that each parameter is.
    fn says(&mut self, n: u32, ty: &Type) {
        let ty = if ty.kind == Kind::Timestamp { Type::temporal(Kind::DateTime, ty.scale) } else { ty.clone() };
        self.described.insert(n, ty);
    }

    /// Parameter `n`, now that its type is known. A new table's column isn't of the value that was sent, but of the type that a
    /// parameter has which takes such a value, and may be NULL.
    pub(super) fn parameter(&mut self, at: ast::Span, n: u32, want: &Type, sits: Sits) -> Bound<Expr> {
        let mut e = self.sent(at, n, want, sits)?;
        if e.ty.kind == Kind::Double {
            // (It has room for as long a text as a calculated one: `cast::real_width`.)
            e.ty.length = 23;
        }
        if !self.makes_columns {
            return Ok(e);
        }
        let ty = match e.ty.kind {
            _ if want.is_temporal() => want.clone(),
            _ if e.ty.is_integer() => whole(e.ty.unsigned && !matches!(self.params.get(n as usize), Some((Value::Int(_), _)))),
            Kind::Decimal => exact(),
            _ if e.ty.is_string() || e.ty.kind == Kind::Null => self.text_type(),
            _ => e.ty.clone(),
        };
        Ok(Expr { ty, nullable: true, ..e })
    }

    fn sent(&mut self, at: ast::Span, n: u32, want: &Type, sits: Sits) -> Bound<Expr> {
        self.says(n, want);
        let Some((v, ty)) = self.params.get(n as usize) else {
            if self.settings.executes == PREPARE {
                return Ok(typing::constant(Value::Null, want.clone()));
            }
            return Err(query::unbound(self.settings.executes).into());
        };
        let sent = || typing::constant(v.clone(), ty.clone());
        if v.is_null() && want.is_string() {
            return Ok(typing::constant(Value::Null, Type::varchar(0, self.types.env.collation)));
        }
        if want.has_date() && sits != Sits::Free {
            return self.day(at, sent(), want, sits);
        }
        if want.kind == Kind::Time && sits != Sits::Free {
            return self.time(at, sent());
        }
        if matches!(want.kind, Kind::Year | Kind::Bit) && sits != Sits::Free {
            return self.counted(at, sent(), want, sits);
        }
        if !matches!(want.kind, Kind::BigInt | Kind::Decimal | Kind::Double) {
            return Ok(sent());
        }
        let mut env = self.types.env.clone();
        env.warnings.clear();
        let (made, made_ty, wrong) = number(v, ty, want, &mut env)?;
        if let Some(what) = wrong {
            let message = format!("Truncated incorrect {what} value: '{}'", String::from_utf8_lossy(&cast::to_text(v, ty, &env)));
            if self.types.env.writing && self.types.env.mode.strict {
                // An error only where a row gets to it: `COALESCE(m, ?)` doesn't while `m` has a value. (One that is compared in
                // there ends the change at once.)
                return if self.skipped && matches!(sits, Sits::Free | Sits::Among) { Ok(self.types.cast(sent(), want.clone())?) } else { Err(Error::new(1292, message).into()) };
            }
            self.note_sent(at, 1292, message);
        }
        // Compared, a date is the number it is. (A double beside a column too: `literals` sees to that.)
        if !matches!(sits, Sits::Free | Sits::Among) && want.kind != Kind::Double && !matches!(made, Value::Real(_)) && let Some((made, ty)) = self.types.exactly(&made, &made_ty, want, false) {
            return Ok(typing::constant(made, ty));
        }
        Ok(typing::constant(made, made_ty))
    }

    /// A parameter that is compared with a year or bits: a whole number, and beside a year itself in a change, 1 and not
    /// 2001. (A query of 8.4.13 finds 2001 for it by an index, and nothing without one. Here it finds that.)
    fn counted(&mut self, at: ast::Span, sent: Expr, want: &Type, sits: Sits) -> Bound<Expr> {
        let ExprKind::Const(v) = &sent.kind else { return Ok(sent) };
        if v.is_null() || sent.ty.is_temporal() || sent.ty.literal_bits || sent.ty.is_string() && sent.ty.is_binary() {
            return Ok(sent);
        }
        let mut env = self.types.env.clone();
        env.writing = false;
        env.warnings.clear();
        let text = cast::to_text(v, &sent.ty, &env);
        let digits = text.trim_ascii();
        let digits = digits.strip_prefix(b"-").or(digits.strip_prefix(b"+")).unwrap_or(digits);
        // (To a query a fraction is one, and lies between two years.)
        if want.kind == Kind::Year && !self.types.env.writing && sent.ty.is_string() && let (r, true) = cast::parse_real(&text) && r.fract() != 0.0 {
            return Ok(typing::constant(Value::Real(r), Type::new(Kind::Double)));
        }
        if sent.ty.is_string() && (digits.is_empty() || !digits.iter().all(u8::is_ascii_digit)) {
            let message = format!("Truncated incorrect INTEGER value: '{}'", String::from_utf8_lossy(&text));
            if self.types.env.writing && self.types.env.mode.strict {
                if want.kind == Kind::Bit && sits == Sits::One || sits == Sits::Among {
                    return Ok(refused(message, whole(true)));
                }
                return Err(Error::new(1292, message).into());
            }
            self.note_sent(at, 1292, message);
        }
        if want.kind == Kind::Bit || !self.types.env.writing || sits == Sits::Among {
            return Ok(sent);
        }
        let n = cast::to_f64(v, &sent.ty, &mut env)?;
        // (One below 0 is no year whatever is made of it.)
        Ok(if n < 0.0 { sent } else { typing::constant(Value::UInt(n.min(65_535.0) as u64), Type::new(Kind::Year)) })
    }

    /// A parameter that is compared with a date.
    fn day(&mut self, at: ast::Span, sent: Expr, want: &Type, sits: Sits) -> Bound<Expr> {
        let ExprKind::Const(v) = &sent.kind else { return Ok(sent) };
        let number = matches!(v, Value::Int(_) | Value::UInt(_) | Value::Real(_) | Value::Decimal(_));
        let is_date = want.kind == Kind::Date;
        if !number && !sent.ty.is_string() || v.is_null() {
            self.timed |= is_date && matches!(sent.ty.kind, Kind::DateTime | Kind::Timestamp);
            return Ok(sent);
        }
        let mut env = self.types.env.clone();
        env.writing = false;
        env.warnings.clear();
        // (The zero date is one, and as a number it's before all days.)
        if number && cast::to_f64(v, &sent.ty, &mut env)? == 0.0 {
            self.timed |= is_date;
            return Ok(sent);
        }
        let text = cast::to_text(v, &sent.ty, &env);
        let zero = text.trim_ascii().starts_with(b"0000");
        if let Ok(d) = cast::to_datetime_checked(v, &sent.ty, Kind::DateTime, true, &mut env) {
            self.timed |= is_date && match number {
                true => cast::to_f64(v, &sent.ty, &mut env)? > 99_999_999.0,
                false => text.trim_ascii().iter().any(|c| matches!(c, b' ' | b'T')),
            };
            // A number that says one is one, also in a list with others.
            let is_day = is_date && (d.hour, d.minute, d.second, d.micros) == (0, 0, 0, 0);
            return Ok(match number && !zero && d.month > 0 {
                true => typing::constant(Value::DateTime(d), if is_day { Type::new(Kind::Date) } else { Type::temporal(Kind::DateTime, 0) }),
                false => sent,
            });
        }
        if zero {
            return Ok(sent);
        }
        // `2024-02-30` as the number it is: it has a place among the days.
        let digits: Vec<u8> = match text.split(|c| *c == b'-').collect::<Vec<_>>()[..] {
            [y, m, d] if y.len() == 4 && m.len() == 2 && d.len() == 2 => [y, m, d].concat(),
            _ => text.to_vec(),
        };
        if let (Sits::One, Some(n)) = (sits, std::str::from_utf8(&digits).ok().and_then(|s| s.parse::<i64>().ok())) {
            let e = typing::constant(Value::Int(n), typing::int_type(digits.len() as u32));
            if self.types.is_after_a_day(&e) {
                // (Only a parameter has one beside a TIMESTAMP too: the end of the last day.)
                if want.kind == Kind::Timestamp && let Some(mut d) = u64::try_from(n).ok().and_then(mysql_types::temporal::datetime_of_number) {
                    while d.day > 1 && !d.is_real() {
                        d.day -= 1;
                    }
                    (d.hour, d.minute, d.second, d.micros) = (23, 59, 59, 999_999);
                    return Ok(typing::constant(Value::DateTime(d), Type::temporal(Kind::DateTime, 6)));
                }
                return Ok(e);
            }
        }
        let message = format!("Incorrect datetime value: '{}'", String::from_utf8_lossy(&text));
        self.unfit |= is_date;
        if self.types.env.writing && self.types.env.mode.strict {
            return Ok(if self.anew && is_date && number { sent } else { refused(message, Type::temporal(Kind::DateTime, 0)) });
        }
        self.note_sent(at, 1292, message);
        Ok(match self.anew && is_date {
            true if number => sent,
            true => typing::constant(Value::DateTime(mysql_types::DateTime::ZERO), Type::new(Kind::Date)),
            false => typing::constant(Value::Null, Type::temporal(Kind::DateTime, 0)),
        })
    }

    /// A parameter that is compared with a time: of a date its own. What is none is NULL, of a text that begins with one
    /// a query takes that, and a change takes neither. (8.4.13 finds nothing for `=` with such a number, in a change too.)
    fn time(&mut self, at: ast::Span, sent: Expr) -> Bound<Expr> {
        let ExprKind::Const(v) = &sent.kind else { return Ok(sent) };
        let mut env = self.types.env.clone();
        env.writing = false;
        env.warnings.clear();
        let ty = Type::temporal(Kind::Time, 6);
        if matches!(v, Value::DateTime(_) | Value::Timestamp(_)) {
            return Ok(typing::constant(cast::cast(v, &sent.ty, &ty, &mut env)?, ty));
        }
        let text = match v {
            Value::Bytes(b) if sent.ty.is_string() && !sent.ty.literal_bits => Some(b),
            Value::Int(_) | Value::UInt(_) | Value::Real(_) | Value::Decimal(_) => None,
            _ => return Ok(sent),
        };
        let made = cast::to_time(v, &sent.ty, &mut env)?.filter(|_| text.is_none_or(|b| !b.is_empty()));
        if made.is_some() && env.warnings.count == 0 {
            return Ok(sent);
        }
        let made = made.filter(|_| text.is_some());
        let changes = self.types.env.writing && self.types.env.mode.strict;
        let message = format!("Truncated incorrect time value: '{}'", String::from_utf8_lossy(&cast::to_text(v, &sent.ty, &env)));
        if changes {
            return Ok(refused(message, ty));
        }
        self.note_sent(at, 1292, message);
        Ok(typing::constant(made.map_or(Value::Null, Value::Time), ty))
    }

    /// What is still open gets this type.
    fn settle(&mut self, e: &ast::Expr, ty: Type, sits: Sits) -> Bound<Expr> {
        (self.wanted, self.sits) = (Some(ty), sits);
        let bound = self.half(e);
        (self.wanted, self.sits) = (None, Sits::Free);
        bound
    }

    /// A value: one column. A row is only good for comparisons.
    pub(super) fn expr(&mut self, e: &ast::Expr) -> Bound<Expr> {
        match self.half(e) {
            Err(Fail::Open(ty)) => self.settle(e, *ty, Sits::Free),
            bound => bound,
        }
    }

    /// [`Binder::expr`] where something of type `want` belongs, if `e` has no type by itself.
    pub(super) fn expr_as(&mut self, e: &ast::Expr, want: &Type) -> Bound<Expr> {
        match self.half(e) {
            Err(Fail::Open(_)) => { let ty = beside(want, self.text_type()); self.settle(e, ty, Sits::Free) }
            bound => bound,
        }
    }

    /// [`Binder::expr_as`], but what is calculated is calculated with the parameters as they were sent.
    pub(super) fn expr_as_sent(&mut self, e: &ast::Expr, want: &Type) -> Bound<Expr> {
        self.as_sent = true;
        let bound = self.expr_as(e, want);
        self.as_sent = false;
        bound
    }

    /// IF and CASE, one in another too, hand on a text that was sent.
    pub(super) fn hands_on_text(&self, e: &ast::Expr) -> bool {
        use ast::ExprKind as A;
        crate::walk::deeper(|| match &e.kind {
            A::Param(n) => self.params.get(*n as usize).is_some_and(|(v, ty)| matches!(v, Value::Bytes(_)) && ty.is_string() && !ty.literal_bits),
            A::Case { whens, otherwise, .. } => whens.iter().any(|(_, r)| self.hands_on_text(r)) || otherwise.iter().any(|e| self.hands_on_text(e)),
            A::Func { args, .. } if expr::is_choice(e) => args.iter().skip(1).any(|e| self.hands_on_text(e)),
            _ => false,
        })
    }

    /// It compares two parameters, and a number was sent for one: MySQL took both for texts and prepares the statement anew, by what was sent.
    pub(super) fn is_prepared_anew(&self, e: &ast::Expr) -> bool {
        use ast::{BinaryOp::*, ExprKind as A};
        let sent = |e: &ast::Expr| if let A::Param(n) = e.kind { self.params.get(n as usize) } else { None };
        crate::walk::any(e, &mut |e| match &e.kind {
            A::Binary { op: Eq | NullSafeEq | Ne | Lt | Le | Gt | Ge, left, right } => matches!((sent(left), sent(right)), (Some(a), Some(b)) if a.1.is_numeric() || b.1.is_numeric()),
            _ => false,
        })
    }

    /// A condition.
    pub(super) fn truth(&mut self, e: &ast::Expr) -> Bound<Expr> {
        let e = self.expr_as(e, &whole(false))?;
        Ok(self.types.as_position(e)?)
    }

    /// Operands of one operation, in their order. Open itself when all of them are: `default` then.
    pub(super) fn open_operands(&mut self, list: &[&ast::Expr], wanted: Option<Type>, default: Type, by: By) -> Bound<Vec<Expr>> {
        let sits = std::mem::take(&mut self.sits);
        if let Some(ty) = wanted {
            let calculates = self.as_sent || ty.is_string() && default.is_numeric();
            return list.iter().map(|e| {
                let ty = if calculates { self.sent_as(e, default.is_numeric()) } else { None }.unwrap_or_else(|| ty.clone());
                self.settle(e, ty, sits)
            }).collect();
        }
        let mut out = Vec::with_capacity(list.len());
        for e in list {
            out.push(match self.half(e) {
                Ok(x) => Some(x),
                Err(Fail::Open(_)) => None,
                Err(e) => return Err(e),
            });
        }
        if out.iter().all(Option::is_some) {
            return Ok(out.into_iter().flatten().collect());
        }
        let ty = {
            let mut known = out.iter().flatten().map(|x| &x.ty);
            let text = self.text_type();
            match by {
                _ if out.iter().all(Option::is_none) => return Err(Fail::Open(Box::new(default))),
                By::First => beside(known.next().expect("one has a type"), text),
                By::Together | By::Choice => beside(&mysql_types::compare::unify(known, self.types.env.collation).expect("one has a type"), text),
            }
        };
        out.into_iter().zip(list).map(|(x, e)| match x {
            Some(x) => Ok(x),
            None => {
                let handed_on = if by == By::Choice && self.hands_out && ty.kind == Kind::Decimal && self.is_no_number(e) { Some(self.text_type()) } else { None };
                self.settle(e, handed_on.unwrap_or_else(|| ty.clone()), sits)
            }
        }).collect()
    }

    /// What a parameter is where what was sent decides: that, but a text that is calculated with is a double. (What COALESCE or IF hands on stays a
    /// text, and makes one of the quotient beside it: `COALESCE(1 / 3, '5.5')` is '0.3333'.)
    fn sent_as(&self, e: &ast::Expr, calculates: bool) -> Option<Type> {
        let ast::ExprKind::Param(n) = e.kind else { return None };
        let (v, ty) = self.params.get(n as usize)?;
        match v {
            Value::Int(_) => Some(whole(false)),
            Value::UInt(_) => Some(whole(true)),
            Value::Decimal(_) => Some(exact()),
            Value::Real(_) => Some(double()),
            Value::Bytes(_) if ty.is_string() && !ty.literal_bits => Some(if calculates { double() } else { self.text_type() }),
            _ => None,
        }
    }

    /// Whether a text was sent for it that no number can be made of.
    fn is_no_number(&self, e: &ast::Expr) -> bool {
        let ast::ExprKind::Param(n) = e.kind else { return false };
        let Some((Value::Bytes(text), ty)) = self.params.get(n as usize) else { return false };
        let text = text.trim_ascii();
        ty.is_string() && !ty.literal_bits && Decimal::parse_clamped(text).is_none_or(|(_, read, _)| read < text.len() || read == 0)
    }

    /// The same where the operation has a type of its own: nothing outside can say what they are.
    pub(super) fn operands(&mut self, list: &[&ast::Expr], default: Type, by: By) -> Bound<Vec<Expr>> {
        match self.open_operands(list, None, default, by) {
            Err(Fail::Open(ty)) => self.open_operands(list, Some(*ty), Type::new(Kind::Null), by),
            bound => bound,
        }
    }

    pub(super) fn pair(&mut self, a: &ast::Expr, b: &ast::Expr) -> Bound<(Expr, Expr)> {
        let text = self.text_type();
        let mut both = self.operands(&[a, b], text, By::First)?;
        let b = both.pop().expect("two");
        Ok((both.pop().expect("two"), b))
    }

    /// A function's arguments, each open one as that function takes it.
    pub(super) fn arguments(&mut self, name: &str, list: &[ast::Expr], wanted: Option<Type>) -> Bound<Vec<Expr>> {
        if !self.has_params {
            return match list {
                [c, rest @ ..] if name == "if" => {
                    let mut all = vec![self.keeping(false, |s| { s.stands = Stands::Part; s.expr(c) })?];
                    all.append(&mut self.exprs(rest)?);
                    Ok(all)
                }
                _ => self.exprs(list),
            };
        }
        let all: Vec<&ast::Expr> = list.iter().collect();
        let text = self.text_type();
        match (name, &all[..]) {
            ("coalesce" | "ifnull", _) => self.looking_later(|b| { b.sits = b.judged(Sits::Among); b.open_operands(&all, wanted, text, By::Together) }),
            ("greatest" | "least" | "nullif", _) if self.judged(Sits::Among) == Sits::Among => {
                self.looking_later(|b| { b.sits = Sits::Among; b.open_operands(&all, wanted, text, By::Together) })
            }
            ("greatest" | "least" | "nullif", _) => self.open_operands(&all, wanted, text, By::Together),
            ("if", [c, a, b]) => {
                // (Before a variable that has no type yet is given a value further to the right.)
                let first = if self.opened { Some(self.keeping(false, |s| { s.stands = Stands::Part; s.truth(c) })?) } else { None };
                let mut two = self.looking_later(|s| { s.sits = s.judged(Sits::Among); s.open_operands(&[a, b], wanted, text, By::Choice) })?;
                if let Some(beside_text) = self.looks_up.take() {
                    looked_up(two.iter_mut(), beside_text, self.types.env.collation);
                }
                self.hands_out = false;
                two.insert(0, match first {
                    Some(c) => c,
                    None => self.keeping(false, |s| { s.stands = Stands::Part; s.truth(c) })?,
                });
                Ok(two)
            }
            ("mod" | "abs" | "ceil" | "ceiling" | "floor", _) => self.open_operands(&all, wanted, double(), By::First),
            ("field", _) => self.operands(&all, text, By::First),
            _ => {
                if wanted.is_some() {
                    unreachable!("{name} is never open");
                }
                list.iter().enumerate().map(|(n, e)| self.expr_as(e, &takes(name, n).unwrap_or_else(|| text.clone()))).collect()
            }
        }
    }

    /// Where a sent value stands in an expression, for a strict change. A query takes what it can of one.
    pub(super) fn judged(&self, sits: Sits) -> Sits {
        if self.types.env.writing && self.types.env.mode.strict { sits } else { Sits::Free }
    }

    /// Binds what goes into a text column or a quotient, with the digits it has ([`typing::Typing::kept`]), or what goes nowhere itself, the
    /// condition of a choice.
    pub(crate) fn keeping<T>(&mut self, kept: bool, f: impl FnOnce(&mut Self) -> T) -> T {
        let around = std::mem::replace(&mut self.types.kept, kept);
        let out = f(self);
        self.types.kept = around;
        out
    }

    /// For arguments that aren't all evaluated.
    fn looking_later<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let around = std::mem::replace(&mut self.skipped, true);
        let out = f(self);
        self.skipped = around;
        out
    }

    pub(super) fn amount(&mut self, e: &ast::Expr, unit: IntervalUnit) -> Bound<Expr> {
        use IntervalUnit::*;
        let ty = match unit {
            Second => exact(),
            Microsecond | Minute | Hour | Day | Week | Month | Quarter | Year => whole(false),
            _ => self.text_type(),
        };
        self.expr_as(e, &ty)
    }

    pub(super) fn cast_operand(&mut self, e: &ast::Expr, ty: &CastType) -> Bound<Expr> {
        let ty = match ty {
            CastType::Signed => whole(false),
            CastType::Unsigned => whole(true),
            CastType::Decimal { .. } => exact(),
            CastType::Float | CastType::Double => double(),
            CastType::Date => Type::new(Kind::Date),
            CastType::DateTime(_) => Type::temporal(Kind::DateTime, 6),
            CastType::Time(_) => Type::temporal(Kind::Time, 6),
            CastType::Json => Type::new(Kind::Json),
            // (A whole number: 5 is 2005, and a text that is none ends a change.)
            CastType::Year => {
                let its = self.expr_as(e, &whole(false))?;
                return self.whole_year(e, its);
            }
            _ => self.text_type(),
        };
        self.expr_as(e, &ty)
    }

    /// '5.5' that is sent isn't one either: a query has the 5 of it.
    fn whole_year(&mut self, e: &ast::Expr, its: Expr) -> Bound<Expr> {
        let (ast::ExprKind::Param(n), ExprKind::Const(Value::Decimal(d))) = (&e.kind, &its.kind) else { return Ok(its) };
        let Some((Value::Bytes(sent), _)) = self.params.get(*n as usize).filter(|_| d.scale() > 0) else { return Ok(its) };
        let message = format!("Truncated incorrect INTEGER value: '{}'", String::from_utf8_lossy(sent));
        if self.types.env.writing && self.types.env.mode.strict {
            return Err(Error::new(1292, message).into());
        }
        let whole_of = d.truncate(0).ok().and_then(|d| d.to_i128()).and_then(|n| i64::try_from(n).ok()).unwrap_or(0);
        self.note_sent(e.span, 1292, message);
        Ok(typing::constant(Value::Int(whole_of), whole(false)))
    }

    pub(super) fn aggregated(&mut self, f: AggregateFunc, list: &[ast::Expr]) -> Bound<Vec<Expr>> {
        use AggregateFunc::*;
        let ty = match f {
            Sum | Avg => double(),
            StddevPop | StddevSamp | VarPop | VarSamp => exact(),
            _ => self.text_type(),
        };
        self.keeping(matches!(f, Sum | Avg | Min | Max), |s| list.iter().map(|e| s.expr_as(e, &ty)).collect())
    }

    /// The value of a column: a parameter as it was sent, which that column takes as it takes any other.
    pub(super) fn assigned(&mut self, e: &ast::Expr, to: &Type) -> Bound<Expr> {
        if let ast::ExprKind::Param(n) = e.kind {
            let ty = beside(to, self.text_type());
            let text = self.text_type();
            let e = self.parameter(e.span, n, &text, Sits::Free)?;
            self.says(n, &ty);
            return Ok(e);
        }
        let mut bound = self.keeping(true, |s| s.expr_as(e, to))?;
        typing::with_its_digits(&mut bound);
        if to.is_integer() {
            self.says_where_from(e, &mut bound);
        }
        Ok(bound)
    }
}

/// `SET z = IF(id > ?, ? / ?, ?) IN (SELECT …)`, where a text was sent for the last one: MySQL looks for the number with all its digits, and then
/// compares its text. So a quotient that has more digits than it shows is nowhere among numbers, and here it becomes a text that isn't either.
/// (But for a DOUBLE column that holds just the next number after the shown one, which no quotient is.) `beside_text`: there is one further out.
pub(super) fn looked_up<'e>(answers: impl Iterator<Item = &'e mut Expr>, beside_text: bool, collation: mysql_types::Collation) {
    let mut answers: Vec<_> = answers.collect();
    if !beside_text && !answers.iter().any(|e| e.ty.is_string()) {
        return;
    }
    for e in &mut answers {
        if let ExprKind::Const(Value::Decimal(d)) = &e.kind && let Ok(shown) = d.round(e.ty.scale) && shown != *d {
            let beside = shown.to_f64().next_up().to_string();
            **e = typing::constant(Value::bytes(beside.clone().into_bytes()), Type::varchar(beside.len() as u32, collation));
        }
    }
}

/// Sums, products and choices: what hands on the digits of what it is made of.
pub(super) fn hands_on(e: &ast::Expr) -> bool {
    use ast::{BinaryOp::*, ExprKind as A, UnaryOp};
    match &e.kind {
        A::Param(_) | A::Literal(_) | A::Column(_) | A::Case { .. } | A::Aggregate(_) | A::Unary { op: UnaryOp::Neg, .. } | A::Binary { op: Add | Sub | Mul | Div | Mod, .. } => true,
        A::Func { name, .. } => name.schema.is_none() && typing::hands_on_from(&name.name.name.to_ascii_lowercase()).is_some(),
        _ => false,
    }
}

/// What a function's argument is, where that is no text.
fn takes(name: &str, n: usize) -> Option<Type> {
    let date = || Type::temporal(Kind::DateTime, 6);
    Some(match (name, n) {
        ("sign" | "sqrt" | "pow" | "power" | "exp" | "ln" | "log" | "log2" | "log10" | "sin" | "cos" | "tan" | "cot" | "asin" | "acos"
            | "atan" | "atan2" | "degrees" | "radians" | "rand" | "sleep", _) => double(),
        ("round" | "truncate" | "format" | "from_unixtime" | "sec_to_time", 0) | ("maketime", 2) => exact(),
        ("round" | "truncate" | "format" | "left" | "right" | "repeat" | "lpad" | "rpad" | "sha2" | "week" | "yearweek" | "get_lock", 1)
            | ("substring" | "substr" | "mid" | "insert", 1 | 2) | ("substring_index" | "locate", 2) | ("regexp_instr" | "regexp_substr", 2..) | ("regexp_replace", 3..)
            | ("elt" | "make_set" | "export_set" | "benchmark", 0) | ("export_set", 4) | ("maketime", 0 | 1)
            | ("conv", 1 | 2) | ("bin" | "oct" | "inet_ntoa" | "space" | "char" | "makedate" | "from_days" | "period_add" | "period_diff" | "interval" | "last_insert_id", _) => whole(false),
        ("year" | "month" | "day" | "dayofmonth" | "hour" | "minute" | "second" | "microsecond" | "dayofweek" | "weekday" | "dayofyear" | "week" | "yearweek" | "quarter" | "dayname"
            | "monthname" | "last_day" | "date_format" | "time_format" | "unix_timestamp" | "to_days" | "to_seconds" | "convert_tz" | "timestamp" | "time", 0) | ("datediff", _) => date(),
        ("date", 0) => Type::new(Kind::Date),
        ("addtime" | "subtime", _) | ("time_to_sec", 0) | ("timestamp", 1) => Type::temporal(Kind::Time, 6),
        ("json_extract" | "json_contains" | "json_contains_path" | "json_keys" | "json_length" | "json_depth" | "json_type" | "json_valid" | "json_search" | "json_pretty"
            | "json_storage_size", 0) | ("json_merge_patch" | "json_merge_preserve", _) => Type::new(Kind::Json),
        ("json_set" | "json_insert" | "json_replace" | "json_array_append" | "json_array_insert", n) if n > 0 && n % 2 == 0 => Type::new(Kind::Json),
        _ => return None,
    })
}
