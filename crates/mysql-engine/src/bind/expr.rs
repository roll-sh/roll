//! Expressions.

use super::*;
use super::params::{By, Sits};
use crate::catalog::{DefaultValue, ProgramKind};
use crate::plan::{self, Compare, Order, StoredCall};
use crate::userlocks::LockCall;
use crate::typing::Beside;
use crate::{typing, walk};
use bytes::Bytes;
use mysql_parser::ast::{AggregateFunc, BinaryOp, Literal, UnaryOp};
use mysql_parser::print::{self, Style};
use mysql_types::func::Volatility;
use mysql_types::compare::As;
use mysql_types::{Charset, Coercibility, Collation, Decimal, Kind, Text, Value, cast};

/// What one takes to bind, in steps of some nanoseconds.
const EXPRESSION: usize = 1 << 9;

impl Binder<'_> {
    /// An expression of no table and no subquery; `None` when it has one.
    pub fn alone(&mut self, e: &ast::Expr) -> Bound<Option<Expr>> {
        self.blocks.push(Block { clause: "field list", ..Block::default() });
        let bound = self.expr(e);
        let b = self.blocks.pop().unwrap();
        match std::mem::take(&mut self.missing) {
            names if names.is_empty() => { let e = bound?; Ok(b.subqueries.is_empty().then_some(e)) }
            names => Err(Fail::Missing(names)),
        }
    }

    pub(super) fn exprs(&mut self, list: &[ast::Expr]) -> Bound<Vec<Expr>> {
        list.iter().map(|e| self.expr(e)).collect()
    }

    /// An expression, or [`Fail::Open`] for one of parameters alone that nobody has settled (`params`).
    pub(super) fn half(&mut self, e: &ast::Expr) -> Bound<Expr> {
        if let Some(d) = &self.definition {
            d.takes(e)?;
        }
        self.work.step(EXPRESSION)?;
        // What goes on with a text, a truth or a query of its own doesn't hand digits on.
        let (kept, valued, looks_up, hands_out) = (self.types.kept, self.valued, self.looks_up, self.hands_out);
        self.types.kept = kept && params::hands_on(e);
        self.valued = valued || !is_condition(e);
        self.looks_up = looks_up.filter(|_| is_choice(e));
        self.hands_out = hands_out && is_choice(e);
        let bound = walk::deeper(|| self.expr_here(e));
        (self.types.kept, self.valued, self.looks_up, self.hands_out) = (kept, valued, looks_up, hands_out);
        bound
    }

    fn expr_here(&mut self, e: &ast::Expr) -> Bound<Expr> {
        use ast::ExprKind as A;
        let (wanted, sits) = (self.wanted.take(), std::mem::take(&mut self.sits));
        let stands = std::mem::take(&mut self.stands);
        if let Some(key) = self.group_key(e)? {
            return Ok(key);
        }
        if !self.settings.said && !self.settings.text.0.is_empty() && let Some((code, message)) = crate::old::in_expression(e, self.settings.text) {
            self.note(e.span, code, message);
        }
        Ok(match &e.kind {
            A::Literal(l) => self.literal(l)?,
            A::Param(n) => match wanted {
                Some(ty) => self.parameter(e.span, *n, &ty, sits)?,
                None => return Err(Fail::Open(Box::new(Type::varchar(0, self.types.env.collation)))),
            },
            A::Column(name) => self.column(name)?,
            A::UserVar(name) => {
                let name = name.name.to_lowercase();
                let now = self.settings.user_vars.get(&name);
                // It is read as what it was when the statement was prepared, or begins, whatever it is given meanwhile.
                let known = match self.settings.prepared_vars.and_then(|v| v.get(&name)) {
                    Some(ty) => ty.clone(),
                    None => now.map(|(_, ty)| ty.clone()),
                };
                self.vars.insert(name.clone(), known.clone());
                // Of the lengths the server says of one.
                let mut ty = match known {
                    // (A NULL says nothing of what it will be given.)
                    Some(ty) if ty.kind == Kind::Null => Type::string(Kind::MediumText, 16_777_215, Collation::BINARY),
                    Some(ty) => ty,
                    // One that never had a value is a NULL once it is given one further to the left, and has the type that a
                    // parameter would have there until then.
                    None if let Some(c) = self.given_vars.get(&name) => Type::varchar(16_383, *c),
                    None if self.opened => match wanted {
                        Some(ty) if matches!(ty.kind, Kind::BigInt | Kind::Decimal | Kind::Double) => {
                            self.varying += 1;
                            let its = typing::of(ExprKind::UserVar(name), Type::varchar(65_532, self.types.env.collation), true);
                            return Ok(typing::of(ExprKind::Cast(Box::new(its)), ty, true));
                        }
                        // (Nobody said one: what is returned below.)
                        Some(ty) if ty.length == 65_532 => ty,
                        Some(_) => Type::varchar(16_383, self.types.env.collation),
                        None if self.settings.given => return Err(Fail::Open(Box::new(Type::varchar(65_532, Collation::BINARY)))),
                        None => return Err(Fail::Open(Box::new(Type::varchar(16_383, self.types.env.collation)))),
                    },
                    None => {
                        self.opens = true;
                        Type::varchar(65_532, Collation::BINARY)
                    }
                };
                match ty.kind {
                    Kind::BigInt => ty.length = 21,
                    Kind::Decimal => ty = Type::decimal(65, 30),
                    Kind::Double => ty.length = 23,
                    Kind::LongText => ty.length = 50_331_645,
                    _ => {}
                }
                match (self.settings.given, now) {
                    // What it is now, all through the statement: an index can be asked for it.
                    (true, None) => typing::of(ExprKind::Const(Value::Null), ty, true),
                    (true, Some((v, its))) if v.is_null() || its.kind == ty.kind && its.unsigned == ty.unsigned => typing::of(ExprKind::Const(v.clone()), ty, true),
                    _ => {
                        self.varying += 1;
                        typing::variable(name, ty)
                    }
                }
            }
            A::AssignUserVar { name, value } => {
                self.assigns = true;
                let v = self.expr(value)?;
                let mut v = self.types.text(v)?;
                // (A date or a time is its text in a variable.)
                if v.ty.is_temporal() {
                    let ty = Type::varchar(cast::text_width(&v.ty), self.types.env.collation);
                    v = self.types.cast(v, ty)?;
                }
                let collation = if v.ty.is_string() { v.ty.collation } else { self.types.env.collation };
                self.given_vars.insert(name.name.to_lowercase(), collation);
                self.varying += 1;
                // (A FLOAT is a DOUBLE in a variable, and so it's shown.)
                let ty = match v.ty.kind {
                    _ if v.ty.is_real() => Type { length: 23, ..Type::double() }.calculated(),
                    // (Bits and a year are numbers there too.)
                    Kind::Bit | Kind::Year => Type { length: v.ty.length, ..params::whole(true) },
                    _ if v.ty.is_integer() => Type { length: v.ty.length, ..Type::int(Kind::BigInt, v.ty.unsigned) },
                    _ => v.ty.clone(),
                };
                // (It has the digits that the number has, whatever its type shows.)
                typing::with_its_digits(&mut v);
                Expr { ty, nullable: v.nullable, strength: v.strength, kind: ExprKind::AssignUserVar(name.name.to_lowercase(), Box::new(v)) }
            }
            A::SystemVar { scope, base, name } => {
                let full = base.as_ref().map_or(name.name.clone(), |b| format!("{}.{}", b.name, name.name));
                let (value, ty) = (self.settings.system)(*scope, &full)?;
                let mut e = typing::constant(value, ty);
                // How the server describes them: 21 digits, or one for ON and OFF.
                if e.ty.is_integer() {
                    (e.nullable, e.ty.length) = (true, if e.ty.unsigned { 21 } else { 1 });
                }
                // Weaker than a column and stronger than a literal: it joins with whatever a client speaks.
                if e.ty.is_string() && e.strength == Coercibility::Literal {
                    e.strength = Coercibility::System;
                }
                e
            }

            A::And(list) => logic(ExprKind::And, list.iter().map(|e| {
                self.stands = if stands == Stands::Not { Stands::Turned } else { stands };
                self.truth(e)
            }).collect::<Bound<_>>()?),
            // (`NOT (a OR b)` is `NOT a AND NOT b`.)
            A::Or(list) => logic(or, list.iter().map(|e| {
                self.stands = if stands == Stands::Itself { Stands::Part } else { stands };
                self.truth(e)
            }).collect::<Bound<_>>()?),
            A::Not(a) => {
                self.stands = stands.turned();
                self.not(a)?
            }
            A::Unary { op: UnaryOp::Neg, expr } => match &expr.kind {
                // The one integer whose positive half doesn't fit.
                A::Literal(Literal::Int(n)) if *n == 1 << 63 => typing::constant(Value::Int(i64::MIN), typing::int_type(20)),
                A::Literal(Literal::Int(n)) if *n < 1 << 63 => typing::constant(Value::Int(-(*n as i64)), typing::int_type(digits(*n) + 1)),
                _ => {
                    let a = self.open_operands(&[expr], wanted, params::double(), By::First)?;
                    self.types.call("neg", a)?
                }
            },
            A::Unary { op: UnaryOp::BitNot, expr } => {
                let a = self.expr(expr)?;
                self.types.call("~", vec![a])?
            }
            A::Binary { op, left, right } => match comparison(*op) {
                Some(op) => self.compare(op, left, right)?,
                None => {
                    let both = [&**left, &**right];
                    let args = match op {
                        BinaryOp::Xor => vec![self.truth(left)?, self.truth(right)?],
                        BinaryOp::Shl | BinaryOp::Shr => vec![self.expr(left)?, self.expr_as(right, &params::whole(false))?],
                        BinaryOp::BitOr | BinaryOp::BitAnd | BinaryOp::BitXor => { let (a, b) = self.pair(left, right)?; vec![a, b] }
                        BinaryOp::IntDiv => self.open_operands(&both, wanted, params::whole(false), By::First)?,
                        // A quotient's digits are by those its operands have.
                        BinaryOp::Div => self.keeping(true, |s| s.open_operands(&both, wanted, params::double(), By::First))?,
                        _ => self.open_operands(&both, wanted, params::double(), By::First)?,
                    };
                    self.types.call(operator(*op), args)?
                }
            },
            A::Quantified { op, all, left, query } => {
                let op = comparison(*op).ok_or_else(|| Error::unsupported("this operator before ANY or ALL"))?;
                match (op, all) {
                    // `NOT IN`.
                    (Compare::Ne, true) => negate(self.quantified(Compare::Eq, false, left, query, true, stands.turned())?, true),
                    _ => self.quantified(op, *all, left, query, false, stands)?,
                }
            }
            A::InQuery { expr, query, not } => {
                let found = self.quantified(Compare::Eq, false, expr, query, *not, if *not { stands.turned() } else { stands })?;
                negate(found, *not)
            }
            A::IsNull { expr, not } => {
                let a = self.expr(expr)?;
                // (What is never NULL isn't worked out for this, and gives no variable its value.)
                let known = !a.nullable && plan::assign(std::slice::from_ref(&a));
                negate(sure(if known { ExprKind::Const(Value::Int(0)) } else { ExprKind::IsNull(Box::new(a)) }), *not)
            }
            A::IsTruth { expr, value, not } => {
                self.stands = match value {
                    Some(true) if stands == Stands::Itself && !*not => stands,
                    Some(true) => Stands::Part,
                    // (`a IS NOT FALSE` is `(NOT a) IS NOT TRUE`.)
                    Some(false) if *not => Stands::Turned,
                    _ => Stands::Within,
                };
                let a = Box::new(self.truth(expr)?);
                negate(sure(match value {
                    Some(true) => ExprKind::IsTrue(a),
                    Some(false) => ExprKind::IsFalse(a),
                    None => ExprKind::IsNull(a),
                }), *not)
            }
            A::Between { expr, low, high, not } => {
                let text = Type::varchar(0, self.types.env.collation);
                self.sits = Sits::Several;
                let Ok([mut a, mut l, mut h]) = <[Expr; 3]>::try_from(self.operands(&[expr, low, high], text, if matches!(expr.kind, A::UserVar(_)) { By::Together } else { By::First })?) else { unreachable!("three") };
                self.literals((expr, &mut a), (low, &mut l), Beside::Between)?;
                self.literals((expr, &mut a), (high, &mut h), Beside::Between)?;
                self.numbers_fit((expr, &a), &[(low, &l), (high, &h)])?;
                if let (A::Column(c), Kind::Timestamp) = (&itself(expr).kind, a.ty.kind) && (l.ty.is_numeric() || h.ty.is_numeric()) {
                    for (written, e) in [(low, &l), (high, &h)] {
                        if !matches!(written.kind, A::UserVar(_) | A::Param(_) | A::Column(_)) {
                            self.types.bound_fits(e, &c.name.name)?;
                        }
                    }
                }
                negate(self.types.between(a, l, h)?, *not)
            }
            A::InList { expr, list, not } => {
                let turned = std::mem::take(&mut self.turned);
                let once = match &expr.kind {
                    A::Row(l) => self.rows_once(l, list, *not || turned)?,
                    _ => None,
                };
                let found = if let Some(found) = once {
                    found
                } else if let A::Row(_) = expr.kind {
                    let mut pairs = Vec::with_capacity(list.len());
                    for r in list {
                        let e = self.compare_in(Compare::Eq, expr, r, true)?;
                        // (One row alone too: what is no year or no DECIMAL.)
                        if let (ExprKind::Refused(what), false) = (&e.kind, *not || turned) {
                            return Err(Error::new(1292, what.to_string()).into());
                        }
                        pairs.push(e);
                    }
                    if pairs.len() == 1 { pairs.into_iter().next().unwrap() } else { logic(or, pairs) }
                } else {
                    let text = Type::varchar(0, self.types.env.collation);
                    let all: Vec<&ast::Expr> = std::iter::once(&**expr).chain(list).collect();
                    self.sits = if list.len() == 1 { Sits::One } else { Sits::Several };
                    let mut bound = self.operands(&all, text, By::First)?;
                    let mut a = bound.remove(0);
                    // Among numbers a text that is none is an error only when a row gets to it.
                    let texts = bound.iter().all(|e| e.ty.is_string() && matches!(e.kind, ExprKind::Const(_)));
                    let at = if list.len() == 1 { Beside::One } else if texts { Beside::Several } else { Beside::Between };
                    // With a number among them, a text that is no date or time is an error of the row that gets to it.
                    let later = a.ty.is_temporal() && bound.iter().any(|e| e.ty.is_numeric());
                    for (e, written) in bound.iter_mut().zip(list) {
                        match self.literals((expr, &mut a), (written, e), at) {
                            Err(Fail::Error(x)) if later && x.code == 1292 && self.types.env.writing => e.kind = ExprKind::Refused(x.message.to_string().into()),
                            said => said?,
                        }
                    }
                    // (With a text among them they are numbers; and with a value that is sent, whatever it is.)
                    if bound.iter().all(|e| e.ty.is_numeric() || e.ty.kind == Kind::Null) && !list.iter().any(|e| matches!(e.kind, A::Param(_))) {
                        self.numbers_fit((expr, &a), &list.iter().zip(&bound).collect::<Vec<_>>())?;
                    }
                    let e = self.types.in_list(a, bound)?;
                    if let [one] = &list[..] {
                        self.is_sent(&e, [expr, one]);
                    }
                    e
                };
                negate(found, *not)
            }
            A::Like { expr, pattern, escape, not } => {
                let mut args = vec![self.expr(expr)?, self.expr(pattern)?];
                if let Some(e) = escape {
                    args.push(self.expr(e)?);
                }
                negate(self.types.call("like", args)?, *not)
            }
            A::MemberOf { value, array } => {
                let args = vec![self.expr(value)?, self.expr(array)?];
                self.types.call("member of", args)?
            }
            A::Row(_) => return Err(one_column().into()),
            // `(SELECT x)` is x, as the server has it: a constant in one stands beside a column as it is.
            A::Subquery(q) if alone(q).is_some() => self.expr(alone(q).expect("just asked"))?,
            A::Subquery(q) => {
                let (n, columns) = self.subquery(q)?;
                if columns.len() != 1 {
                    return Err(one_column().into());
                }
                self.types.text(Expr { strength: columns[0].strength, ..typing::of(ExprKind::Scalar(n), columns[0].ty.clone().calculated(), true) })?
            }
            A::Exists(q) => {
                self.exists = if self.asks_anew() || matches!(stands, Stands::Part | Stands::Turned) { Stands::Within } else { stands };
                self.which = true;
                let found = self.subquery(q);
                self.exists = Stands::Within;
                let (n, _) = found?;
                let asked = &mut self.block().subqueries[n].query;
                if let Some(root) = asked.root.any_row(asked.columns.len()) {
                    *asked = Arc::new(Query { root, plain: None, ..Query::clone(asked) });
                }
                sure(ExprKind::Exists(n))
            }
            A::Case { operand, whens, otherwise } => {
                let around = std::mem::replace(&mut self.skipped, true);
                let bound = self.cases(operand.as_deref(), whens, otherwise.as_deref(), wanted);
                self.skipped = around;
                let (mut of, mut made, last) = bound?;
                if let (Some(written), Some(o)) = (operand, &mut of) {
                    for ((e, _), (when, _)) in made.iter_mut().zip(whens) {
                        self.literals((written, o), (when, e), Beside::Between)?;
                    }
                }
                self.types.case(of, made, last)?
            }

            A::Cast { array: true, .. } => return Err(Error::unsupported("CAST-ing data to array of values").into()),
            A::Cast { at_zone: Some(_), .. } => return Err(Error::unsupported("AT TIME ZONE").into()),
            A::Cast { expr, ty: written, .. } => {
                let mut a = self.cast_operand(expr, written)?;
                let mut ty = self.types.cast_type(written)?;
                // (The DOUBLE that a variable is given here is cut.)
                if matches!(expr.kind, A::AssignUserVar { .. }) && a.ty.is_real() && ty.is_integer() {
                    a = self.types.call("truncate", vec![a, typing::constant(Value::Int(0), Type::int(Kind::BigInt, false))])?;
                }
                // (A new table's column is as wide as what is cast, if no length is said.)
                if self.makes_columns && ty.length == u32::MAX && !a.ty.is_blob() && a.ty.kind != Kind::Json {
                    let bytes = if ty.is_binary() && (a.ty.is_string() || matches!(a.ty.kind, Kind::Enum | Kind::Set)) { a.ty.charset().max_len() } else { 1 };
                    // (A DOUBLE column's text has up to 24 characters, for which MySQL's new column of 22 is too short.)
                    let width = if a.ty.is_real() { cast::real_width(&a.ty) as u32 } else { cast::text_width(&a.ty) };
                    ty = Type::varchar(width.saturating_mul(bytes), ty.collation);
                }
                // (Also to the type it has: a quotient has no more digits than that says then.)
                if a.ty == ty {
                    self.cut(&mut a);
                }
                // (`BINARY(n)` fills up with zero bytes, as a column of that type does, and is a VARBINARY then.)
                if let ast::CastType::Binary(Some(_)) = written {
                    a = self.types.cast(a, Type { kind: Kind::Char, ..ty.clone() })?;
                }
                self.types.cast(a, ty)?
            }
            A::ConvertUsing { expr, charset } => {
                let a = self.expr(expr)?;
                let cs = typing::charset(&charset.name)?;
                self.types.convert(a, Collation::default_of(cs))?
            }
            A::Collate { expr, collation } => {
                let a = self.expr(expr)?;
                self.types.collate(a, Collation::by_name(&collation.name)?)?
            }

            A::DateAdd { date, amount, unit, subtract } => {
                let (d, n) = (self.expr_as(date, &Type::new(Kind::Date))?, self.amount(amount, *unit)?);
                self.types.with_unit(if *subtract { "date_sub" } else { "date_add" }, *unit, vec![d, n])?
            }
            A::TimestampDiff { unit, from, to } => {
                let args = vec![self.expr(from)?, self.expr(to)?];
                self.types.with_unit("timestampdiff", *unit, args)?
            }
            A::Extract { unit, expr } => {
                let a = self.expr(expr)?;
                self.types.with_unit("extract", *unit, vec![a])?
            }
            A::GetFormat { kind, locale } => {
                let l = self.expr(locale)?;
                self.types.call("get_format", vec![self.word(match kind {
                    ast::FormatKind::Date => "DATE",
                    ast::FormatKind::Time => "TIME",
                    ast::FormatKind::DateTime => "DATETIME",
                }), l])?
            }
            A::Trim { side, remove, expr } => {
                let mut args = vec![self.expr(expr)?];
                if let Some(r) = remove {
                    args.push(self.expr(r)?);
                }
                self.types.call(match side {
                    ast::TrimSide::Both => "trim",
                    ast::TrimSide::Leading => "ltrim",
                    ast::TrimSide::Trailing => "rtrim",
                }, args)?
            }
            A::Char { args, charset } => {
                let args = self.exprs(args)?;
                let made = self.types.call("char", args)?;
                match charset {
                    Some(c) => self.types.convert(made, Collation::default_of(typing::charset(&c.name)?))?,
                    None => made,
                }
            }
            A::WeightString { expr, cast: None } => {
                let a = self.expr(expr)?;
                self.types.call("weight_string", vec![a])?
            }
            A::WeightString { .. } => return Err(Error::unsupported("WEIGHT_STRING with AS").into()),
            A::Match { columns, against, mode } => self.matching(columns, against, *mode)?,
            A::JsonValue(j) => self.json_value(j)?,
            A::Values(name) => {
                // (Said each time it runs.)
                if !self.settings.text.0.is_empty() {
                    self.notes.insert(e.span.start, (1287, crate::old::VALUES.into()));
                }
                self.new_row(name)?
            }
            A::Default(Some(name)) => self.default_of(name)?,
            A::Default(None) => return Err(Error::unsupported("DEFAULT here").into()),

            A::Func { name, args } => {
                if name.schema.is_none() && name.name.name.eq_ignore_ascii_case("grouping") {
                    return self.grouping(args);
                }
                // `a || b` begins where `a` does. It can only be NULL when they can, which CONCAT() doesn't say.
                let bars = name.name.name == "concat" && args.len() == 2 && e.span.end > 0 && args[0].span.start == e.span.start;
                let mut e = self.function(name, args, wanted)?;
                if bars {
                    match &e.kind {
                        ExprKind::Const(v) => e.nullable = v.is_null(),
                        ExprKind::Call { args, .. } => e.nullable = args.iter().any(|a| a.nullable),
                        _ => {}
                    }
                }
                e
            }
            A::Aggregate(a) => self.aggregate(a)?,
            A::Window(w) => self.window_call(w)?,
        })
    }

    /// `GROUPING(a, b)`: which of WITH ROLLUP's keys a row sums over.
    fn grouping(&mut self, args: &[ast::Expr]) -> Bound<Expr> {
        let b = self.block();
        if b.phase != Phase::Group || !b.rollup {
            return Err(Error::new(1111, "Invalid use of group function").into());
        }
        let mut keys = Vec::with_capacity(args.len());
        for (n, a) in args.iter().enumerate() {
            let key = self.during("field list", Phase::Input, |s| s.expr(a))?;
            let Some(at) = self.block().keys.iter().position(|k| *k == key) else {
                return Err(Error::new(3602, format!("Argument #{} of GROUPING function is not in GROUP BY", n + 1)).into());
            };
            keys.push(at);
        }
        if keys.is_empty() || keys.len() > 64 {
            return Err(Error::new(1582, "Incorrect parameter count in the call to native function 'grouping'").into());
        }
        let ty = Type::new(Kind::BigInt);
        let b = self.block();
        let made = plan::Aggregate { func: None, grouping: keys, distinct: false, args: vec![], order: vec![], separator: vec![], ty: ty.clone() };
        let n = b.keys.len() + b.aggregate(made);
        Ok(typing::column(n, ty, false))
    }

    /// `MATCH (columns) AGAINST (text)`
    fn matching(&mut self, columns: &[ast::ColumnName], against: &ast::Expr, mode: ast::MatchMode) -> Bound<Expr> {
        let clause = self.block().clause;
        let text = self.during(clause, Phase::Input, |s| s.expr(against))?;
        if text.any(&mut |e| matches!(e.kind, ExprKind::Slot(_) | ExprKind::Outer(..) | ExprKind::Scalar(_))) {
            return Err(Error::new(1210, "Incorrect arguments to AGAINST").into());
        }
        let none = || Error::new(1191, "Can't find FULLTEXT index matching the column list");
        let b = self.blocks.last().unwrap();
        let mut at = None;
        let mut asked = Vec::with_capacity(columns.len());
        for c in columns {
            let (t, n) = find(b, c, clause)?.ok_or_else(|| unknown_column(c, clause))?;
            self.may_read(&b.tables[t], n)?;
            let source = b.tables[t].columns[n].source.as_ref().filter(|_| at.is_none_or(|a| a == t)).ok_or_else(none)?;
            at = Some(t);
            asked.push(source.table.columns[source.column].id);
        }
        let t = &b.tables[at.ok_or_else(none)?];
        let table = t.columns[0].source.as_ref().ok_or_else(none)?.table.clone();
        let its = |i: &crate::catalog::Index| {
            i.kind == crate::catalog::IndexKind::FullText && i.parts.len() == asked.len() && i.parts.iter().all(|p| asked.contains(&p.column))
        };
        let index = table.indexes.iter().position(its).ok_or_else(none)?;
        let search = Arc::new(crate::fulltext::Search { table, first_slot: t.first_slot, index, against: text, mode });
        let b = self.block();
        let search = match b.searches.iter().find(|s| **s == search) {
            Some(s) => s.clone(),
            None => {
                b.searches.push(search.clone());
                search
            }
        };
        let key = *b.row_keys.entry(search.first_slot).or_insert_with(|| {
            b.width += 1;
            b.width - 1
        });
        let key = typing::column(key, Type::varchar(3072, Collation::BINARY), true);
        let ty = Type::double();
        let rank = typing::of(ExprKind::Match(Box::new(key), search), ty.clone(), false);
        if b.phase != Phase::Group {
            return Ok(rank);
        }
        let first = plan::Aggregate { func: None, grouping: vec![], distinct: false, args: vec![rank], order: vec![], separator: vec![], ty: ty.clone() };
        let n = b.keys.len() + b.aggregate(first);
        Ok(typing::column(n, ty, true))
    }

    /// `DEFAULT(column)`
    fn default_of(&mut self, name: &ast::ColumnName) -> Bound<Expr> {
        self.column(name)?;
        let Some(s) = self.source(name) else { return Err(Error::unsupported("DEFAULT() of this column").into()) };
        let c = &s.table.columns[s.column];
        let ty = c.ty.to_type()?;
        let mut env = self.types.env.clone();
        let value = match &c.default {
            Some(DefaultValue::Text { .. }) => crate::dml::text_default(c, &ty, &mut env)?,
            Some(DefaultValue::Expr(_)) => return Err(Error::new(3773, "DEFAULT function cannot be used with default value expressions").into()),
            Some(DefaultValue::Null | DefaultValue::Now(_)) => Value::Null,
            None if c.generated.is_some() && c.nullable => Value::Null,
            None => return Err(Error::new(1364, format!("Field '{}' doesn't have a default value", c.name)).into()),
        };
        Ok(typing::of(ExprKind::Const(value), ty, true))
    }

    /// CASE's parts. What it answers is bound first where there are parameters: it may be open.
    #[allow(clippy::type_complexity)]
    fn cases(&mut self, operand: Option<&ast::Expr>, whens: &[(ast::Expr, ast::Expr)], otherwise: Option<&ast::Expr>, wanted: Option<Type>) -> Bound<(Option<Expr>, Vec<(Expr, Expr)>, Option<Expr>)> {
        if !self.has_params {
            let of = operand.map(|o| self.keeping(false, |s| s.expr(o))).transpose()?;
            let asked = |s: &mut Self, a| s.keeping(false, |s| if operand.is_some() { s.expr(a) } else { s.truth(a) });
            let made = whens.iter().map(|(a, b)| Ok((asked(self, a)?, self.expr(b)?))).collect::<Bound<Vec<_>>>()?;
            return Ok((of, made, otherwise.map(|o| self.expr(o)).transpose()?));
        }
        let text = Type::varchar(0, self.types.env.collation);
        // (Before a variable that has no type yet is given a value in one of the answers.)
        let first = if self.opened { Some(self.asked(operand, whens, text.clone())?) } else { None };
        let answers: Vec<&ast::Expr> = whens.iter().map(|(_, b)| b).chain(otherwise).collect();
        self.sits = self.judged(Sits::Among);
        let mut answers = self.open_operands(&answers, wanted, text.clone(), By::Choice)?;
        if let Some(beside_text) = self.looks_up.take() {
            params::looked_up(answers.iter_mut(), beside_text, self.types.env.collation);
        }
        self.hands_out = false;
        let last = if otherwise.is_some() { answers.pop() } else { None };
        let (of, asked) = match first {
            Some(all) => all,
            None => self.asked(operand, whens, text)?,
        };
        Ok((of, asked.into_iter().zip(answers).collect(), last))
    }

    /// What a CASE asks.
    fn asked(&mut self, operand: Option<&ast::Expr>, whens: &[(ast::Expr, ast::Expr)], text: Type) -> Bound<(Option<Expr>, Vec<Expr>)> {
        let Some(o) = operand else {
            return Ok((None, whens.iter().map(|(a, _)| self.keeping(false, |s| s.truth(a))).collect::<Bound<Vec<_>>>()?));
        };
        self.sits = self.judged(Sits::Among);
        let list: Vec<_> = std::iter::once(o).chain(whens.iter().map(|(a, _)| a)).collect();
        let mut all = self.keeping(false, |s| s.operands(&list, text, By::First))?;
        Ok((Some(all.remove(0)), all))
    }

    /// NOT, and what the server makes of it: the comparison turned round has the same NULLs.
    fn not(&mut self, a: &ast::Expr) -> Bound<Expr> {
        self.turned = matches!(&a.kind, ast::ExprKind::InList { expr, .. } if matches!(expr.kind, ast::ExprKind::Row(_)));
        let mut a = self.truth(a)?;
        self.turned = false;
        // `NOT (a IN (SELECT …))` is `NOT IN`.
        if let ExprKind::Quantified { op: Compare::Eq, all: false, query, words, .. } = &mut a.kind && self.block().subqueries[*query].query.columns[0].ty.kind != Kind::Decimal {
            *words = plan::Words::Never;
        }
        Ok(negate(a, true))
    }

    /// In a block's groups: an expression that is a key as a whole. Columns find theirs by slot.
    fn group_key(&mut self, e: &ast::Expr) -> Bound<Option<Expr>> {
        let b = self.block();
        if b.phase == Phase::Group && !b.collecting && let Some((_, n)) = b.item_keys.iter().find(|(at, _)| *at == (e.span.start, e.span.end)) {
            let k = &b.keys[*n];
            return Ok(Some(Expr { kind: ExprKind::Slot(*n), ty: k.ty.clone(), nullable: k.nullable || b.rollup, strength: k.strength }));
        }
        if b.phase != Phase::Group || b.keys.iter().all(|k| matches!(k.kind, ExprKind::Slot(_))) {
            return Ok(None);
        }
        if matches!(e.kind, ast::ExprKind::Column(_) | ast::ExprKind::Literal(_)) || !walk::is_plain(e) {
            return Ok(None);
        }
        let clause = b.clause;
        // No key either, where it names an item that holds a query: that would be bound once more, and be another one.
        if matches!(clause, "having clause" | "order clause") && !b.made.is_empty() {
            let queried = |c: &ast::ColumnName| c.table.is_none() && b.made.iter().any(|(n, ..)| same_name(&b.aliases[*n].0, &c.name.name));
            if walk::any(e, &mut |e| matches!(&e.kind, ast::ExprKind::Column(c) if queried(c))) {
                return Ok(None);
            }
        }
        // A name of an enclosing block, or none: it isn't a key then, and is an error soon enough.
        let input = match self.during(clause, Phase::Input, |s| s.expr(e)) {
            Ok(input) => input,
            Err(Fail::Error(_)) => return Ok(None),
            Err(missing) => return Err(missing),
        };
        let at = self.block().keys.iter().position(|k| *k == input);
        let nullable = input.nullable || self.block().rollup;
        Ok(at.map(|n| Expr { kind: ExprKind::Slot(n), nullable, ..input }))
    }

    pub(super) fn literal(&self, l: &Literal) -> Bound<Expr> {
        let text = |v: &Bytes, c: Collation| {
            typing::constant(Value::Bytes(Text::whole(v.clone())), Type::varchar(c.charset().chars(v) as u32, c))
        };
        let of = |c: &Option<Ident>, none: Collation| -> Bound<Collation> {
            Ok(match c {
                Some(c) => Collation::default_of(typing::charset(&c.name)?),
                None => none,
            })
        };
        Ok(match l {
            Literal::Null => typing::constant(Value::Null, Type::new(Kind::Null)),
            Literal::Bool(b) => typing::constant(Value::bool(*b), typing::int_type(1)),
            Literal::Int(n) => match i64::try_from(*n) {
                Ok(i) => typing::constant(Value::Int(i), typing::int_type(digits(*n) + 1)),
                Err(_) => typing::constant(Value::UInt(*n), Type::int(Kind::BigInt, true)),
            },
            Literal::Decimal(s) => {
                let (d, _) = Decimal::parse(s.as_bytes()).ok_or_else(|| Error::new(1367, format!("Illegal DECIMAL '{s}' value found during parsing")))?;
                let scale = d.scale();
                let ty = Type::decimal((d.int_digits() + scale as u32).max(1), scale);
                typing::constant(Value::Decimal(d), ty)
            }
            Literal::Float(s) => {
                let v = s.parse().map_err(|_| Error::new(1367, format!("Illegal double '{s}' value found during parsing")))?;
                typing::constant(Value::Real(v), Type { length: s.len() as u32, ..Type::double() })
            }
            Literal::String { value, charset: None } => {
                // The statement is UTF-8, its strings are in the connection's character set. Bytes that
                // are no text (a file in an INSERT) stay as they are.
                let c = self.types.env.collation;
                match (c.charset(), std::str::from_utf8(value)) {
                    (Charset::Utf8mb4 | Charset::Binary, _) | (_, Err(_)) => text(value, c),
                    (cs, Ok(s)) => {
                        // (A long one's bytes were counted once, and now there are others.)
                        self.settings.grown.add(if s.len() > 4 << 10 { s.len() } else { 0 })?;
                        text(&Bytes::from(cs.encode(s)), c)
                    }
                }
            }
            Literal::String { value, charset } => {
                let c = of(charset, self.types.env.collation)?;
                if c.charset().valid_len(value) < value.len() {
                    let hex: String = value.iter().take(6).map(|b| format!("{b:02X}")).collect();
                    return Err(Error::new(1300, format!("Invalid {} character string: '{hex}'", c.charset().name())).into());
                }
                text(value, c)
            }
            Literal::Hex { value, charset: None } | Literal::Bit { value, charset: None, .. } => {
                typing::constant(Value::Bytes(Text::whole(value.clone())), Type::bits_literal(value.len() as u32, matches!(l, Literal::Hex { .. })))
            }
            Literal::Hex { value, charset } | Literal::Bit { value, charset, .. } => text(value, of(charset, Collation::BINARY)?),
            Literal::Temporal { kind, value } => self.types.temporal(*kind, value)?,
        })
    }

    fn word(&self, w: &str) -> Expr {
        typing::constant(Value::str(w), Type::varchar(w.len() as u32, Collation::DEFAULT))
    }

    /// `a op b`, where both may be rows.
    fn compare(&mut self, op: Compare, a: &ast::Expr, b: &ast::Expr) -> Bound<Expr> {
        self.compare_in(op, a, b, false)
    }

    /// `(a, b) IN ((c, d), …)`, all of it bound once: on either side may stand another one, which would be bound twice for
    /// each level otherwise. Where a or b isn't a small thing, or not the same each time, it is evaluated once for a row.
    ///
    /// What doesn't fit among several rows ends a strict change before it reads one; for `NOT IN` where a row gets there.
    fn rows_once(&mut self, left: &[ast::Expr], list: &[ast::Expr], not: bool) -> Bound<Option<Expr>> {
        let rows: Vec<&Vec<ast::Expr>> = list.iter().filter_map(|r| if let ast::ExprKind::Row(r) = &r.kind { Some(r) } else { None }).filter(|r| r.len() == left.len()).collect();
        // (What isn't such a row is an error, which the usual way says.)
        if list.len() < 2 || rows.len() < list.len() {
            return Ok(None);
        }
        // By column: a parameter has the type of what stands beside it, in whichever row.
        let mut bound = Vec::with_capacity(left.len());
        let mut columns = Vec::with_capacity(left.len());
        for (n, l) in left.iter().enumerate() {
            let all: Vec<&ast::Expr> = std::iter::once(l).chain(rows.iter().map(|r| &r[n])).collect();
            let text = Type::varchar(0, self.types.env.collation);
            self.sits = Sits::Several;
            let mut its = self.operands(&all, text, By::First)?.into_iter();
            bound.push(its.next().expect("the left side"));
            columns.push(its);
        }
        if crate::bounds::doubles() {
            return Ok(None);
        }
        let light = left.iter().all(walk::is_plain) && bound.iter().all(Expr::is_light);
        let mut made = Vec::with_capacity(rows.len());
        for r in rows {
            let mut its = Vec::with_capacity(r.len());
            for (((a, x), b), column) in left.iter().zip(&bound).zip(r).zip(&mut columns) {
                let mut y = column.next().expect("one for each row");
                let sent = matches!(y.kind, ExprKind::Refused(_));
                self.types.time_fits(&mut y, x);
                // Only a constant becomes another one by what it stands beside. For anything else its type is enough.
                let own = light || matches!(x.kind, ExprKind::Const(_));
                let mut beside = if own { x.clone() } else { typing::column(0, x.ty.clone(), x.nullable) };
                match self.literals((a, &mut beside), (b, &mut y), Beside::Several) {
                    Err(Fail::Error(e)) if not && e.code == 1292 => y.kind = ExprKind::Refused(e.message.to_string().into()),
                    said => said?,
                }
                self.types.among_rows(&mut y, x);
                if let (ExprKind::Refused(what), false, false) = (&y.kind, sent, not) {
                    return Err(Error::new(1292, what.to_string()).into());
                }
                its.push((own.then_some(beside), y));
            }
            made.push(its);
        }
        if let Some(e) = typing::Typing::refused(made.iter().flatten().map(|(_, y)| y)) {
            return Ok(Some(e));
        }
        if light {
            let one = |r: Vec<(Option<Expr>, Expr)>| self.types.compare_rows(Compare::Eq, r.into_iter().map(|(x, y)| (x.expect("its own"), y)).collect(), true);
            return Ok(Some(logic(or, made.into_iter().map(one).collect::<Result<_, _>>()?)));
        }
        Ok(Some(self.types.in_rows(bound, made)?))
    }

    fn compare_in(&mut self, op: Compare, a: &ast::Expr, b: &ast::Expr, listed: bool) -> Bound<Expr> {
        use ast::ExprKind as A;
        match (&a.kind, &b.kind) {
            (A::Row(l), A::Row(r)) => {
                if l.len() != r.len() {
                    return Err(Error::new(1241, format!("Operand should contain {} column(s)", l.len())).into());
                }
                let mut pairs = l.iter().zip(r).map(|(x, y)| { self.sits = if listed { Sits::Several } else { Sits::One }; self.pair(x, y) }).collect::<Bound<Vec<_>>>()?;
                let at = if listed { Beside::Several } else { Beside::One };
                for ((x, y), (a, b)) in pairs.iter_mut().zip(l.iter().zip(r)) {
                    self.literals((a, x), (b, y), at)?;
                    if listed && (x.ty.kind == Kind::Decimal || matches!(&y.kind, ExprKind::Const(Value::Bytes(t)) if x.ty.kind == Kind::Year && !t.trim_ascii().is_empty())) {
                        self.types.among_rows(y, x);
                    }
                }
                Ok(self.types.compare_rows(op, pairs, listed)?)
            }
            // A row beside a subquery of one row: `= ANY` says the same but for two rows (1242).
            (A::Row(l), _) | (_, A::Row(l)) if !matches!((&a.kind, &b.kind), (A::Subquery(_), _) | (_, A::Subquery(_))) => {
                Err(Error::new(1241, format!("Operand should contain {} column(s)", l.len())).into())
            }
            (A::Row(_), _) | (_, A::Row(_)) => Err(Error::unsupported("a row compared with a subquery").into()),
            _ => {
                self.sits = Sits::One;
                let (mut x, mut y) = self.pair(a, b)?;
                self.literals((a, &mut x), (b, &mut y), Beside::One)?;
                self.numbers_fit((a, &x), &[(b, &y)])?;
                self.numbers_fit((b, &y), &[(a, &x)])?;
                // A parameter that is no date or no time is NULL to all but this: it isn't the same as one either.
                let none = |e: &ast::Expr, x: &Expr| matches!((&e.kind, &x.kind), (A::Param(n), ExprKind::Const(Value::Null)) if self.params.get(*n as usize).is_some_and(|(v, _)| !v.is_null()));
                let never = op == Compare::NullSafeEq && (none(a, &x) || none(b, &y));
                let e = self.types.compare(op, x, y)?;
                self.is_sent(&e, [a, b]);
                Ok(if never { Expr { kind: ExprKind::Const(Value::Int(0)), ..e } } else { e })
            }
        }
    }

    /// `e` compares these two. A constant in it that the statement doesn't say decides nothing ([`super::depends`]): the server refuses
    /// `WHERE id = ?` when it is prepared.
    fn is_sent(&mut self, e: &Expr, of: [&ast::Expr; 2]) {
        use ast::ExprKind as A;
        let constant = matches!(&e.kind, ExprKind::Compare(Compare::Eq, a, b, _) if [a, b].iter().any(|e| matches!(e.kind, ExprKind::Const(_))));
        if constant && of.into_iter().any(|e| walk::any(e, &mut |e| match &e.kind {
            A::Param(_) | A::UserVar(_) | A::AssignUserVar { .. } | A::SystemVar { .. } => true,
            A::Column(c) => self.is_local(c),
            _ => false,
        })) {
            self.block().sent.push(e.clone());
        }
    }

    /// What is said of a constant beside another expression, of either of two. The values of parameters and of a
    /// program's variables are constants here too, and none that the statement says.
    fn literals(&self, a: (&ast::Expr, &mut Expr), b: (&ast::Expr, &mut Expr), at: Beside) -> Bound<()> {
        let local = |e: &ast::Expr| matches!(&e.kind, ast::ExprKind::Column(c) if self.is_local(c));
        let said = |e: &ast::Expr| !matches!(e.kind, ast::ExprKind::Param(_)) && !local(e);
        let column = |e: &ast::Expr| match &itself(e).kind {
            ast::ExprKind::Column(c) if !local(itself(e)) => Some(c.name.name.clone()),
            _ => None,
        };
        if said(a.0) {
            self.types.literal(a.1, b.1, column(b.0).as_deref(), at)?;
        }
        if said(b.0) {
            self.types.literal(b.1, a.1, column(a.0).as_deref(), at)?;
        }
        // (Nor is a text that is computed.)
        let written = |e: &ast::Expr| matches!(itself(e).kind, ast::ExprKind::Literal(_) | ast::ExprKind::Param(_));
        if !written(a.0) {
            self.types.variable(a.1, b.1);
        }
        if !written(b.0) {
            self.types.variable(b.1, a.1);
        }
        let sent = |e: &ast::Expr| at == Beside::One && matches!(e.kind, ast::ExprKind::Param(_));
        self.types.as_counted(a.1, b.1, sent(a.0));
        self.types.as_counted(b.1, a.1, sent(b.0));
        Ok(())
    }

    /// [`Typing::number_fits`], of what is written beside a column: a variable's number is nobody's mistake, and one that is
    /// sent was looked at.
    fn numbers_fit(&self, column: (&ast::Expr, &Expr), others: &[(&ast::Expr, &Expr)]) -> Bound<()> {
        let ast::ExprKind::Column(c) = &itself(column.0).kind else { return Ok(()) };
        for (written, e) in others {
            if !matches!(written.kind, ast::ExprKind::UserVar(_) | ast::ExprKind::Param(_) | ast::ExprKind::Column(_)) {
                self.types.number_fits(e, column.1, Some(&c.name.name))?;
            }
        }
        Ok(())
    }

    /// `not`: of `NOT IN`. What a strict change makes of a text there that is no number, beside a column of numbers: MySQL
    /// makes a key of it (0, if it says none), and compares it with the rows that have it. It has one where the column has an
    /// index, and always for `NOT IN`.
    fn quantified(&mut self, op: Compare, all: bool, left: &ast::Expr, query: &ast::Query, not: bool, stands: Stands) -> Bound<Expr> {
        let takes_away = super::query::takes_away(&query.body);
        // One value: any of it and all of it are the same.
        if let (Some(one), false) = (alone(query), matches!(left.kind, ast::ExprKind::Row(_))) {
            return self.compare(op, left, one);
        }
        let written = match &left.kind {
            ast::ExprKind::Row(l) => l.iter().collect(),
            _ => vec![left],
        };
        let mut left = Vec::with_capacity(written.len());
        for e in &written {
            left.push(match self.half(e) {
                Ok(e) => Some(e),
                Err(Fail::Open(_)) => None,
                Err(e) => return Err(e),
            });
        }
        // (A table of its own is made of one.)
        let is_union = !matches!(query.body, ast::QueryBody::Select(_));
        // Of `= ANY` and `<> ALL`: see `digits`.
        // (What reads no row MySQL takes into the subquery, but not in the select list of a table.)
        let b = self.block();
        let reads = |e: &ast::Expr| walk::any(e, &mut |e| matches!(e.kind, ast::ExprKind::Column(_)));
        let is_open_and_reads = left.iter().zip(&written).any(|(e, w)| e.is_none() && reads(w));
        let is_fixed = (b.clause != "field list" || b.tables.is_empty()) && !is_open_and_reads && left.iter().flatten().all(|e| e.slots().is_empty() && !e.any(&mut |e| matches!(e.kind, ExprKind::Outer(..))));
        let (is_found, anew) = (op == Compare::Eq && !all, is_union || is_fixed || self.asks_anew());
        (self.unwritten, self.which) = (is_found && anew, true);
        let valued = self.valued;
        let (query, columns) = self.subquery(query)?;
        // An ordering in a condition, over a subquery that reads no row of this statement: MySQL compares with the greatest or the least it finds.
        let by_extreme = !matches!(op, Compare::Eq | Compare::Ne) && !valued && self.block().subqueries[query].free && self.block().clause != "field list";
        let (reads_only, row_by_row) = (self.only_reads(), self.asks_anew());
        let its = &mut self.block().subqueries[query];
        // (A row by its key: that is a join.)
        let itself = stands == Stands::Itself && !its.query.gathers;
        let joins = is_found && !anew && itself && (its.query.by_key || its.query.otherwise);
        let hashed = joins && !its.query.by_key && reads_only;
        its.shown = is_found && !anew && !joins && (its.once || itself);
        // (A UNION with an arm that isn't a DECIMAL, or was sent as one, writes nothing down at all.)
        let calculated = is_union || columns.iter().any(|c| c.ty.kind == Kind::Decimal);
        let of_shown = is_union && by_extreme && columns.iter().any(|c| c.ty.kind == Kind::Decimal && !c.ty.is_widest());
        if is_found && !its.shown && calculated {
            crate::digits::with_all(Arc::make_mut(&mut its.query), is_fixed && itself && !row_by_row);
        }
        // (Nothing is written down for a DISTINCT or groups under `= ALL`, `> ANY` and the like either, but for a UNION's extreme.)
        if !is_found && !of_shown && calculated {
            crate::digits::with_all(Arc::make_mut(&mut its.query), false);
        }
        let as_text = is_found && !its.shown && !joins;
        let both = its.shown && itself && !crate::digits::is_from_apart(&its.query) && reads_only;
        // `? / ? IN (…)` that is a join is compared as `column = ? / ?` is, and so are `> ALL` and its like, over a subquery that reads no row
        // of this statement and under AND, OR, NOT and IF alone. Everywhere else it is calculated with what was sent, a text as a double.
        let by_column = match op {
            Compare::Eq | Compare::Ne => is_found && itself && !is_union && !row_by_row,
            _ => by_extreme,
        };
        // (A value of each row beside what is found once.)
        let b = self.block();
        let is_looked_up = is_found && !is_union && b.clause == "field list" && !b.tables.is_empty() && b.subqueries[query].free;
        let exact = Type::decimal(65, 30);
        let mut types = columns.iter().map(|c| &c.ty);
        let left = left.into_iter().zip(written).map(|(e, w)| match (e, types.next()) {
            (Some(e), _) => Ok(e),
            // (Prepared anew it is a DECIMAL beside any number.)
            (None, Some(ty)) if by_column => self.expr_as(w, if ty.is_numeric() && self.is_prepared_anew(w) { &exact } else { ty }),
            (None, Some(ty)) => {
                self.looks_up = (is_looked_up && ty.is_numeric() && is_choice(w)).then(|| self.hands_on_text(w));
                let bound = self.expr_as_sent(w, ty);
                self.looks_up = None;
                bound
            }
            (None, None) => self.expr(w),
        }).collect::<Bound<Vec<_>>>()?;
        if columns.len() != left.len() {
            return Err(Error::new(1241, format!("Operand should contain {} column(s)", left.len())).into());
        }
        // (An ENUM is the number of its member beside what is kept.)
        let is_member = as_text && matches!((&left[..], &columns[..]), ([e], [c]) if matches!(e.ty.kind, Kind::Enum | Kind::Set) && c.ty.is_numeric());
        let mut left = match is_member {
            true => left.into_iter().map(|e| self.types.text(e)).collect::<Result<_, _>>()?,
            false => left,
        };
        // `(g, 1 / 3) IN (SELECT g, n / 3 …)`: all digits count beside a constant, as MySQL answers it (it finds 1 / 3, and not 0.3333). So they do
        // for each pair where false and unknown aren't the same: in NOT IN, in the select list, in CASE.
        let is_constant = |e: &Expr| e.ty.kind == Kind::Decimal && e.slots().is_empty() && !e.any(&mut |e| matches!(e.kind, ExprKind::Outer(..)));
        let by_all = is_found && !is_union && left.len() > 1 && (left.iter().any(is_constant) || matches!(stands, Stands::Within | Stands::Not | Stands::Turned));
        if by_all && calculated {
            let its = &mut self.block().subqueries[query];
            its.shown = false;
            crate::digits::with_all(Arc::make_mut(&mut its.query), false);
        }
        if (both || hashed) && !by_all {
            for (e, c) in left.iter_mut().zip(&columns) {
                self.shows_of_derived(e);
                crate::digits::as_shown_beside(e, &c.ty);
            }
        }
        // (Where the left side shows more, the subquery's keeps all.)
        if hashed && let ([e], [c]) = (&left[..], &columns[..]) {
            self.block().subqueries[query].shown = c.ty.kind == Kind::Decimal && (e.ty.is_integer() || e.ty.kind == Kind::Decimal && e.ty.scale <= c.ty.scale);
        }
        let right: Vec<Expr> = columns.iter().enumerate().map(|(n, c)| Expr { strength: c.strength, ..typing::column(n, c.ty.clone(), c.nullable) }).collect();
        let indexed = self.block().subqueries[query].query.indexed;
        let words = match &right[..] {
            [r] if op == Compare::Eq && !all && r.ty.kind != Kind::Decimal => match indexed {
                _ if not || is_union || is_member => plan::Words::Never,
                true => plan::Words::Found,
                false => plan::Words::Compared,
            },
            _ if is_member => plan::Words::Never,
            _ => plan::Words::Compared,
        };
        let found = self.types.quantified(op, all, left, &right, (query, indexed), words)?;
        // MySQL looks for a text in each branch by a collation of its own there, and here the set is made first, by its columns'. Where those
        // are two, rows would be changed or stored that MySQL leaves (docs/mysql/README.md, "A text looked for by its bytes"): a set that takes
        // rows away by another than the comparison's, or branches of two of which the value has the other one.
        if is_found && is_union && (self.changes.is_some() || self.makes_columns) && let ExprKind::Quantified { left, .. } = &found.kind {
            let mixed = self.block().subqueries[query].query.mixed;
            let is_other = |k, e: &Expr, c: &plan::Output| takes_away && k != c.ty.collation || mixed && e.ty.is_string() && k != e.ty.collation;
            if left.iter().zip(&columns).any(|((e, by), c)| matches!(by.0.by, As::Str(k) if is_other(k, e, c))) {
                return Err(Error::unsupported("a change of rows by texts that are looked for in a UNION, EXCEPT or INTERSECT by another collation: write the same COLLATE in each of its branches").into());
            }
        }
        Ok(found)
    }

    /// A condition of WHERE that is bound now asks its subquery anew for each row of the change.
    fn asks_anew(&self) -> bool {
        self.row_by_row && self.asked == 0
    }

    /// A calculated column of a derived table, which may become a part of this query, has the digits it shows.
    fn shows_of_derived(&self, e: &mut Expr) {
        let ExprKind::Slot(n) = e.kind else { return };
        let its = |t: &&Table| (t.first_slot..t.first_slot + t.columns.len()).contains(&n) && t.merged.is_none();
        if e.ty.kind == Kind::Decimal && self.blocks.last().and_then(|b| b.tables.iter().find(its)).is_some_and(|t| t.of.is_none() && t.schema.is_none()) {
            *e = Expr { kind: ExprKind::Cast(Box::new(e.clone())), ..e.clone() };
        }
    }

    /// Whatever it is, it has no more digits than its type says from here on.
    fn cut(&self, e: &mut Expr) {
        let b = self.blocks.last();
        let is_stored = |n: usize| b.is_some_and(|b| b.phase != Phase::Group && b.tables.iter().any(|t| t.of.is_some() && (t.first_slot..t.first_slot + t.columns.len()).contains(&n)));
        match &mut e.kind {
            ExprKind::Const(v) => crate::exec::stored(v, &e.ty),
            ExprKind::Slot(n) if is_stored(*n) => {}
            ExprKind::Cast(_) => {}
            _ if e.ty.kind != Kind::Decimal => {}
            _ => *e = Expr { kind: ExprKind::Cast(Box::new(e.clone())), ..e.clone() },
        }
    }

    /// It changes no rows that are there.
    pub(super) fn only_reads(&self) -> bool {
        matches!(self.changes, None | Some(Privileges::INSERT))
    }

    /// Bind a query inside this block's expression: its place, and what it answers.
    fn subquery(&mut self, q: &ast::Query) -> Bound<(usize, Vec<plan::Output>)> {
        let before = self.varying;
        self.asked += 1;
        let through = std::mem::take(&mut self.through);
        let made = self.nested(q);
        self.through = through;
        self.asked -= 1;
        let (query, reads) = made?;
        let columns = query.columns.clone();
        let me = self.blocks.len() - 1;
        let once = !reads.contains(&me) && self.varying == before;
        let free = reads.is_empty();
        let varying = self.varying != before;
        let b = self.block();
        b.reads.extend(reads.into_iter().filter(|r| *r < me));
        b.subqueries.push(Subquery { query: Arc::new(query), once, free, varying, shown: false });
        Ok((b.subqueries.len() - 1, columns))
    }

    fn function(&mut self, name: &ast::ObjectName, written: &[ast::Expr], wanted: Option<Type>) -> Bound<Expr> {
        // Any row's of the group will do, whatever ONLY_FULL_GROUP_BY says of its columns.
        let any = name.schema.is_none() && name.name.name.eq_ignore_ascii_case("any_value");
        let strict = self.settings.only_full_group_by;
        self.settings.only_full_group_by = strict && !any;
        let builtin = if name.schema.is_none() { name.name.name.to_ascii_lowercase() } else { String::new() };
        // (A stored function takes a number with its digits, as a column does.)
        let stored = name.schema.is_some() || !typing::Typing::is_builtin(&builtin);
        let kept = self.types.kept || stored;
        let args = self.keeping(kept, |b| b.arguments(&builtin, written, wanted));
        self.settings.only_full_group_by = strict;
        let mut args = args?;
        // Its two are compared, and refused as they would be beside each other.
        if let ("nullif", [a, b], [x, y]) = (&builtin[..], written, &args[..]) {
            self.literals((a, &mut x.clone()), (b, &mut y.clone()), Beside::One)?;
            self.numbers_fit((a, x), &[(b, y)])?;
            self.numbers_fit((b, y), &[(a, x)])?;
        }
        if any {
            args = args.into_iter().map(|e| self.types.text(e)).collect::<Result<_, _>>()?;
        }
        if let Some(d) = &self.definition {
            d.calls(name)?;
        }
        if name.schema.is_none() {
            if let Some((call, n)) = LockCall::by_name(&name.name.name) {
                if args.len() != n {
                    return Err(Error::new(1582, format!("Incorrect parameter count in the call to native function '{}'", name.name.name)).into());
                }
                self.varying += 1;
                let nullable = call.nullable(args.first().is_some_and(|a| a.nullable));
                return Ok(typing::of(ExprKind::UserLock(call, args), call.ty(), nullable));
            }
            if Typing::is_builtin(&name.name.name) {
                let mut found = self.types.call(&name.name.name, args)?;
                // In a view it's who made it.
                if let (Some(user), true) = (self.settings.user, name.name.name.eq_ignore_ascii_case("current_user")) {
                    found.kind = ExprKind::Const(Value::str(user));
                }
                if let ExprKind::Call { function, .. } = &found.kind {
                    self.varying += (function.0.volatility() == Volatility::Volatile) as usize;
                }
                return Ok(found);
            }
        }
        self.stored(name, args, written)
    }

    /// A stored function.
    fn stored(&mut self, name: &ast::ObjectName, mut args: Vec<Expr>, written: &[ast::Expr]) -> Bound<Expr> {
        let n = self.name(name)?;
        if self.naming != Naming::Free {
            self.settings.reader.rights.routine(true, &n, Privileges::EXECUTE)?;
        }
        let key = ProgramKind::Function.name(&n.schema, &n.name);
        let routine = match self.settings.functions.get(&key) {
            Some(Some(r)) => r.clone(),
            // (Whoever has made one of such a name may wonder.)
            Some(None) if mysql_parser::is_grammars_call(&n.name) => {
                return Err(Error::new(1630, format!("FUNCTION {}.{} does not exist. Check the 'Function Name Parsing and Resolution' section in the Reference Manual", n.schema, n.name)).into());
            }
            Some(None) => return Err(Error::new(1305, format!("FUNCTION {}.{} does not exist", n.schema, n.name)).into()),
            None => return Err(Fail::Missing(vec![Called { name: key, shared: false }])),
        };
        if routine.params.len() != args.len() {
            return Err(wrong_arguments(&routine, args.len()).into());
        }
        let ty = routine.returns.as_ref().ok_or_else(|| Error::new(1033, "Incorrect information in the catalog: a function"))?.to_type()?;
        args.iter_mut().zip(written).for_each(|(e, written)| {
            typing::with_its_digits(e);
            self.says_where_from(written, e);
        });
        self.varying += 1;
        let list: Vec<String> = written.iter().map(|a| print::expr(a, Style::default())).collect();
        let schema = name.schema.as_ref().map_or(String::new(), |s| format!("{}.", s.name));
        let text = format!("{schema}{}({})", name.name.name, list.join(","));
        Ok(typing::of(ExprKind::Stored(Arc::new(StoredCall { routine, text, by: self.settings.user.map(Into::into) }), args), ty, true))
    }

    /// A date or a time that is stored without a query: whether it's a column's or a variable's as it is, or handed on.
    pub(crate) fn says_where_from(&self, written: &ast::Expr, e: &mut Expr) {
        if !e.ty.is_temporal() {
            return;
        }
        match &itself(written).kind {
            ast::ExprKind::Column(name) => e.ty.stored = self.is_local(name) || self.source(name).is_some_and(|s| s.view.is_none() && s.table.id != 0),
            _ => e.ty.dated = typing::hands_a_date_on(e),
        }
    }

    /// `(SELECT SUM(o.a))` in the select list, HAVING or ORDER BY of a query with `o` sums that query's
    /// rows: which block's. In its WHERE there are no groups yet, and it is the subquery's own.
    pub(super) fn outside(&self, a: &ast::Aggregate) -> Option<usize> {
        let me = self.blocks.len().checked_sub(1).filter(|me| *me > 0)?;
        let (mut at, mut own) = (None, false);
        for e in a.args.iter().chain(a.order_by.iter().map(|o| &o.expr)) {
            walk::any(e, &mut |e| {
                if let ast::ExprKind::Column(name) = &e.kind {
                    match (0..=me).rev().find(|b| matches!(find(&self.blocks[*b], name, ""), Ok(Some(_)))) {
                        Some(b) if b < me => at = at.max(Some(b)),
                        _ => own = true,
                    }
                }
                false
            });
        }
        let b = &self.blocks[at.filter(|_| !own)?];
        (b.select && matches!(b.clause, "field list" | "having clause" | "order clause")).then_some(at?)
    }

    /// It has an aggregate of the block that is bound now.
    pub(super) fn groups(&self, e: &ast::Expr) -> bool {
        walk::any(e, &mut |e| matches!(&e.kind, ast::ExprKind::Aggregate(a) if a.over.is_none() && self.outside(a).is_none()))
    }

    fn aggregate(&mut self, a: &ast::Aggregate) -> Bound<Expr> {
        if let Some(over) = &a.over {
            return self.aggregate_over(a, over);
        }
        if let Some(at) = self.outside(a) {
            if self.blocks[at].phase != Phase::Group {
                if self.blocks[at].clause == "order clause" {
                    return Err(Error::new(3029, format!("Expression {NTH} contains aggregate function and applies to the result of a non-aggregated query")).into());
                }
                self.regroup = Some(at);
                return Err(Error::new(1111, "Invalid use of group function").into());
            }
            let inner = self.blocks.split_off(at + 1);
            let made = self.aggregate(a);
            let up = inner.len();
            self.blocks.extend(inner);
            for b in &mut self.blocks[at + 1..] {
                b.reads.insert(at);
            }
            return Ok(made?.outer(up)?);
        }
        // Under another aggregate, in WHERE, ON or GROUP BY there are no groups yet.
        if self.block().phase != Phase::Group {
            return Err(Error::new(1111, "Invalid use of group function").into());
        }
        let clause = self.block().clause;
        self.block().collecting = true;
        let mut own = None;
        let bound = self.during(clause, Phase::Input, |s| {
            let mut args = s.aggregated(a.func, &a.args)?;
            // The least and the greatest ENUM or SET are those of their texts; what they answer is one again, and sorts so.
            if matches!(a.func, AggregateFunc::Min | AggregateFunc::Max) {
                own = args.first().map(|e| e.ty.clone()).filter(|t| matches!(t.kind, Kind::Enum | Kind::Set));
                args = args.into_iter().map(|e| s.types.text(e)).collect::<Result<_, _>>()?;
            }
            if matches!(a.func, AggregateFunc::Sum | AggregateFunc::Avg) {
                args = args.into_iter().map(|e| s.types.as_number(e)).collect::<Result<_, _>>()?;
            }
            let order = a.order_by.iter().map(|o| Ok(Order { expr: s.expr(&o.expr)?, desc: o.desc })).collect::<Bound<Vec<_>>>()?;
            Ok((args, order))
        });
        self.block().collecting = false;
        let (args, order) = bound?;
        let func = self.types.collect(a.func, &args, a.separator.as_deref())?;
        let (ty, nullable, weight) = (func.ty.clone(), func.nullable, func.coercibility);
        let separator = a.separator.clone().unwrap_or_else(|| b",".to_vec());
        // Twice the same value changes nothing in these.
        let distinct = a.distinct && !matches!(a.func, AggregateFunc::Min | AggregateFunc::Max);
        let made = plan::Aggregate { func: Some(plan::Collect(std::sync::Arc::new(func))), grouping: vec![], distinct, args, order, separator, ty: ty.clone() };
        let b = self.block();
        let n = b.keys.len() + b.aggregate(made);
        let found = typing::weighing(self.types.of_aggregate(typing::column(n, ty, nullable))?, weight);
        Ok(match own {
            Some(ty) => typing::weighing(Expr { nullable, ..self.types.cast(found, ty)? }, weight),
            None => found,
        })
    }
}

pub(super) fn is_choice(e: &ast::Expr) -> bool {
    use ast::ExprKind as A;
    match &e.kind {
        A::Case { .. } => true,
        A::Func { name, .. } => name.schema.is_none() && name.name.name.eq_ignore_ascii_case("if"),
        _ => false,
    }
}

/// It stands in a condition as a part of it, or is one that hands on whether it does: whatever else is made of a truth makes a value of it.
fn is_condition(e: &ast::Expr) -> bool {
    use ast::ExprKind as A;
    match &e.kind {
        A::And(_) | A::Or(_) | A::Not(_) | A::Quantified { .. } => true,
        A::Func { name, .. } => name.schema.is_none() && name.name.name.eq_ignore_ascii_case("if"),
        _ => false,
    }
}

fn comparison(op: BinaryOp) -> Option<Compare> {
    Some(match op {
        BinaryOp::Eq => Compare::Eq,
        BinaryOp::NullSafeEq => Compare::NullSafeEq,
        BinaryOp::Ne => Compare::Ne,
        BinaryOp::Lt => Compare::Lt,
        BinaryOp::Le => Compare::Le,
        BinaryOp::Gt => Compare::Gt,
        BinaryOp::Ge => Compare::Ge,
        _ => return None,
    })
}

fn operator(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Xor => "xor",
        BinaryOp::BitOr => "|",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitXor => "^",
        BinaryOp::Shl => "<<",
        BinaryOp::Shr => ">>",
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::IntDiv => "div",
        BinaryOp::Mod => "%",
        _ => unreachable!("comparisons are bound by themselves"),
    }
}

fn or(list: Vec<Expr>) -> ExprKind {
    ExprKind::Or(Arc::new(list))
}

fn logic(kind: impl FnOnce(Vec<Expr>) -> ExprKind, list: Vec<Expr>) -> Expr {
    let nullable = list.iter().any(|e| e.nullable);
    typing::truth(kind(list), nullable)
}

/// A truth that is never NULL.
fn sure(kind: ExprKind) -> Expr {
    typing::truth(kind, false)
}

fn negate(e: Expr, not: bool) -> Expr {
    if !not {
        return e;
    }
    let nullable = e.nullable;
    // `NOT a > b` is `a <= b`, which an index can be asked for: NULL where that is, and one of the two of any values.
    let kind = match e.kind {
        ExprKind::Compare(op, a, b, by) if op != Compare::NullSafeEq => ExprKind::Compare(match op {
            Compare::Eq => Compare::Ne,
            Compare::Ne => Compare::Eq,
            Compare::Lt => Compare::Ge,
            Compare::Ge => Compare::Lt,
            Compare::Gt => Compare::Le,
            Compare::Le => Compare::Gt,
            Compare::NullSafeEq => unreachable!("not here"),
        }, a, b, by),
        kind => ExprKind::Not(Box::new(Expr { kind, ..e })),
    };
    typing::truth(kind, nullable)
}

fn digits(n: u64) -> u32 {
    n.checked_ilog10().unwrap_or(0) + 1
}

/// 1318, of a function and of CALL.
pub fn wrong_arguments(r: &crate::catalog::Routine, given: usize) -> Error {
    Error::new(1318, format!("Incorrect number of arguments for {} {}; expected {}, got {given}", r.kind().sql(), r.full_name(), r.params.len()))
}

fn one_column() -> Error {
    Error::new(1241, "Operand should contain 1 column(s)")
}

/// `c` for `(SELECT c)`, which is the column to all that stands beside it.
fn itself(e: &ast::Expr) -> &ast::Expr {
    match &e.kind {
        ast::ExprKind::Subquery(q) => alone(q).map_or(e, itself),
        _ => e,
    }
}

/// The expression of a query that is nothing but it, of no table: it has one row, whatever is around it.
fn alone(q: &ast::Query) -> Option<&ast::Expr> {
    let ast::Query { with: None, body: ast::QueryBody::Select(s), order_by, limit: None, locking, into: None, .. } = q else { return None };
    let plain = order_by.is_empty() && locking.is_empty() && s.from.is_empty() && s.filter.is_none() && s.group_by.is_empty() && s.having.is_none() && s.windows.is_empty();
    let [ast::SelectItem::Expr { expr, .. }] = &s.items[..] else { return None };
    let collects = walk::any(expr, &mut |e| matches!(e.kind, ast::ExprKind::Aggregate(_) | ast::ExprKind::Window(_)));
    (plain && !collects).then_some(expr)
}
