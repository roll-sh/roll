//! Types of bound expressions: the one place that asks mysql-types' registry of functions.

use crate::plan::{By, Compare, Expr, ExprKind, Function, Values, Words};
use mysql_parser::ast::{self, AggregateFunc, IntervalUnit, TemporalKind};
use mysql_types::compare::{As, Comparator, mix};
use mysql_types::func::{self, Arg, Volatility};
use mysql_types::temporal::{datetime_of_number, parse_datetime, parse_time};
use mysql_types::types::NOT_FIXED;
use mysql_types::{Charset, Coercibility, Collation, DateTime, Env, Error, Kind, Result, Type, Value, cast, compare};
use std::sync::Arc;

/// It is of such a type, or may choose something that is.
fn may_be(e: &Expr, of: fn(&Type) -> bool) -> bool {
    of(&e.ty) || match &e.kind {
        ExprKind::Call { function, args } => match function.0.name() {
            "if" => args[1..].iter().any(|a| may_be(a, of)),
            "nullif" => may_be(&args[0], of),
            name if is_extreme(name) => args.iter().any(|a| may_be(a, of)),
            _ => false,
        },
        ExprKind::Case { whens, otherwise } => whens.iter().map(|w| &w.1).chain(otherwise.as_deref()).any(|e| may_be(e, of)),
        ExprKind::Switch { whens, otherwise, .. } => whens.iter().map(|w| &w.2).chain(otherwise.as_deref()).any(|e| may_be(e, of)),
        _ => false,
    }
}

/// An ENUM is its position where a number is asked for, and a SET its bits.
fn is_enum(ty: &Type) -> bool {
    matches!(ty.kind, Kind::Enum | Kind::Set)
}

fn may_be_number(e: &Expr) -> bool {
    may_be(e, |ty| ty.is_numeric() || ty.is_temporal() || is_enum(ty))
}

/// Types expressions as a statement's settings say.
#[derive(Clone, Copy)]
pub struct Typing<'a> {
    pub env: &'a Env,
    /// What is bound goes straight into a text column, or into a quotient: it keeps the digits it has, a call of constants alone too
    /// ([`with_its_digits`]).
    pub kept: bool,
}

/// Where a constant stands beside what it is compared with.
#[derive(Clone, Copy, PartialEq)]
pub enum Beside {
    /// `=` and its like, a list of one.
    One,
    /// One of a list's.
    Several,
    /// BETWEEN's and CASE's.
    Between,
}

/// The type of a truth, and of an integer literal of so many characters.
pub fn int_type(length: u32) -> Type {
    Type { length, ..Type::new(Kind::BigInt) }
}

pub fn constant(value: Value, ty: Type) -> Expr {
    let a = Arg::constant(value.clone(), ty);
    Expr { kind: ExprKind::Const(value), ty: a.ty, nullable: a.nullable, strength: a.coercibility }
}

pub fn column(slot: usize, ty: Type, nullable: bool) -> Expr {
    let strength = Arg::of(ty.clone()).coercibility;
    Expr { kind: ExprKind::Slot(slot), ty, nullable, strength }
}

/// How much the collation of a column of this type weighs.
pub fn strength(ty: &Type) -> Coercibility {
    Arg::of(ty.clone()).coercibility
}

/// A text that is one of an aggregate's or a window's arguments holds on to its collation as they do: one of
/// constants gives way as a constant does.
pub fn weighing(e: Expr, weight: Coercibility) -> Expr {
    if weight == Coercibility::Numeric { e } else { Expr { strength: weight, ..e } }
}

/// An expression of this type and no more known about it.
pub fn of(kind: ExprKind, ty: Type, nullable: bool) -> Expr {
    Expr { kind, ..column(0, ty, nullable) }
}

pub fn truth(kind: ExprKind, nullable: bool) -> Expr {
    of(kind, int_type(1), nullable)
}

pub fn charset(name: &str) -> Result<Charset> {
    Charset::by_name(name)
}

/// What the server warns of where a statement names this character set.
pub fn old_charset(name: &str) -> Option<(u16, &'static str)> {
    if name.eq_ignore_ascii_case("utf8") {
        return Some((3719, "'utf8' is currently an alias for the character set UTF8MB3, but will be an alias for UTF8MB4 in a future release. Please consider using UTF8MB4 in order to be unambiguous."));
    }
    name.eq_ignore_ascii_case("utf8mb3").then_some((1287, "'utf8mb3' is deprecated and will be removed in a future release. Please use utf8mb4 instead"))
}

/// And of `NCHAR` and `N'text'`.
pub const NATIONAL: (u16, &str) = (3720, "NATIONAL/NCHAR/NVARCHAR implies the character set UTF8MB3, which will be replaced by UTF8MB4 in a future release. Please consider using CHAR(x) CHARACTER SET UTF8MB4 in order to be unambiguous.");

/// A collation by the name a definition gives it.
pub fn collation(name: &str, env: &mut Env) -> Result<Collation> {
    let c = Collation::by_name(name)?;
    if c.charset() == Charset::Utf8mb3 {
        env.warn(3778, format!("'{}' is a collation of the deprecated character set UTF8MB3. Please consider using UTF8MB4 with an appropriate collation instead.", c.name()));
    }
    Ok(c)
}

/// And a character set.
pub fn defined_charset(name: &str, env: &mut Env) -> Result<Charset> {
    if let Some((code, message)) = old_charset(name) {
        env.warn(code, message);
    }
    charset(name)
}

/// A constant that can't be written in the character set of what it is put beside.
fn lost(e: &Expr, c: Collation) -> bool {
    match &e.kind {
        ExprKind::Const(Value::Bytes(b)) if e.ty.is_string() && !b.is_ascii() && e.ty.charset() != c.charset() && !e.ty.is_binary() && c != Collation::BINARY => {
            e.ty.charset().convert(b, c.charset()).1
        }
        _ => false,
    }
}

/// Texts can be joined so (the result has no collation of its own), and not compared: 1267 of two, 1270
/// of three, 1271 of more.
fn clash(texts: &[(Collation, Coercibility)], what: &str) -> Error {
    let name = |c: Coercibility| match c {
        Coercibility::Explicit => "EXPLICIT",
        Coercibility::None => "NONE",
        Coercibility::Implicit => "IMPLICIT",
        Coercibility::System => "SYSCONST",
        Coercibility::Literal => "COERCIBLE",
        Coercibility::Numeric => "NUMERIC",
        Coercibility::Ignorable => "IGNORABLE",
    };
    let shown: Vec<String> = texts.iter().map(|t| format!("({},{})", t.0.name(), name(t.1))).collect();
    match &shown[..] {
        [a, b] => Error::new(1267, format!("Illegal mix of collations {a} and {b} for operation '{what}'")),
        [_, _, _] => Error::new(1270, format!("Illegal mix of collations {} for operation '{what}'", shown.join(", "))),
        _ => Error::new(1271, format!("Illegal mix of collations for operation '{what}'")),
    }
}

fn arg(e: &Expr) -> Arg {
    let value = match &e.kind {
        ExprKind::Const(v) => Some(v.clone()),
        _ => None,
    };
    let column = matches!(e.kind, ExprKind::Slot(_) | ExprKind::Outer(..));
    Arg { ty: e.ty.clone(), coercibility: e.strength, nullable: e.nullable, value, column }
}

/// A constant text that isn't a number from its beginning to its end, nor empty.
fn is_no_number(e: &Expr) -> bool {
    matches!(&e.kind, ExprKind::Const(Value::Bytes(b)) if e.ty.is_string() && !e.ty.literal_bits && !cast::parse_real(b).1 && !b.trim_ascii().is_empty())
}

/// A written day with a time among times: it is none of them.
fn never_a_time(e: &mut Expr) {
    if let ExprKind::Const(Value::Bytes(b)) = &e.kind && e.ty.is_string() && !e.ty.literal_bits && b.contains(&b' ') && parse_datetime(b).is_some_and(|p| !p.truncated && p.value.is_real()) {
        *e = Expr { kind: ExprKind::Const(Value::Time(mysql_types::Time(i64::MAX))), ty: Type::temporal(Kind::Time, 6), ..e.clone() };
    }
}

fn is_a_query(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::Scalar(_))
}

/// A constant text that doesn't even begin with a number, and isn't empty.
fn says_no_number(e: &Expr) -> bool {
    let ExprKind::Const(Value::Bytes(b)) = &e.kind else { return false };
    let text = b.trim_ascii_start();
    let digits = text.strip_prefix(b"-").or(text.strip_prefix(b"+")).unwrap_or(text);
    let digits = digits.strip_prefix(b".").unwrap_or(digits);
    e.ty.is_string() && !e.ty.literal_bits && !text.is_empty() && !digits.first().is_some_and(u8::is_ascii_digit)
}

/// What goes straight into a text column keeps the digits its number has: see [`func::Call::kept`]. What makes a text of it on the way
/// (CONCAT) or keeps it in between (a derived table, a UNION) gives it those of its type. The type says so then: `ty.scale` is
/// [`NOT_FIXED`].
pub fn with_its_digits(e: &mut Expr) {
    if hands_on(e) {
        e.ty.scale = NOT_FIXED;
    }
    from_where(e);
}

/// Where a date or a time comes from, which a YEAR asks: it's a column's (or a variable's) as it is, or written or a function's
/// (`ty.calculated`), or handed on by IF, a subquery and the like (`ty.dated`).
pub fn from_where(e: &mut Expr) {
    if !e.ty.is_temporal() {
        return;
    }
    match &e.kind {
        _ if is_as_it_is(e) => {}
        ExprKind::Const(_) | ExprKind::Cast(_) => e.ty.calculated = true,
        ExprKind::Call { function, .. } if hands_on_from(function.0.name()).is_none() && function.0.name() != "any_value" => e.ty.calculated = true,
        ExprKind::Call { .. } | ExprKind::Case { .. } | ExprKind::Switch { .. } | ExprKind::Scalar(_) => e.ty.dated = true,
        _ => {}
    }
}

fn is_extreme(name: &str) -> bool {
    matches!(name, "least" | "greatest")
}

/// A user variable that the statement may give another value. Its type is the one it had when the statement began, and whoever takes it as
/// it stands gets a value of that type: 2.50 in a variable that was an integer is 3, and so it's stored. That is this cast to its own type.
pub fn variable(name: String, ty: Type) -> Expr {
    let it = of(ExprKind::UserVar(name), ty, true);
    Expr { kind: ExprKind::Cast(Box::new(it.clone())), ..it }
}

/// A program's variable or parameter, or NEW's or OLD's column. A date or a time is told from one that is written, by [`from_where`]: it's
/// this cast to its own type, where the value goes into a column (`kept`). Elsewhere it's the constant that an index is asked for.
pub fn local(v: Value, ty: Type, kept: bool) -> Expr {
    let weight = strength(&ty);
    let it = weighing(constant(v, ty), weight);
    if kept && it.ty.is_temporal() { Expr { kind: ExprKind::Cast(Box::new(it.clone())), ..it } } else { it }
}

/// A column or a program's variable, and nothing made of it.
pub fn is_as_it_is(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::Slot(_) | ExprKind::Outer(..)) || matches!(&e.kind, ExprKind::Cast(its) if matches!(its.kind, ExprKind::Const(_)) && its.ty == e.ty)
}

fn is_variable(e: &Expr) -> bool {
    matches!(&e.kind, ExprKind::Cast(its) if matches!(its.kind, ExprKind::UserVar(_)) && its.ty == e.ty)
}

/// A variable for whom takes it as another type: made of the value that it has now, and not of what that is in the variable's type.
fn as_it_is(e: Expr) -> Expr {
    match e.kind {
        ExprKind::Cast(its) if matches!(its.kind, ExprKind::UserVar(_)) && its.ty == e.ty => *its,
        kind => Expr { kind, ..e },
    }
}

/// Whether both are integers, exact numbers, doubles or texts.
fn alike(a: &Type, b: &Type) -> bool {
    let sort = |t: &Type| match t.kind {
        _ if t.is_integer() => 0,
        Kind::Decimal => 1,
        _ if t.is_real() => 2,
        _ => 3,
    };
    sort(a) == sort(b)
}

/// A variable that is compared with these.
fn compared(e: Expr, with: &[&Expr]) -> Expr {
    if is_variable(&e) && !with.iter().all(|w| alike(&w.ty, &e.ty)) { as_it_is(e) } else { e }
}

/// The first argument whose digits a function hands on, if it does.
pub fn hands_on_from(name: &str) -> Option<usize> {
    match name {
        "coalesce" | "ifnull" | "greatest" | "least" | "nullif" | "+" | "-" | "*" | "/" | "%" | "neg" | "abs" => Some(0),
        "if" => Some(1),
        _ => None,
    }
}

/// Whether it hands on the digits of what it is made of. (CAST and ROUND have their own.)
fn hands_on(e: &mut Expr) -> bool {
    if e.ty.kind != Kind::Decimal {
        return false;
    }
    let of = |e: &mut Expr| {
        crate::walk::deeper(|| hands_on(e));
    };
    match &mut e.kind {
        // (A constant may have been calculated here already: `Typing::kept`. A slot has what somebody else calculated.)
        ExprKind::Const(_) | ExprKind::Slot(_) | ExprKind::Outer(..) | ExprKind::Scalar(_) => {}
        ExprKind::AssignUserVar(_, its) => of(its),
        ExprKind::Call { function, args } => {
            let Some(from) = hands_on_from(function.0.name()) else { return false };
            Arc::make_mut(&mut function.0).kept = true;
            args.iter_mut().skip(from).for_each(of);
        }
        ExprKind::Case { whens, otherwise } => whens.iter_mut().map(|w| &mut w.1).chain(otherwise.as_deref_mut()).for_each(of),
        ExprKind::Switch { whens, otherwise, .. } => whens.iter_mut().map(|w| &mut w.2).chain(otherwise.as_deref_mut()).for_each(of),
        _ => return false,
    }
    true
}

impl Typing<'_> {
    /// A function or an operator. One of constants alone is a constant, unless it fails: then it
    /// fails (or not) when a row gets there. KILL isn't its failure, and ends the statement here.
    pub fn call(self, name: &str, mut args: Vec<Expr>) -> Result<Expr> {
        if let ("nullif" | "strcmp", [a, b]) = (name, &mut args[..]) {
            self.years(a, b);
            if name == "nullif" {
                self.as_stored(b, a);
                self.literal(b, a, None, Beside::One)?;
                self.literal(a, b, None, Beside::One)?;
            }
        }
        if matches!(name, "+" | "-" | "*" | "/" | "%" | "div" | "neg" | "round" | "abs" | "truncate") {
            args = args.into_iter().map(|a| self.as_number(a)).collect::<Result<_>>()?;
        }
        if name == "if" {
            let c = args.remove(0);
            args.insert(0, self.as_position(c)?);
        }
        let mut bound = func::resolve(name, args.iter().map(arg).collect(), self.env)?;
        bound.kept = self.kept && hands_on_from(bound.name()).is_some();
        let constants = args.iter().map(|a| match &a.kind {
            ExprKind::Const(v) => Some(v.clone()),
            _ => None,
        }).collect::<Option<Vec<_>>>();
        let (ty, nullable, strength) = (bound.ty.clone(), bound.nullable, bound.coercibility);
        // (`LEAST(TIME'10:00', 5)` is another value if it is counted with: see `as_number`.)
        let undecided = is_extreme(bound.name()) && ty.is_string() && args.iter().any(|a| a.ty.kind == Kind::Time) && !args.iter().any(|a| a.ty.has_date());
        if let (Some(values), Volatility::Immutable, false) = (constants, bound.volatility(), undecided) {
            let mut env = self.env.clone();
            env.warnings.clear();
            match bound.eval(&values, &mut env) {
                Ok(v) if env.warnings.count == 0 => return Ok(Expr { nullable: nullable || v.is_null(), kind: ExprKind::Const(v), ty, strength }),
                Err(e) if e.is_interrupt() => return Err(e),
                _ => {}
            }
        }
        if args.iter().any(is_variable) {
            args = self.taken(&bound, args)?;
        }
        // (Two that were collected have room for four, and a long sum is made of such pairs.)
        args.shrink_to_fit();
        Ok(Expr { kind: ExprKind::Call { function: Function::new(bound), args }, ty, nullable, strength })
    }

    /// The variables among a function's arguments, as it takes them. What hands a value on as it is, or makes days or a document of it,
    /// takes one as its type, and so does what calculates in integers. Everything else takes the value that it has now: `@n + 0.5`
    /// counts with 2.50 where `@n + 1` counts with 3, in a variable that was an integer.
    fn taken(self, of: &func::Call, args: Vec<Expr>) -> Result<Vec<Expr>> {
        let name = of.name();
        let calculates = matches!(name, "+" | "-" | "*" | "/" | "%" | "mod" | "div" | "neg" | "abs" | "round" | "truncate" | "ceil" | "ceiling" | "floor");
        let hands_on = calculates || hands_on_from(name).is_some();
        let days = match name {
            // (How many days it adds isn't one.)
            "date_add" | "date_sub" | "adddate" | "subdate" => 1,
            _ if func::takes_days(name) => usize::MAX,
            _ => 0,
        };
        let all = args.iter().all(|a| alike(&a.ty, &of.ty));
        args.into_iter().enumerate().map(|(n, a)| Ok(match &a.ty {
            _ if !is_variable(&a) => a,
            ty if ty.is_numeric() => {
                let its = n < days || name.starts_with("json_") || hands_on && alike(ty, &of.ty) && (all || !calculates || !of.ty.is_integer());
                if its { a } else { as_it_is(a) }
            }
            // A text's number is that of the value too, not of the 15 digits that a double has as a text.
            _ if calculates && of.ty.is_real() => self.cast(a, Type::double())?,
            _ if calculates || matches!(name, "&" | "|" | "^" | "<<" | ">>" | "~") || days == 1 && n > 0 => as_it_is(a),
            _ => a,
        })).collect()
    }

    /// What an aggregate found: of a DECIMAL(65, 30) with the zeros of its type, unless its digits count.
    pub fn of_aggregate(self, found: Expr) -> Result<Expr> {
        if found.ty.is_widest() { self.call("coalesce", vec![found]) } else { Ok(found) }
    }

    /// `IF(b, a / b, 'none') + 0` counts with the quotient there is and not with its text, which has fewer
    /// digits: a choice between numbers and texts is one between numbers where a number is asked for.
    pub fn as_number(self, e: Expr) -> Result<Expr> {
        let one = |e: Expr| self.cast(self.as_number(e)?, Type::new(Kind::Double));
        if !e.ty.is_string() {
            return Ok(e);
        }
        match e.kind {
            ExprKind::Call { function, mut args } if function.0.name() == "if" && args[1..].iter().any(may_be_number) => {
                let (b, a) = (args.pop().expect("three"), args.pop().expect("three"));
                // (CASE looks only at what it chooses: the other text warns of nothing.)
                self.case(None, vec![(args.remove(0), one(a)?)], Some(one(b)?))
            }
            ExprKind::Case { whens, otherwise } if whens.iter().map(|w| &w.1).chain(otherwise.as_deref()).any(may_be_number) => {
                let whens = whens.into_iter().map(|(w, r)| Ok((w, one(r)?))).collect::<Result<_>>()?;
                self.case(None, whens, otherwise.map(|e| one(*e)).transpose()?)
            }
            ExprKind::Switch { operand, whens, otherwise } if whens.iter().map(|w| &w.2).chain(otherwise.as_deref()).any(may_be_number) => {
                let whens = whens.into_iter().map(|(w, by, r)| Ok((w, by, one(r)?))).collect::<Result<_>>()?;
                let otherwise = otherwise.map(|e| one(*e).map(Box::new)).transpose()?;
                Ok(Expr { kind: ExprKind::Switch { operand, whens, otherwise }, ty: Type::new(Kind::Double), nullable: e.nullable, strength: Coercibility::Numeric })
            }
            // (Of a TEXT, and a variable's text is one, it stays the text that it is: `'10:00:00'` is 10.)
            ExprKind::Call { mut function, args } if is_extreme(function.0.name()) && !e.ty.is_blob() && args.iter().any(|a| a.ty.is_temporal() || a.ty.kind == Kind::Year) => {
                Arc::make_mut(&mut function.0).compares_numbers();
                Ok(Expr { kind: ExprKind::Call { function, args }, ty: Type::new(Kind::Double), nullable: e.nullable, strength: Coercibility::Numeric })
            }
            // (Its first argument is evaluated for both, so only what costs nothing and is the same again.)
            ExprKind::Call { function, args } if function.0.name() == "nullif" && matches!(args[0].kind, ExprKind::Slot(_) | ExprKind::Outer(..)) && is_enum(&args[0].ty) => {
                let its = args[0].clone();
                let is_null = truth(ExprKind::IsNull(Box::new(Expr { kind: ExprKind::Call { function, args }, ..e })), false);
                self.case(None, vec![(is_null, constant(Value::Null, Type::new(Kind::Null)))], Some(one(its)?))
            }
            kind => Ok(Expr { kind, ..e }),
        }
    }

    /// What chooses an ENUM, as its position: beside a number, or as a condition. Anything else as it is.
    pub fn as_position(self, e: Expr) -> Result<Expr> {
        let chooses = |e: &Expr| matches!(e.kind, ExprKind::Case { .. } | ExprKind::Switch { .. }) || matches!(&e.kind, ExprKind::Call { function, .. } if function.0.name() == "if" || is_extreme(function.0.name()));
        let has_year = |e: &Expr| matches!(&e.kind, ExprKind::Call { function, args } if is_extreme(function.0.name()) && args.iter().any(|a| a.ty.kind == Kind::Year));
        if e.ty.is_string() && (may_be(&e, is_enum) || chooses(&e) && may_be(&e, Type::is_temporal) || has_year(&e)) { self.as_number(e) } else { Ok(e) }
    }

    /// Whether a name is a built-in's, as a call may have it.
    pub fn is_builtin(name: &str) -> bool {
        // Operators have names in the registry that no call can have, and CAST and CASE have a grammar of their own: in quotes
        // each is a stored function's name.
        let word = name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        word && func::exists(name) && !matches!(name, "and" | "or" | "xor" | "not" | "in" | "between" | "like" | "div" | "neg" | "cast" | "case")
    }

    /// A constant that is no date is like none here: where it is an error, [`Typing::literal`] said so.
    fn by(self, a: &Expr, b: &Expr, what: &str) -> Result<By> {
        Ok(self.by_in(a, b, self.common(&[a, b], what)?))
    }

    fn by_in(self, a: &Expr, b: &Expr, c: Collation) -> By {
        let mut by = Comparator::new(&arg(a), &arg(b), c).lenient();
        by.query = [is_a_query(a), is_a_query(b)];
        By(by)
    }

    /// One of several that a value is compared with, all in one collation. Beside a date a number is a number there,
    /// not the date it may say, unless `dates`: all of them say one.
    fn by_one_of(self, a: &Expr, b: &Expr, c: Collation, dates: bool, several: bool) -> By {
        let mut by = self.by_in(a, b, c);
        // Among several a text beside a DECIMAL is a DOUBLE, and an empty one is 0 without a word.
        if several && a.ty.kind == Kind::Decimal && b.ty.is_string() {
            by.0.by = As::Real;
        }
        if several && a.ty.kind == Kind::Year && b.ty.is_temporal() {
            by.0.by = As::Decimal;
        }
        if a.ty.has_date() && b.ty.is_numeric() && !dates {
            by.0.by = if b.ty.is_real() { As::Real } else { As::Decimal };
        }
        by
    }

    /// How values of two expressions compare, whatever for.
    pub fn comparator(self, a: &Expr, b: &Expr) -> Result<By> {
        self.by(a, b, "=")
    }

    /// The collation texts are compared in. Numbers and dates never clash: only two texts need one.
    fn common(self, all: &[&Expr], what: &str) -> Result<Collation> {
        let texts: Vec<_> = all.iter().filter(|e| e.strength < Coercibility::Numeric).map(|e| (cast::text_collation(&e.ty, self.env), e.strength)).collect();
        let mut found: Option<(Collation, Coercibility)> = None;
        for its in &texts {
            found = Some(match found {
                None => *its,
                Some(c) => match mix(c, *its, what) {
                    Ok(both) if both.1 != Coercibility::None => both,
                    _ => return Err(clash(&texts, what)),
                },
            });
        }
        if let Some((c, _)) = found && all.iter().any(|e| lost(e, c)) {
            return Err(clash(&texts, what));
        }
        Ok(found.map_or(self.env.collation, |c| c.0))
    }

    /// `x BETWEEN low AND high`, whose three sides decide together what they compare as.
    pub fn between(self, x: Expr, mut low: Expr, mut high: Expr) -> Result<Expr> {
        self.days(&mut low, &mut high, &x);
        let (low, high) = (self.fit(low, &x), self.fit(high, &x));
        // Up to a day that isn't there is up to the one after it, without that.
        let (from, to) = (self.after(&low, &x), self.after(&high, &x));
        let below_it = to.is_some();
        let (mut low, mut high) = (from.unwrap_or(low), to.unwrap_or(high));
        let c = self.common(&[&x, &low, &high], "between")?;
        let [mut above, mut below] = Comparator::between(&arg(&x), &arg(&low), &arg(&high), c);
        (above.query, below.query) = ([is_a_query(&x), is_a_query(&low)], [is_a_query(&x), is_a_query(&high)]);
        // Whether a change is refused mustn't hang on which bound a row fails first: the one that is no number is asked first.
        let text = |e: &Expr| e.ty.is_string() || matches!(e.ty.kind, Kind::Enum | Kind::Set);
        let is_const = |e: &Expr| matches!(e.kind, ExprKind::Const(_));
        let mut last_first = false;
        if self.env.writing && self.env.mode.strict {
            if x.ty.kind == Kind::Time && [&low, &high].iter().any(|e| text(e) && !is_const(e)) && [&low, &high].iter().any(|e| is_const(e)) {
                (above.by, below.by) = (As::Real, As::Real);
            }
            let no_number = |e: &Expr| matches!(&e.kind, ExprKind::Const(Value::Bytes(b)) if e.ty.is_string() && !e.ty.literal_bits && !cast::parse_real(b).1);
            // An empty one is 0 beside numbers. Where the other bound makes numbers of a text, a time or a year it isn't, once
            // a row gets there; and beside a DECIMAL two texts are looked at before any row.
            let empty = |e: &Expr| matches!(&e.kind, ExprKind::Const(Value::Bytes(b)) if e.ty.is_string() && !e.ty.literal_bits && b.trim_ascii().is_empty());
            if x.ty.kind == Kind::Decimal && [&low, &high].iter().all(|e| text(e) && is_const(e)) && [&low, &high].iter().any(|e| empty(e)) {
                return Err(Error::new(1292, "Truncated incorrect DECIMAL value: ''"));
            }
            // (Blanks are as empty there.)
            if x.ty.is_numeric() && x.ty.kind != Kind::Year {
                for e in [&mut low, &mut high] {
                    if empty(e) {
                        e.kind = ExprKind::Const(Value::bytes(vec![]));
                    }
                }
            }
            if (text(&x) || matches!(x.ty.kind, Kind::Year | Kind::Time)) && [&low, &high].iter().any(|e| e.ty.is_numeric()) {
                for e in [&mut low, &mut high] {
                    if empty(e) {
                        e.kind = ExprKind::Refused("Truncated incorrect DOUBLE value: ''".into());
                    }
                }
            }
            // Two texts that are no numbers beside a column of numbers: before a row is read.
            if x.ty.is_numeric() && x.ty.kind != Kind::Bit && matches!(x.kind, ExprKind::Slot(_) | ExprKind::Outer(..)) {
                let bad = |e: &Expr| if x.ty.kind == Kind::Year { says_no_number(e) } else { no_number(e) && !empty(e) };
                if bad(&low) && bad(&high) && let ExprKind::Const(v) = &low.kind {
                    cast::to_f64(v, &low.ty, &mut self.env.clone())?;
                }
                // (And beside a BIGINT one of them.)
                if x.ty.kind == Kind::BigInt && let Some(e) = [&low, &high].into_iter().find(|e| is_no_number(e)) && let ExprKind::Const(v) = &e.kind {
                    cast::to_f64(v, &e.ty, &mut self.env.clone())?;
                }
            }
            // Beside a column of times an empty bound is one only where the other is empty too.
            if x.ty.kind == Kind::Time && matches!(x.kind, ExprKind::Slot(_) | ExprKind::Outer(..)) && empty(&low) != empty(&high) {
                let known = |e: &Expr| matches!(&e.kind, ExprKind::Const(v) if !v.is_null());
                if known(&low) && known(&high) {
                    let e = if empty(&low) { &mut low } else { &mut high };
                    e.kind = ExprKind::Refused("Truncated incorrect INTEGER value: ''".into());
                }
            }
            last_first = matches!(high.kind, ExprKind::Refused(_)) || no_number(&high) && matches!(below.by, As::Real | As::Int | As::Decimal);
            if x.ty.kind == Kind::Year && [&low, &high].iter().any(|e| says_no_number(e)) {
                let bad = [&low, &high].into_iter().find(|e| says_no_number(e)).map(|e| match &e.kind {
                    ExprKind::Const(v) => String::from_utf8_lossy(&cast::to_text(v, &e.ty, self.env)).into_owned(),
                    _ => String::new(),
                });
                return Err(Error::new(1292, format!("Truncated incorrect INTEGER value: '{}'", bad.unwrap_or_default())));
            }
        }
        let upto = if below_it { Compare::Lt } else { Compare::Le };
        let x = compared(x, &[&low, &high]);
        let (low, high) = (compared(low, &[&x]), compared(high, &[&x]));
        if !x.is_light() && !crate::bounds::doubles() {
            let nullable = x.nullable || low.nullable || high.nullable;
            let mut both = vec![(Compare::Ge, low, By(above)), (upto, high, By(below))];
            if last_first {
                both.reverse();
            }
            return Ok(truth(ExprKind::Holds(Box::new(x), both), nullable));
        }
        let one = |op, x: Expr, e: Expr, by| {
            let nullable = x.nullable || e.nullable;
            truth(ExprKind::Compare(op, Box::new(x), Box::new(e), By(by)), nullable)
        };
        let nullable = x.nullable || low.nullable || high.nullable;
        let mut both = vec![one(Compare::Ge, x.clone(), low, above), one(upto, x, high, below)];
        if last_first {
            both.reverse();
        }
        Ok(truth(ExprKind::And(both), nullable))
    }

    /// `a op b`. A constant is brought to the column's type once, when that loses nothing: then
    /// an index of the column can be asked for it.
    pub fn compare(self, mut op: Compare, mut a: Expr, mut b: Expr) -> Result<Expr> {
        if b.ty.is_numeric() {
            a = self.as_position(a)?;
        } else if a.ty.is_numeric() {
            b = self.as_position(b)?;
        }
        use Compare::{Ge, Gt, Le, Lt};
        if let (Lt | Le | Gt | Ge, Some(next)) = (op, self.after(&b, &a)) {
            (op, b) = (if matches!(op, Lt | Le) { Lt } else { Ge }, next);
        } else if let (Lt | Le | Gt | Ge, Some(next)) = (op, self.after(&a, &b)) {
            (op, a) = (if matches!(op, Lt | Le) { Le } else { Gt }, next);
        }
        let b = self.fit(b, &a);
        let a = self.fit(a, &b);
        let by = self.by(&a, &b, op.sql())?;
        let a = compared(a, &[&b]);
        let b = compared(b, &[&a]);
        let nullable = op != Compare::NullSafeEq && (a.nullable || b.nullable);
        Ok(truth(ExprKind::Compare(op, Box::new(a), Box::new(b), by), nullable))
    }

    /// The parts of a condition that are constant all through have their value before a row is read: one that fails ends a
    /// strict change also where no row gets to it. (Not what stands in a function, IF or CASE that asks a column.)
    pub fn constants_hold(self, e: &Expr) -> Result<()> {
        if !self.env.writing || !self.env.mode.strict {
            return Ok(());
        }
        match &e.kind {
            ExprKind::And(l) => l.iter().try_for_each(|e| crate::walk::deeper(|| self.constants_hold(e))),
            ExprKind::Or(l) => l.iter().try_for_each(|e| crate::walk::deeper(|| self.constants_hold(e))),
            ExprKind::Not(e) => crate::walk::deeper(|| self.constants_hold(e)),
            ExprKind::Refused(_) => Ok(()),
            // What stands beside a column of these is made one of its type before.
            ExprKind::Compare(_, a, b, _) if [(a, b), (b, a)].iter().any(|(c, _)| matches!(c.kind, ExprKind::Slot(_)) && (c.ty.is_temporal() || matches!(c.ty.kind, Kind::BigInt | Kind::Year))) => {
                [a, b].into_iter().filter(|e| !matches!(e.kind, ExprKind::Slot(_) | ExprKind::Const(_))).try_for_each(|e| self.constants_hold(e))
            }
            _ if e.any(&mut |e| match &e.kind {
                ExprKind::Slot(_) | ExprKind::Outer(..) | ExprKind::UserVar(_) | ExprKind::AssignUserVar(..) | ExprKind::UserLock(..) | ExprKind::Stored(..) => true,
                ExprKind::Scalar(_) | ExprKind::Exists(_) | ExprKind::Quantified { .. } | ExprKind::Match(..) => true,
                ExprKind::Call { function, .. } => function.0.volatility() == Volatility::Volatile,
                _ => false,
            }) => Ok(()),
            _ => {
                let mut env = self.env.clone();
                env.warnings.clear();
                let v = crate::partitions::evaluate(e, &[], &mut env)?;
                cast::to_bool(&v, &e.ty, &mut env).map(drop)
            }
        }
    }

    /// What a statement says of a constant written in it, before it looks at a row: a text beside a date has to be
    /// one, and a statement that changes something takes no text for a number that isn't one. `column` is the name
    /// of what it stands beside, if that is a column. A parameter's value isn't written: nobody asks this of it.
    pub fn literal(self, e: &mut Expr, beside: &Expr, column: Option<&str>, at: Beside) -> Result<()> {
        if at == Beside::One && column.is_some() {
            self.as_stored(e, beside);
        }
        let (ExprKind::Const(v @ Value::Bytes(_)), true) = (&e.kind, e.ty.is_string()) else { return Ok(()) };
        let changes = self.env.writing && self.env.mode.strict;
        if !changes && (at != Beside::One || !beside.ty.has_date()) {
            return Ok(());
        }
        let mut env = self.env.clone();
        env.warnings.clear();
        let kind = beside.ty.kind;
        let wrong = if beside.ty.has_date() {
            env.writing = false;
            cast::to_datetime_checked(v, &e.ty, kind, true, &mut env).err()
        } else if kind == Kind::Time {
            // (An empty one is taken there, whatever it's compared by.)
            if matches!(v, Value::Bytes(b) if b.is_empty()) {
                return Ok(());
            }
            env.writing = false;
            cast::to_time(v, &e.ty, &mut env)?;
            None
        } else if column.is_some() && match kind {
            Kind::Year => at == Beside::One && says_no_number(e),
            Kind::Decimal => at == Beside::Several,
            _ => at != Beside::Between && (beside.ty.is_integer() || beside.ty.is_real()),
        } {
            return cast::to_f64(v, &e.ty, &mut env).map(drop);
        } else if column.is_some() && at != Beside::Between && kind == Kind::Decimal {
            return cast::to_decimal(v, &e.ty, &mut env).map(drop);
        } else {
            return Ok(());
        };
        if wrong.is_none() && env.warnings.count == 0 {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&cast::to_text(v, &e.ty, &env)).into_owned();
        let what = match kind {
            Kind::Date => "date",
            Kind::Time => "time",
            _ => "datetime",
        };
        match (wrong, column) {
            (_, Some(c)) if changes => Err(Error::new(1292, format!("Incorrect {what} value: '{text}' for column '{c}' at row 1"))),
            (Some(_), None) if changes => Err(Error::new(1292, format!("Truncated incorrect {what} value: '{text}'"))),
            (Some(e), _) => Err(e),
            (None, _) => Ok(()),
        }
    }

    /// Among several rows a text beside a TIME has to say one, in a change, once a row gets there. (An empty one doesn't.)
    pub fn time_fits(self, e: &mut Expr, beside: &Expr) {
        let ExprKind::Const(v @ Value::Bytes(b)) = &e.kind else { return };
        if beside.ty.kind != Kind::Time || !e.ty.is_string() || !self.env.writing || !self.env.mode.strict {
            return;
        }
        let mut env = self.env.clone();
        env.writing = false;
        env.warnings.clear();
        if b.is_empty() || !matches!(cast::to_time(v, &e.ty, &mut env), Ok(Some(_))) || env.warnings.count > 0 {
            let text = String::from_utf8_lossy(&cast::to_text(v, &e.ty, &env)).into_owned();
            e.kind = ExprKind::Refused(format!("Truncated incorrect time value: '{text}'").into());
        }
    }

    /// Nor does a text that is no number, or empty, beside a column of numbers: a year is no exception there. (An empty one is 0
    /// beside a DOUBLE.)
    pub fn among_rows(self, e: &mut Expr, beside: &Expr) {
        let ExprKind::Const(v @ Value::Bytes(b)) = &e.kind else { return };
        let column = matches!(beside.kind, ExprKind::Slot(_) | ExprKind::Outer(..)) && beside.ty.is_numeric();
        if column && self.env.writing && self.env.mode.strict && e.ty.is_string() && !e.ty.literal_bits && (is_no_number(e) || b.trim_ascii().is_empty() && !beside.ty.is_real()) {
            let text = String::from_utf8_lossy(&cast::to_text(v, &e.ty, self.env)).into_owned();
            e.kind = ExprKind::Refused(format!("Truncated incorrect DOUBLE value: '{text}'").into());
        }
    }

    /// A variable's text beside a YEAR isn't made one, as a written text is: in a change it has to be a number.
    pub fn variable(self, e: &mut Expr, beside: &Expr) {
        if beside.ty.kind == Kind::Year && self.env.writing && self.env.mode.strict && is_no_number(e) && let ExprKind::Const(v) = &e.kind {
            let text = String::from_utf8_lossy(&cast::to_text(v, &e.ty, self.env)).into_owned();
            e.kind = ExprKind::Refused(format!("Truncated incorrect DOUBLE value: '{text}'").into());
        }
    }

    /// A number that is written beside a column of dates or times has to say one, in a change: 1292 on an empty table too.
    pub fn number_fits(self, e: &Expr, beside: &Expr, column: Option<&str>) -> Result<()> {
        let ExprKind::Const(v @ (Value::Int(_) | Value::UInt(_) | Value::Real(_) | Value::Decimal(_))) = &e.kind else { return Ok(()) };
        let (Some(column), true) = (column, self.env.writing && self.env.mode.strict) else { return Ok(()) };
        let mut env = self.env.clone();
        env.writing = false;
        env.warnings.clear();
        let (what, made) = match beside.ty.kind {
            Kind::Date => ("date", cast::to_datetime(v, &e.ty, &mut env)?.is_some()),
            Kind::DateTime | Kind::Timestamp => ("datetime", cast::to_datetime(v, &e.ty, &mut env)?.is_some()),
            Kind::Time => ("time", cast::to_time(v, &e.ty, &mut env)?.is_some()),
            _ => return Ok(()),
        };
        // (0 is the zero date.)
        let zero = cast::to_f64(v, &e.ty, &mut env.clone())? == 0.0;
        // (A TIMESTAMP takes none that its range hasn't got either: 20240230 or 19690101.)
        let fits = if beside.ty.kind == Kind::Timestamp { self.is_a_timestamp(v, &e.ty) } else { made && env.warnings.count == 0 || beside.ty.has_date() && self.is_after_a_day(e) };
        if zero || fits {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&cast::to_text(v, &e.ty, &env)).into_owned();
        Err(Error::new(1292, format!("Incorrect {what} value: '{text}' for column '{column}' at row 1")))
    }

    /// Whether a TIMESTAMP can have this value.
    fn is_a_timestamp(self, v: &Value, ty: &Type) -> bool {
        let mut env = self.env.clone();
        env.writing = false;
        env.warnings.clear();
        cast::store(v, ty, &Type::temporal(Kind::Timestamp, 6), "", &mut env).is_ok() && env.warnings.count == 0
    }

    /// The same of the bounds of a BETWEEN beside a TIMESTAMP, of which one is a number: the other is looked at like it then.
    pub fn bound_fits(self, e: &Expr, column: &str) -> Result<()> {
        let ExprKind::Const(v) = &e.kind else { return Ok(()) };
        let strict = self.env.writing && self.env.mode.strict;
        if !strict || v.is_null() || e.ty.is_numeric() || self.is_a_timestamp(v, &e.ty) {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&cast::to_text(v, &e.ty, self.env)).into_owned();
        Err(Error::new(1292, format!("Incorrect datetime value: '{text}' for column '{column}' at row 1")))
    }

    /// The date a number says, if it says one.
    fn date_of(self, e: &Expr) -> Option<mysql_types::DateTime> {
        let ExprKind::Const(v) = &e.kind else { return None };
        let mut env = self.env.clone();
        env.writing = false;
        env.warnings.clear();
        cast::to_datetime(v, &e.ty, &mut env).ok().flatten().filter(|d| env.warnings.count == 0 && !d.has_zero_part())
    }

    /// A number that says a date and a time is, beside a column of dates, what that would keep of it: the day alone
    /// beside a DATE.
    fn as_stored(self, e: &mut Expr, beside: &Expr) {
        if !(beside.ty.has_date() && matches!(beside.kind, ExprKind::Slot(_) | ExprKind::Outer(..)))
            || !matches!(e.kind, ExprKind::Const(Value::Int(_) | Value::UInt(_) | Value::Decimal(_) | Value::Real(_)))
        {
            return;
        }
        if beside.ty.kind == Kind::Timestamp && self.env.writing && self.env.mode.strict && let ExprKind::Const(v) = &e.kind && !self.is_a_timestamp(v, &e.ty) {
            return;
        }
        let day = beside.ty.kind == Kind::Date;
        let fsp = if day { 0 } else { beside.ty.scale };
        if let Some(d) = self.date_of(e).and_then(|d| d.round(fsp, self.env.mode.time_truncate_fractional)) {
            *e = if day { constant(Value::DateTime(d.date_part()), Type::new(Kind::Date)) } else { constant(Value::DateTime(d), Type::temporal(Kind::DateTime, fsp)) };
        }
    }

    /// A double that is written beside a column of large numbers is compared as what it is exactly: 9007199254740992e0 is
    /// one BIGINT and not also the next. So is one in a variable. (In a list beside a BIGINT, and for a variable beside a
    /// column that has no index, the server finds the next too: that isn't copied.)
    pub fn as_counted(self, e: &mut Expr, beside: &Expr, sent: bool) {
        let column = matches!(beside.kind, ExprKind::Slot(_) | ExprKind::Outer(..));
        let large = matches!(beside.ty.kind, Kind::Decimal | Kind::BigInt);
        if let (ExprKind::Const(v @ Value::Real(_)), true) = (&e.kind, column && large)
            && let Some((v, ty)) = self.exactly(v, &e.ty, &beside.ty, sent)
        {
            *e = constant(v, ty);
        }
    }

    /// A double, a date or a time as the integer or the decimal it is, beside one of `like`; `None` when it is none.
    ///
    /// A double that was `sent` to be compared with one column is what its shortest text says, as the server has it:
    /// 1234567890123456768 is …800 then, also beside a BIGINT. One that is written there is its own value, and so is one in
    /// a list or a range, where the server finds that row and its neighbours.
    pub fn exactly(self, v: &Value, ty: &Type, like: &Type, sent: bool) -> Option<(Value, Type)> {
        let d = match v {
            // (One that is smaller than any decimal isn't 0.)
            Value::Real(r) => mysql_types::Decimal::from_f64(*r).filter(|d| !d.is_zero() || *r == 0.0)?,
            Value::DateTime(_) | Value::Timestamp(_) | Value::Time(_) => {
                let mut env = self.env.clone();
                env.writing = false;
                cast::to_decimal(v, ty, &mut env).ok()?
            }
            _ => return None,
        };
        let whole = |unsigned| Type { length: 21, ..Type::int(Kind::BigInt, unsigned) };
        let its = match v {
            Value::Real(r) if !sent => (r.fract() == 0.0 && r.abs() < 1e38).then_some(*r as i128),
            _ => d.truncate(0).ok().filter(|t| *t == d).and_then(|t| t.to_i128()),
        };
        if like.is_integer() && let Some(n) = its {
            return match (i64::try_from(n), u64::try_from(n)) {
                (_, Ok(n)) if like.unsigned => Some((Value::UInt(n), whole(true))),
                (Ok(n), _) => Some((Value::Int(n), whole(false))),
                (_, Ok(n)) => Some((Value::UInt(n), whole(true))),
                // No integer of a column is the same, though one may be the same double.
                _ => Some((Value::Decimal(mysql_types::Decimal::from_i128(n, 0)), Type::decimal(65, 0))),
            };
        }
        // (No integer: as a double it is beside the same ones.)
        if like.is_integer() && matches!(v, Value::Real(_)) {
            return None;
        }
        let kept = d.round(30).ok().filter(|k| *k == d && k.fits(65, 30))?;
        Some((Value::Decimal(kept), Type::decimal(65, 30)))
    }

    /// Of several constants one that is no date makes numbers of all of them. Whether they are dates.
    fn all_as_stored(self, mut list: Vec<&mut Expr>, beside: &Expr) -> bool {
        let dates = beside.ty.has_date() && list.iter().all(|e| self.date_of(e).is_some() || self.after(e, beside).is_some());
        if dates {
            list.iter_mut().for_each(|e| self.as_stored(e, beside));
        }
        dates
    }

    /// The two bounds of a BETWEEN beside a column of days, constants of which one is a number: when both say a date,
    /// they are dates, and 0 is the one before all others. When one says none all are numbers, and a date among
    /// them is larger than whatever else there is (but for that of 0): as 8.4.13 has it, in 280 pairs.
    fn days(self, low: &mut Expr, high: &mut Expr, x: &Expr) {
        let constant_of = |e: &Expr| matches!(&e.kind, ExprKind::Const(v) if !v.is_null()) && (e.ty.is_numeric() || e.ty.is_string());
        let column = matches!(x.kind, ExprKind::Slot(_) | ExprKind::Outer(..)) && matches!(x.ty.kind, Kind::Date | Kind::DateTime);
        if !column || !constant_of(low) || !constant_of(high) || low.ty.is_string() && high.ty.is_string() {
            return;
        }
        // A text that says a day its month hasn't got is like the number that says it.
        for e in [&mut *low, &mut *high] {
            if let Some(d) = self.written(e).filter(|d| (1..=12).contains(&d.month) && d.day <= 31 && !d.is_real()) {
                *e = constant(Value::Int(i64::from(d.year) * 10_000 + i64::from(d.month) * 100 + i64::from(d.day)), int_type(8));
            }
        }
        let number = |e: &Expr| {
            let ExprKind::Const(v) = &e.kind else { return 0.0 };
            let mut env = self.env.clone();
            env.writing = false;
            cast::to_f64(v, &e.ty, &mut env).unwrap_or(0.0)
        };
        let zero = |e: &Expr| if e.ty.is_numeric() { number(e) == 0.0 } else { self.written(e).is_some_and(|d| (d.year, d.month, d.day) == (0, 0, 0)) };
        let dated = |e: &Expr| zero(e) || self.date_of(e).is_some() || self.after(e, x).is_some();
        let dates = dated(low) && dated(high);
        for e in [low, high] {
            let none = DateTime { year: 0, month: 0, day: 0, hour: 0, minute: 0, second: 0, micros: 0 };
            *e = match dates {
                true if zero(e) => constant(Value::DateTime(none), if x.ty.kind == Kind::Date { Type::new(Kind::Date) } else { Type::temporal(Kind::DateTime, 0) }),
                true => {
                    self.as_stored(e, x);
                    continue;
                }
                false if !zero(e) && dated(e) => constant(Value::Int(i64::MAX), int_type(20)),
                false if e.ty.is_string() => constant(Value::Real(number(e)), Type::double()),
                false => continue,
            };
        }
    }

    /// The date a constant text says, also one that there isn't.
    fn written(self, e: &Expr) -> Option<DateTime> {
        let ExprKind::Const(Value::Bytes(b)) = &e.kind else { return None };
        if !e.ty.is_string() || e.ty.literal_bits || !e.ty.charset().is_ascii_based() || self.env.mode.allow_invalid_dates {
            return None;
        }
        parse_datetime(b).filter(|p| !p.truncated && p.offset.is_none()).map(|p| p.value)
    }

    /// An integer like 20240230: a day that its month hasn't got.
    pub fn is_after_a_day(self, e: &Expr) -> bool {
        matches!(&e.kind, ExprKind::Const(Value::Int(n)) if !self.env.mode.allow_invalid_dates && u64::try_from(*n).ok().and_then(datetime_of_number).is_some_and(|d| !d.has_zero_part() && !d.is_real()))
    }

    /// A number like 20240230 says a day that its month hasn't got. Beside a column of days it lies between two days
    /// there are: this is the later one.
    fn after(self, e: &Expr, beside: &Expr) -> Option<Expr> {
        let ExprKind::Const(v @ (Value::Int(_) | Value::UInt(_) | Value::Decimal(_) | Value::Real(_))) = &e.kind else { return None };
        let column = matches!(beside.kind, ExprKind::Slot(_) | ExprKind::Outer(..)) && matches!(beside.ty.kind, Kind::Date | Kind::DateTime);
        if !column || self.env.mode.allow_invalid_dates {
            return None;
        }
        let mut env = self.env.clone();
        env.writing = false;
        let n = cast::to_decimal(v, &e.ty, &mut env).ok()?.truncate(0).ok()?.to_scaled(0)?;
        let d = datetime_of_number(u64::try_from(n).ok()?).filter(|d| !d.has_zero_part() && !d.is_real())?;
        let (year, month) = if d.month == 12 { (d.year + 1, 1) } else { (d.year, d.month + 1) };
        let next = DateTime { year, month, day: 1, hour: 0, minute: 0, second: 0, micros: 0 };
        Some(constant(Value::DateTime(next), if beside.ty.kind == Kind::Date { Type::new(Kind::Date) } else { Type::temporal(Kind::DateTime, 0) }))
    }

    /// A constant beside a column of years is a year, `1` as 2001, if it can be. (A year that was computed,
    /// `MAX(y)`, isn't written with zeros in front, and is a number.)
    fn year(self, e: &mut Expr, beside: &Expr) {
        // (A year is one already; and a number that was sent is itself, 1 and not 2001.)
        if e.ty.kind == Kind::Year {
            return;
        }
        // A text is the year it begins with. A strict change is ended by one that begins with none, read as the number it isn't.
        if self.env.writing && self.env.mode.strict && says_no_number(e) {
            return;
        }
        if let (ExprKind::Const(v), ExprKind::Slot(_) | ExprKind::Outer(..), Kind::Year, true) = (&e.kind, &beside.kind, beside.ty.kind, beside.ty.zerofill)
            && let Some(y) = cast::year_beside(v, &e.ty, self.env) {
                *e = constant(Value::UInt(y), Type::new(Kind::Year));
            }
    }

    fn years(self, a: &mut Expr, b: &mut Expr) {
        self.year(b, a);
        self.year(a, b);
    }

    /// `date = '2024-01-01'` and `int = '5'`: a text beside a column of dates or integers compares as
    /// what it says, when it says that and nothing else.
    fn fit(self, mut e: Expr, beside: &Expr) -> Expr {
        self.year(&mut e, beside);
        let (ExprKind::Const(Value::Bytes(text)), ExprKind::Slot(_)) = (&e.kind, &beside.kind) else { return e };
        // (0x32 is 50, though its one byte is a "2".)
        if !e.ty.is_string() || e.ty.literal_bits || !e.ty.charset().is_ascii_based() || !text.is_ascii() {
            return e;
        }
        let ty = &beside.ty;
        if ty.has_date() {
            let Some(p) = parse_datetime(text).filter(|p| !p.truncated && p.offset.is_none() && p.odd.is_none() && p.value.is_real() && !p.value.has_zero_part()) else { return e };
            let day = p.value.time_part() == 0;
            let ty = if day && ty.kind == Kind::Date { Type::new(Kind::Date) } else { Type::temporal(Kind::DateTime, p.fsp) };
            return constant(Value::DateTime(p.value), ty);
        }
        if ty.is_integer() && !matches!(ty.kind, Kind::Year | Kind::Bit) {
            let n = std::str::from_utf8(text).ok().filter(|t| t.len() <= 15).and_then(|t| t.parse::<i64>().ok());
            return n.map_or(e, |n| constant(Value::Int(n), Type::int(Kind::BigInt, false)));
        }
        e
    }

    /// One among rows that doesn't fit ends a change, whichever column or row would have decided before it.
    pub fn refused<'e>(mut all: impl Iterator<Item = &'e Expr>) -> Option<Expr> {
        all.find(|e| matches!(e.kind, ExprKind::Refused(_))).map(|e| truth(e.kind.clone(), false))
    }

    /// `(a, b) op (c, d)`; `listed` when it is one row of an IN's list.
    pub fn compare_rows(self, op: Compare, mut pairs: Vec<(Expr, Expr)>, listed: bool) -> Result<Expr> {
        if !listed {
            pairs.iter_mut().for_each(|(a, b)| self.years(a, b));
        }
        if let Some(e) = Self::refused(pairs.iter().flat_map(|(a, b)| [a, b])) {
            return Ok(e);
        }
        let nullable = op != Compare::NullSafeEq && pairs.iter().any(|(a, b)| a.nullable || b.nullable);
        let mut pairs = pairs.into_iter()
            .map(|(a, b)| self.by(&a, &b, op.sql()).map(|by| (a, b, by)))
            .collect::<Result<Vec<_>>>()?;
        pairs.shrink_to_fit();
        Ok(truth(ExprKind::CompareRows(op, pairs), nullable))
    }

    /// `(a, b) IN ((c, d), …)`.
    pub fn in_rows(self, left: Vec<Expr>, rows: Vec<Vec<(Option<Expr>, Expr)>>) -> Result<Expr> {
        let nullable = left.iter().any(|e| e.nullable) || rows.iter().flatten().any(|(_, e)| e.nullable);
        let pair = |a: &Expr, (own, right): (Option<Expr>, Expr)| {
            let by = self.by(own.as_ref().unwrap_or(a), &right, Compare::Eq.sql())?;
            Ok(crate::plan::RowPair { left: own, right, by })
        };
        let rows = rows.into_iter().map(|r| left.iter().zip(r).map(|(a, b)| pair(a, b)).collect()).collect::<Result<_>>()?;
        Ok(truth(ExprKind::InRows(left, rows), nullable))
    }

    pub fn in_list(self, a: Expr, mut list: Vec<Expr>) -> Result<Expr> {
        // Constants alone are looked at before a row is: where none but NULLs and texts are there, and beside a DOUBLE all.
        if self.env.writing && self.env.mode.strict && list.len() > 1 && a.ty.is_numeric() {
            let column = matches!(a.kind, ExprKind::Slot(_) | ExprKind::Outer(..));
            let text = |e: &Expr| matches!(e.kind, ExprKind::Const(Value::Null)) || e.ty.is_string();
            if list.iter().all(|e| matches!(e.kind, ExprKind::Const(_)) && (a.ty.is_real() || column && text(e)))
                && let Some(bad) = list.iter().find(|e| if a.ty.kind == Kind::Year { says_no_number(e) } else { is_no_number(e) }) && let ExprKind::Const(v) = &bad.kind
            {
                cast::to_f64(v, &bad.ty, &mut self.env.clone())?;
            }
        }
        if a.ty.kind == Kind::Time && list.iter().any(|e| e.ty.is_numeric()) {
            list.iter_mut().for_each(never_a_time);
        }
        // Beside numbers an empty text is no time.
        if a.ty.kind == Kind::Time && self.env.writing && self.env.mode.strict && list.iter().any(|e| e.ty.is_numeric()) {
            for e in list.iter_mut().filter(|e| e.ty.is_string() && !e.ty.literal_bits && matches!(&e.kind, ExprKind::Const(Value::Bytes(b)) if b.is_empty())) {
                e.kind = ExprKind::Refused("Truncated incorrect time value: ''".into());
            }
        }
        // A text among dates and texts is compared with the dates as one. A change makes dates of all texts there: one that is
        // none ends it.
        let changes = self.env.writing && self.env.mode.strict;
        let dated = list.len() > 1 && a.ty.is_string() && !a.ty.literal_bits
            && list.iter().any(|e| e.ty.has_date()) && list.iter().all(|e| e.ty.has_date() || e.ty.is_string() || e.ty.kind == Kind::Null);
        if dated && changes {
            for e in &list {
                if let ExprKind::Const(v @ Value::Bytes(_)) = &e.kind && self.date_of(e).is_none() {
                    let text = String::from_utf8_lossy(&cast::to_text(v, &e.ty, self.env)).into_owned();
                    return Ok(truth(ExprKind::Refused(format!("Incorrect date value: '{text}'").into()), false));
                }
            }
        }
        // One that doesn't fit ends a change whatever else is in the list: it's looked at first.
        list.sort_by_key(|e| !matches!(e.kind, ExprKind::Refused(_)));
        // Years are found in a list of one, or of constants that are all exact, or all neither exact nor integers.
        let known = |e: &&Expr| !matches!(e.kind, ExprKind::Const(Value::Null));
        let all = |f: fn(&Expr) -> bool| list.iter().filter(known).all(f);
        if list.len() == 1
            || all(|e| matches!(e.kind, ExprKind::Const(Value::Decimal(_))))
            || all(|e| matches!(e.kind, ExprKind::Const(_)) && !e.ty.is_integer() && e.ty.kind != Kind::Decimal)
        {
            list.iter_mut().for_each(|e| self.year(e, &a));
        }
        // (Among texts and dates a number isn't one, whatever it says.)
        let numbers = list.iter().all(|e| e.ty.is_numeric());
        // Beside a text a date is one only among dates, and else the text it is. (The server finds nearly every row when
        // both a date and a text are written in the list, but not when they are sent: as it is then.)
        let days = list.iter().filter(known).all(|e| e.ty.is_temporal());
        let dates = list.len() == 1 || numbers && self.all_as_stored(list.iter_mut().collect(), &a);
        let nullable = a.nullable || list.iter().any(|e| e.nullable);
        let c = self.common(&std::iter::once(&a).chain(&list).collect::<Vec<_>>(), " IN ")?;
        let several = list.len() > 1;
        let list: Vec<_> = list.into_iter().map(|b| {
            // (A list of years is compared by rules of its own.)
            let b = if a.ty.kind == Kind::Year { b } else { self.fit(b, &a) };
            let mut by = self.by_one_of(&a, &b, c, dates, several);
            if dated && b.ty.kind != Kind::Null && (changes || !b.ty.is_string()) {
                by.0.by = As::DateTime;
            } else if a.ty.is_string() && b.ty.is_temporal() && !days {
                by.0.by = As::Str(c);
            }
            // Beside a time every text of a list is one. (Alone it's compared as a text.)
            if several && a.ty.kind == Kind::Time && b.ty.is_string() && !matches!(b.kind, ExprKind::Const(_)) {
                by.0.by = As::Time;
            }
            (b, by)
        }).collect();
        let values = self.values(&a, &list)?;
        let a = if is_variable(&a) { compared(a, &list.iter().map(|(e, _)| e).collect::<Vec<_>>()) } else { a };
        Ok(truth(ExprKind::In(Box::new(a), Arc::new(list), values), nullable))
    }

    /// The constants of a long list, when they are all compared alike.
    fn values(self, a: &Expr, list: &[(Expr, By)]) -> Result<Option<Arc<Values>>> {
        let alike = |(e, by): &(Expr, By)| {
            matches!(e.kind, ExprKind::Const(_)) && (matches!(e.ty.kind, Kind::Null) || by.0.by == list[0].1.0.by && crate::exec::hashes(by, &a.ty, &e.ty))
        };
        if list.len() < 8 || !list.iter().all(alike) || matches!(list[0].0.ty.kind, Kind::Null) {
            return Ok(None);
        }
        let mut out = Values { by: list[0].1.clone(), keys: Default::default(), null: false };
        let mut env = self.env.clone();
        for (e, _) in list {
            let ExprKind::Const(v) = &e.kind else { unreachable!("just seen") };
            if v.is_null() {
                out.null = true;
                continue;
            }
            let mut key = Vec::new();
            match out.by.0.by == As::Decimal {
                true => crate::exec::exact_part(v, &mut key),
                false => crate::exec::key_part(v, &e.ty, &out.by, &mut env, &mut key)?,
            }
            out.keys.insert(key);
        }
        Ok(Some(Arc::new(out)))
    }

    /// `(left…) op ANY or ALL (query)`, whose columns are `right`. (The query's number, and whether an index can be asked for what
    /// it answers.)
    pub fn quantified(self, op: Compare, all: bool, mut left: Vec<Expr>, right: &[Expr], (query, indexed): (usize, bool), words: Words) -> Result<Expr> {
        left.iter_mut().zip(right).for_each(|(a, b)| self.year(a, b));
        // An empty answer decides without a value; one that isn't can meet a NULL.
        let nullable = left.iter().chain(right).any(|e| e.nullable);
        let left = left.into_iter().zip(right).map(|(a, b)| self.by(&a, b, op.sql()).map(|mut by| {
            if indexed && op == Compare::Eq && b.ty.is_temporal() && a.ty.is_integer() {
                by.0.key = [false, true];
            }
            (a, by)
        })).collect::<Result<_>>()?;
        Ok(truth(ExprKind::Quantified { op, all, left, query, words }, nullable))
    }

    pub fn case(self, operand: Option<Expr>, whens: Vec<(Expr, Expr)>, otherwise: Option<Expr>) -> Result<Expr> {
        let results = || whens.iter().map(|(_, r)| r).chain(&otherwise);
        // (What was taken has the text that it had.)
        let ty = Type { calculated: results().any(|r| r.ty.calculated), ..self.unify(results(), "case")?.computed() };
        let nullable = otherwise.is_none() || results().any(|r| r.nullable);
        let strength = results().map(|r| r.strength).min().unwrap_or(Coercibility::Ignorable);
        let its = |r: Expr| if alike(&r.ty, &ty) { r } else { as_it_is(r) };
        let whens: Vec<_> = whens.into_iter().map(|(w, r)| (w, its(r))).collect();
        let otherwise = otherwise.map(|r| Box::new(its(r)));
        let kind = match operand {
            None => ExprKind::Case { whens, otherwise },
            Some(o) => {
                let c = self.common(&std::iter::once(&o).chain(whens.iter().map(|(w, _)| w)).collect::<Vec<_>>(), "case")?;
                let whens = whens.into_iter().map(|(mut w, r)| {
                    if o.ty.kind == Kind::Time {
                        never_a_time(&mut w);
                    }
                    let mut by = self.by_one_of(&o, &w, c, false, false);
                    if o.ty.kind == Kind::Time && w.ty.is_string() {
                        by.0.by = As::Time;
                    }
                    (w, by, r)
                }).collect();
                ExprKind::Switch { operand: Box::new(o), whens, otherwise }
            }
        };
        Ok(Expr { kind, ty, nullable, strength })
    }

    /// The type that holds all of theirs.
    pub fn unify<'e>(self, all: impl Iterator<Item = &'e Expr>, what: &str) -> Result<Type> {
        let mut types = Vec::new();
        let mut collation: Option<(Collation, Coercibility)> = None;
        let mut texts = Vec::new();
        for e in all {
            if e.ty.is_string() || matches!(e.ty.kind, Kind::Enum | Kind::Set) {
                let its = (e.ty.collation, e.strength);
                collation = Some(match collation {
                    None => its,
                    Some(c) => mix(c, its, what)?,
                });
                texts.push((its, e));
            }
            // (A column of a UNION is still an ENUM.)
            types.push(if what == "UNION" { e.ty.clone() } else { e.ty.as_text() });
        }
        if let Some((c, _)) = collation && texts.iter().any(|(_, e)| lost(e, c)) {
            return Err(clash(&texts.iter().map(|t| t.0).collect::<Vec<_>>(), what));
        }
        compare::unify(&types, collation.map_or(self.env.collation, |c| c.0)).ok_or_else(|| Error::unsupported("an expression without a type"))
    }

    pub fn cast(self, e: Expr, ty: Type) -> Result<Expr> {
        if e.ty == ty {
            return Ok(e);
        }
        let e = if alike(&e.ty, &ty) { e } else { as_it_is(e) };
        let strength = Arg::of(ty.clone()).coercibility;
        // A text that is no date casts to NULL.
        let nullable = e.nullable || ty.is_temporal() || ty.kind == Kind::Json;
        // (A time becomes a date today, and a timestamp in the session's zone: not once for all.)
        if let ExprKind::Const(v) = &e.kind && !matches!(e.ty.kind, Kind::Time | Kind::Timestamp) {
            let mut env = self.env.clone();
            env.warnings.clear();
            // (The text of a document that is too long is NULL, with a warning, when it's evaluated.)
            let most = env.max_allowed_packet;
            let short = |made: &Value| !matches!((v, made), (Value::Json(_), Value::Bytes(b)) if b.len() > most);
            match cast::cast(v, &e.ty, &ty, &mut env) {
                Ok(v) if env.warnings.count == 0 && short(&v) => return Ok(Expr { nullable, kind: ExprKind::Const(v), ty, strength }),
                Err(e) if e.is_interrupt() => return Err(e),
                _ => {}
            }
        }
        Ok(Expr { kind: ExprKind::Cast(Box::new(e)), ty, nullable, strength })
    }

    /// `CONVERT(e USING …)`
    pub fn convert(self, e: Expr, c: Collation) -> Result<Expr> {
        let ty = Type { collation: c, ..self.as_text(&e) };
        self.cast(e, ty)
    }

    /// `e COLLATE c`: 1253 when the collation is another character set's.
    pub fn collate(self, e: Expr, c: Collation) -> Result<Expr> {
        let text = self.as_text(&e);
        if text.charset() != c.charset() {
            return Err(Error::new(1253, format!("COLLATION '{}' is not valid for CHARACTER SET '{}'", c.name(), text.charset().name())));
        }
        let mut out = self.cast(e, Type { collation: c, ..text })?;
        out.strength = Coercibility::Explicit;
        Ok(out)
    }

    /// An ENUM or a SET as its text; anything else as it is.
    pub fn text(self, e: Expr) -> Result<Expr> {
        if !matches!(e.ty.kind, Kind::Enum | Kind::Set) {
            return Ok(e);
        }
        let (ty, strength) = (e.ty.as_text(), e.strength);
        Ok(Expr { strength, ..self.cast(e, ty)? })
    }

    fn as_text(self, e: &Expr) -> Type {
        if e.ty.is_string() { e.ty.clone() } else { Type::varchar(cast::text_width(&e.ty), self.env.collation) }
    }

    /// `CAST(… AS ty)`
    pub fn cast_type(self, ty: &ast::CastType) -> Result<Type> {
        use ast::CastType as C;
        let fsp = |n: &Option<u32>| match n.unwrap_or(0) {
            n @ 0..=6 => Ok(n as u8),
            n => Err(Error::new(1426, format!("Too-big precision {n} specified for 'CAST'. Maximum is 6."))),
        };
        let long = |n: &Option<u64>| n.map_or(Ok(u32::MAX), |n| u32::try_from(n).map_err(|_| Error::new(1439, "Display width out of range for column 'cast as char' (max = 4294967295)")));
        Ok(match ty {
            C::Binary(n) => sized(long(n)?, Collation::BINARY),
            C::Char { length, charset: cs } => sized(long(length)?, match cs {
                None => self.env.collation,
                Some(ast::Charset::Named(c)) => Collation::default_of(charset(&c.name)?),
                Some(ast::Charset::Short(c)) => Collation::default_of(charset(c)?),
                Some(ast::Charset::NamedBinary(Some(c))) => Collation::bin_of(charset(&c.name)?),
                Some(ast::Charset::NamedBinary(None)) => Collation::bin_of(self.env.collation.charset()),
            }),
            C::Signed => Type::int(Kind::BigInt, false),
            C::Unsigned => Type::int(Kind::BigInt, true),
            C::Date => Type::new(Kind::Date),
            C::Year => Type::new(Kind::Year),
            C::Time(n) => Type::temporal(Kind::Time, fsp(n)?),
            C::DateTime(n) => Type::temporal(Kind::DateTime, fsp(n)?),
            C::Decimal { precision, scale } => {
                let (p, s) = (precision.unwrap_or(10), scale.unwrap_or(0));
                match () {
                    _ if s > 30 => return Err(Error::new(1425, format!("Too big scale {s} specified for column 'cast'. Maximum is 30."))),
                    _ if p > 65 => return Err(Error::new(1426, format!("Too-big precision {p} specified for 'cast'. Maximum is 65."))),
                    _ if s > p => return Err(Error::new(1427, "For float(M,D), double(M,D) or decimal(M,D), M must be >= D (column 'cast').")),
                    _ => Type::decimal(p.max(1), s as u8),
                }
            }
            C::Float => Type::new(Kind::Float),
            C::Double => Type { length: 23, ..Type::double() },
            C::Json => Type::new(Kind::Json),
            C::Geometry(_) => return Err(Error::unsupported("spatial types")),
        })
    }

    /// `DATE '2024-01-01'` and its like: 1525 for a text that is none.
    pub fn temporal(self, kind: TemporalKind, text: &[u8]) -> Result<Expr> {
        let written = String::from_utf8_lossy(text);
        let wrong = |what| Error::new(1525, format!("Incorrect {what} value: '{written}'"));
        Ok(match kind {
            TemporalKind::Date => {
                let p = parse_datetime(text).filter(|p| !p.truncated && !p.has_time).ok_or_else(|| wrong("DATE"))?;
                constant(Value::DateTime(p.value.date_part()), Type::new(Kind::Date))
            }
            TemporalKind::Time => {
                let p = parse_time(text).filter(|p| !p.truncated).ok_or_else(|| wrong("TIME"))?;
                constant(Value::Time(p.value), Type::temporal(Kind::Time, p.fsp))
            }
            TemporalKind::Timestamp => {
                let p = parse_datetime(text).filter(|p| !p.truncated).ok_or_else(|| wrong("DATETIME"))?;
                constant(Value::DateTime(p.value), Type::temporal(Kind::DateTime, p.fsp))
            }
        })
    }

    /// A function with a unit, as a word: `date_add` and `date_sub` have it last, `extract` and
    /// `timestampdiff` first.
    pub fn with_unit(self, name: &str, unit: IntervalUnit, mut args: Vec<Expr>) -> Result<Expr> {
        let word = unit_name(unit);
        let at = if matches!(name, "date_add" | "date_sub") { args.len() } else { 0 };
        args.insert(at, constant(Value::str(word), Type::varchar(word.len() as u32, Collation::DEFAULT)));
        self.call(name, args)
    }

    /// An aggregate function bound to its arguments.
    pub fn collect(self, func: AggregateFunc, args: &[Expr], separator: Option<&[u8]>) -> Result<mysql_types::agg::Aggregate> {
        use mysql_types::agg::Kinds as K;
        let kind = match func {
            AggregateFunc::Count => K::Count,
            AggregateFunc::Sum => K::Sum,
            AggregateFunc::Avg => K::Avg,
            AggregateFunc::Min => K::Min,
            AggregateFunc::Max => K::Max,
            AggregateFunc::BitAnd => K::BitAnd,
            AggregateFunc::BitOr => K::BitOr,
            AggregateFunc::BitXor => K::BitXor,
            AggregateFunc::StddevPop => K::StdPop,
            AggregateFunc::StddevSamp => K::StdSamp,
            AggregateFunc::VarPop => K::VarPop,
            AggregateFunc::VarSamp => K::VarSamp,
            AggregateFunc::GroupConcat => K::GroupConcat,
            AggregateFunc::JsonArrayAgg => K::JsonArray,
            AggregateFunc::JsonObjectAgg => K::JsonObject,
        };
        if let ([a], K::Min | K::Max) = (args, kind) && a.ty.is_string() && a.strength == Coercibility::None {
            return Err(clash(&[(a.ty.collation, a.strength); 2], if matches!(func, AggregateFunc::Min) { "min" } else { "max" }));
        }
        let args: Vec<Arg> = args.iter().map(arg).collect();
        let separator = separator.map(String::from_utf8_lossy);
        mysql_types::agg::Aggregate::new(kind, &args, separator.as_deref(), self.env)
    }

    /// A window function's type, and whether it can be NULL.
    pub fn window(self, w: mysql_types::agg::Window, args: &[Expr]) -> (Type, bool) {
        let args: Vec<Arg> = args.iter().map(arg).collect();
        w.ty(&args, self.env)
    }
}

/// CHAR(n) of a cast: a VARCHAR, or a text when it is longer than one may be.
fn sized(length: u32, c: Collation) -> Type {
    if length as u64 * c.charset().max_len() as u64 <= 65_535 { Type::varchar(length, c) } else { Type::string(Kind::LongText, length, c) }
}

fn unit_name(u: IntervalUnit) -> &'static str {
    use IntervalUnit::*;
    match u {
        Microsecond => "MICROSECOND",
        Second => "SECOND",
        Minute => "MINUTE",
        Hour => "HOUR",
        Day => "DAY",
        Week => "WEEK",
        Month => "MONTH",
        Quarter => "QUARTER",
        Year => "YEAR",
        SecondMicrosecond => "SECOND_MICROSECOND",
        MinuteMicrosecond => "MINUTE_MICROSECOND",
        MinuteSecond => "MINUTE_SECOND",
        HourMicrosecond => "HOUR_MICROSECOND",
        HourSecond => "HOUR_SECOND",
        HourMinute => "HOUR_MINUTE",
        DayMicrosecond => "DAY_MICROSECOND",
        DaySecond => "DAY_SECOND",
        DayMinute => "DAY_MINUTE",
        DayHour => "DAY_HOUR",
        YearMonth => "YEAR_MONTH",
    }
}
