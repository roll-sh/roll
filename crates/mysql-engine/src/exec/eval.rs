//! The value of a bound expression for a row.

use super::many::Held;
use super::work::Charge;
use super::{hashes, key_part};
use crate::fulltext::{Found, Search};
use crate::kept::UserVars;
use crate::plan::{By, Compare, Expr, ExprKind, Function, StoredCall, Subquery, Takes, Words};
use crate::userlocks::LockCall;
use mysql_types::func::Volatility;
use mysql_types::{Env, Error, Row, Type, Value, cast, value};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

/// Why an expression has no value yet.
#[derive(Debug)]
pub enum Stop {
    /// The answers of these subqueries of the block are missing: run them, one after the other, then evaluate again.
    Needs(Vec<(usize, Want)>),
    /// What this MATCH finds isn't known yet.
    Search(Arc<Search>),
    /// A lock is to be taken or let go of: its answer is added to [`Scope::done`].
    Lock(LockCall, Option<String>, f64),
    /// A stored function is to be called; as with a lock.
    Call(Arc<StoredCall>, Vec<(Value, Type)>),
    Failed(Error),
}

impl From<Error> for Stop {
    fn from(e: Error) -> Stop {
        Stop::Failed(e)
    }
}

/// How much of a subquery an expression has to know.
#[derive(Clone, Debug)]
pub enum Want {
    /// Its first rows: one for EXISTS, two for a value (the second is an error).
    Rows(usize),
    /// Which values there are, as keys of this comparison: IN.
    Set(By),
}

/// What a subquery answered, and the memory that takes.
pub enum Answer {
    Rows(Arc<[Row]>, #[allow(dead_code)] Charge),
    Set(Set),
}

pub struct Set {
    pub keys: Held<()>,
    /// There was a NULL.
    pub null: bool,
}

/// One block's surroundings while it runs.
pub struct Scope<'a> {
    pub env: &'a mut Env,
    pub user_vars: &'a mut UserVars,
    /// The rows of the enclosing blocks, the next one out last.
    pub outer: &'a [Row],
    /// By subquery. The executor empties those that aren't `once` at each row.
    pub answers: &'a [Option<Answer>],
    pub subqueries: &'a [Subquery],
    pub searches: &'a HashMap<usize, Arc<Found>>,
    /// Evaluation begins anew after each thing it had to wait for. What must not be done twice, or could
    /// be another value then, is in here in the order it was done: calls' answers, variables as they were
    /// read and assigned, `RAND()`. And how many of them this evaluation met again.
    pub done: &'a mut Vec<Value>,
    pub met: usize,
    /// A variable was given a value.
    pub shows: bool,
}

type Out<T = Value> = Result<T, Stop>;

/// Which arguments after the first one are evaluated.
#[derive(Clone, Copy)]
enum Chosen {
    All,
    /// The one of that number; there may be none.
    One(i64),
    /// A bit for each, the second argument's is the lowest.
    Bits(u64),
}

impl Chosen {
    fn has(self, n: usize) -> bool {
        match self {
            Chosen::All => true,
            Chosen::One(one) => one == n as i64,
            Chosen::Bits(bits) => n <= 64 && bits >> (n - 1) & 1 == 1,
        }
    }
}

impl Scope<'_> {
    pub fn eval(&mut self, e: &Expr, row: &[Value]) -> Out {
        match &e.kind {
            ExprKind::Const(v) => Ok(v.clone()),
            ExprKind::Slot(n) => Ok(row[*n].clone()),
            // (Thousands may stand in one expression, which is evaluated anew as each of them is answered.)
            ExprKind::Scalar(n) if let Some(Answer::Rows(rows, _)) = &self.answers[*n] && rows.len() < 2 => Ok(rows.first().map_or(Value::Null, |r| r[0].clone())),
            _ => crate::walk::deeper(|| self.eval_here(e, row)),
        }
    }

    /// Which of the others the first argument chooses.
    fn chooses(&mut self, takes: Takes, first: &Value, ty: &Type) -> Out<Chosen> {
        self.unheard(|s| Ok(match takes {
            Takes::If => Chosen::One(2 - (cast::to_bool(first, ty, s.env)? == Some(true)) as i64),
            Takes::Nth | Takes::ToFirstNull | Takes::Bits | Takes::ToEqual | Takes::ToGreater if first.is_null() => Chosen::One(0),
            Takes::Nth => Chosen::One(cast::to_i64(first, ty, s.env)?),
            Takes::Bits => Chosen::Bits(cast::to_i128(first, ty, s.env)? as u64),
            _ => Chosen::All,
        }))
    }

    /// Whether FIELD or INTERVAL has its answer in the `n`th argument.
    fn answers(&mut self, function: &Function, first: &Value, n: usize, v: &Value, all: usize) -> Out<bool> {
        let mut alone = vec![Value::Null; all];
        (alone[0], alone[n]) = (first.clone(), v.clone());
        let at = if function.1 == Takes::ToEqual { n } else { n - 1 };
        self.unheard(|s| Ok(function.0.eval(&alone, s.env)? == Value::Int(at as i64)))
    }

    /// What is looked at before the function sees it: that says again what is wrong with it.
    fn unheard<T>(&mut self, look: impl FnOnce(&mut Self) -> Out<T>) -> Out<T> {
        let warned = (self.env.warnings.kept.len(), self.env.warnings.count);
        let out = look(self)?;
        self.env.warnings.kept.truncate(warned.0);
        self.env.warnings.count = warned.1;
        Ok(out)
    }

    /// Of a call that takes all of its arguments. Those that come next and are subqueries themselves are run at once
    /// with the one that is missing, or each of thousands would begin the expression anew. What stands between
    /// them may set a variable that they read, and ends it.
    fn and_those_after(&self, mut wanted: Vec<(usize, Want)>, args: &[Expr]) -> Vec<(usize, Want)> {
        for a in args {
            match a.kind {
                ExprKind::Const(_) | ExprKind::Slot(_) => {}
                ExprKind::Scalar(n) if self.answers[n].is_none() => wanted.push((n, Want::Rows(2))),
                ExprKind::Scalar(_) => {}
                _ => break,
            }
        }
        wanted
    }

    fn eval_here(&mut self, e: &Expr, row: &[Value]) -> Out {
        Ok(match &e.kind {
            ExprKind::Const(_) | ExprKind::Slot(_) => unreachable!("answered above"),
            ExprKind::Outer(up, n) => self.outer[self.outer.len() - up][*n].clone(),
            ExprKind::UserVar(name) => match self.answered() {
                Some(v) => v,
                None => {
                    let v = self.user_vars.get(name).map_or(Value::Null, |(v, _)| v.clone());
                    self.keep(v)
                }
            },
            ExprKind::AssignUserVar(name, value) => {
                let v = self.eval(value, row)?;
                if let Some(v) = self.answered() {
                    return Ok(v);
                }
                let v = self.keep(v);
                self.shows = true;
                let kept = crate::statement::kept_type(v.clone(), value.ty.clone(), self.env);
                self.user_vars.insert(name.clone(), kept)?;
                v
            }
            // NULL unless one side decides. A side that decides ends it: the rest isn't evaluated.
            ExprKind::And(list) => return self.connect(list, row, false),
            ExprKind::Or(list) => return self.connect(list, row, true),
            ExprKind::Not(a) => truth(self.truth(a, row)?.map(|t| !t)),
            ExprKind::IsNull(a) => truth(Some(self.eval(a, row)?.is_null())),
            ExprKind::IsTrue(a) => truth(Some(self.truth(a, row)? == Some(true))),
            ExprKind::IsFalse(a) => truth(Some(self.truth(a, row)? == Some(false))),
            ExprKind::Compare(op, a, b, by) => {
                let x = self.eval(a, row)?;
                // The other side isn't asked for then.
                if x.is_null() && *op != Compare::NullSafeEq {
                    return Ok(Value::Null);
                }
                let y = self.eval(b, row)?;
                truth(self.compare(*op, &x, &y, by)?)
            }
            ExprKind::CompareRows(op, pairs) => {
                let mut values = Vec::with_capacity(pairs.len());
                for (a, b, by) in pairs {
                    values.push((self.eval(a, row)?, self.eval(b, row)?, by));
                }
                truth(self.compare_rows(*op, &values)?)
            }
            ExprKind::In(a, list, values) => {
                let x = self.eval(a, row)?;
                if x.is_null() {
                    // (A change reads what a row has in the list also where its own column is NULL.)
                    if list.len() > 1 && self.env.writing && self.env.mode.strict && matches!(a.kind, ExprKind::Slot(_) | ExprKind::Outer(..)) {
                        for (b, by) in list.iter().filter(|(b, _)| !matches!(b.kind, ExprKind::Const(_) | ExprKind::Refused(_))) {
                            let y = self.eval(b, row)?;
                            by.0.read_right(&y, self.env)?;
                        }
                    }
                    return Ok(Value::Null);
                }
                if let Some(v) = values {
                    let mut key = Vec::new();
                    match v.by.0.by == mysql_types::compare::As::Decimal {
                        true => super::exact_part(&x, &mut key),
                        false => super::key_part(&x, &a.ty, &v.by, self.env, &mut key)?,
                    }
                    let found = v.keys.contains(&key);
                    return Ok(truth(if !found && v.null { None } else { Some(found) }));
                }
                let mut null = false;
                for (b, by) in list.iter() {
                    let y = self.eval(b, row)?;
                    match self.compare(Compare::Eq, &x, &y, by)? {
                        Some(true) => return Ok(truth(Some(true))),
                        Some(false) => {}
                        None => null = true,
                    }
                }
                truth(if null { None } else { Some(false) })
            }
            ExprKind::Holds(a, list) => {
                let x = self.eval(a, row)?;
                if x.is_null() {
                    return Ok(Value::Null);
                }
                let mut null = false;
                for (op, b, by) in list {
                    let y = self.eval(b, row)?;
                    match self.compare(*op, &x, &y, by)? {
                        Some(true) => {}
                        Some(false) => return Ok(truth(Some(false))),
                        None => null = true,
                    }
                }
                truth(if null { None } else { Some(true) })
            }
            ExprKind::InRows(left, rows) => {
                let left = left.iter().map(|a| self.eval(a, row)).collect::<Out<Vec<_>>>()?;
                let mut null = false;
                for one in rows {
                    // One pair that differs decides, whatever is NULL.
                    let mut found = Some(true);
                    for (x, p) in left.iter().zip(one) {
                        let own = p.left.as_ref().map(|e| self.eval(e, row)).transpose()?;
                        let y = self.eval(&p.right, row)?;
                        match self.compare(Compare::Eq, own.as_ref().unwrap_or(x), &y, &p.by)? {
                            Some(true) => {}
                            Some(false) => {
                                found = Some(false);
                                break;
                            }
                            None => found = None,
                        }
                    }
                    match found {
                        Some(true) => return Ok(truth(Some(true))),
                        Some(false) => {}
                        None => null = true,
                    }
                }
                truth(if null { None } else { Some(false) })
            }
            ExprKind::Case { whens, otherwise } => {
                for (when, then) in whens {
                    if self.truth(when, row)? == Some(true) {
                        return self.chosen(then, &e.ty, row);
                    }
                }
                return self.or_null(otherwise, &e.ty, row);
            }
            ExprKind::Switch { operand, whens, otherwise } => {
                let x = self.eval(operand, row)?;
                for (when, by, then) in whens {
                    let y = self.eval(when, row)?;
                    if self.compare(Compare::Eq, &x, &y, by)? == Some(true) {
                        return self.chosen(then, &e.ty, row);
                    }
                }
                return self.or_null(otherwise, &e.ty, row);
            }
            // (To its own type: with the digits that shows, `digits::as_shown`.)
            ExprKind::Cast(a) if matches!(a.kind, ExprKind::UserVar(_)) => return self.variable_as(a, &e.ty, row),
            ExprKind::Cast(a) => {
                let mut v = self.eval_as(a, &e.ty, row)?;
                super::stored(&mut v, &e.ty);
                return Ok(v);
            }
            ExprKind::Call { function, args } => {
                let mut values = Vec::with_capacity(args.len());
                let mut chosen = Chosen::All;
                // What only reads a value may as well be read: it isn't worth a look whether the answer is there.
                let stops = matches!(function.1, Takes::ToEqual | Takes::ToGreater);
                let last = if stops { args.iter().rposition(|a| !matches!(a.kind, ExprKind::Const(_) | ExprKind::Slot(_))).unwrap_or(0) } else { 0 };
                for (n, a) in args.iter().enumerate() {
                    if n == 1 {
                        chosen = self.chooses(function.1, &values[0], &args[0].ty)?;
                    }
                    if n > 0 && !chosen.has(n) {
                        values.push(Value::Null);
                        continue;
                    }
                    let v = match self.eval(a, row) {
                        Err(Stop::Needs(wanted)) if function.1 == Takes::All && matches!(a.kind, ExprKind::Scalar(_)) => return Err(Stop::Needs(self.and_those_after(wanted, &args[n + 1..]))),
                        v => v?,
                    };
                    match function.1 {
                        Takes::ToNull if v.is_null() => return Ok(Value::Null),
                        Takes::Given if n == 0 && v.is_null() => return Ok(Value::Null),
                        Takes::ToValue if !v.is_null() => {
                            values.push(v);
                            values.resize(args.len(), Value::Null);
                            break;
                        }
                        _ if n > 0 && n < last && self.answers(function, &values[0], n, &v, args.len())? => {
                            values.push(v);
                            values.resize(args.len(), Value::Null);
                            break;
                        }
                        _ => values.push(v),
                    }
                }
                if function.0.volatility() != Volatility::Volatile {
                    return Ok(own(function.0.eval(&values, self.env)?, &values));
                }
                match self.answered() {
                    Some(v) => v,
                    None => {
                        let v = function.0.eval(&values, self.env)?;
                        self.keep(v)
                    }
                }
            }
            ExprKind::Refused(message) => return Err(Error::new(1292, message.to_string()).into()),
            ExprKind::JsonValue(doc, pick) => {
                let v = self.eval(doc, row)?;
                pick.of_value(&v, &doc.ty, self.env)?
            }
            ExprKind::Match(key, search) => {
                let Some(found) = self.searches.get(&(Arc::as_ptr(search) as usize)) else { return Err(Stop::Search(search.clone())) };
                match self.eval(key, row)? {
                    Value::Bytes(k) => Value::Real(found.ranks.get(&k[..]).copied().unwrap_or(0.0) as f64),
                    _ => Value::Null,
                }
            }
            ExprKind::UserLock(call, args) => {
                let mut name = None;
                let mut seconds = 0.0;
                if let (LockCall::Sleep, Some(a)) = (call, args.first()) {
                    let v = self.eval(a, row)?;
                    seconds = if v.is_null() { -1.0 } else { mysql_types::cast::to_f64(&v, &a.ty, self.env)? };
                    if seconds < 0.0 {
                        let bad = "Incorrect arguments to sleep.";
                        if self.env.mode.strict {
                            return Err(Error::new(1210, bad).into());
                        }
                        self.env.warn(1210, bad);
                        seconds = 0.0;
                    }
                } else if let Some(a) = args.first() {
                    let v = self.eval(a, row)?;
                    name = value::text(&v, &a.ty, &self.env.zone).map(|t| a.ty.charset().decode_lossy(&t).into_owned());
                }
                if let Some(a) = args.get(1) {
                    let v = self.eval(a, row)?;
                    // Whole seconds, rounded; NULL is none.
                    seconds = if v.is_null() { 0.0 } else { mysql_types::cast::to_i64(&v, &a.ty, self.env)? as f64 };
                }
                return self.answered().ok_or(Stop::Lock(*call, name, seconds));
            }
            ExprKind::Stored(call, args) => {
                let mut given = Vec::with_capacity(args.len());
                for a in args {
                    given.push((self.eval(a, row)?, a.ty.clone()));
                }
                // Its arguments were done before it: in that order they are in the list.
                return self.answered().ok_or_else(|| Stop::Call(call.clone(), given));
            }
            ExprKind::Partition(placed, args) => {
                let mut values = Vec::with_capacity(args.len());
                for a in args {
                    values.push(self.eval(a, row)?);
                }
                placed.partition(&values, self.env)?
            }
            ExprKind::Scalar(n) => {
                let rows = self.answer(*n, 2)?;
                match rows.len() {
                    0 => Value::Null,
                    1 => rows[0][0].clone(),
                    _ => return Err(Error::new(1242, "Subquery returns more than 1 row").into()),
                }
            }
            ExprKind::Exists(n) => truth(Some(!self.answer(*n, 1)?.is_empty())),
            // `a IN (query)`, where equal values have equal keys.
            ExprKind::Quantified { op: Compare::Eq, all: false, left, query, .. } if left.len() == 1 && hashes(&left[0].1, &left[0].0.ty, &self.subqueries[*query].query.columns[0].ty) => {
                let (a, by) = &left[0];
                let v = self.eval(a, row)?;
                let answers = self.answers;
                let Some(Answer::Set(set)) = &answers[*query] else { return Err(Stop::Needs(vec![(*query, Want::Set(by.clone()))])) };
                if set.keys.is_empty() && !set.null {
                    return Ok(truth(Some(false)));
                }
                if v.is_null() {
                    return Ok(Value::Null);
                }
                let mut key = Vec::new();
                match by.0.by == mysql_types::compare::As::Decimal {
                    true => super::exact_part(&v, &mut key),
                    false => key_part(&v, &a.ty, by, self.env, &mut key)?,
                }
                truth(if set.keys.contains(&key) { Some(true) } else if set.null { None } else { Some(false) })
            }
            // Of a text beside numbers the same, but one that is no number is an error: where only the rows of its key are
            // compared with it, if there is one.
            ExprKind::Quantified { op: Compare::Eq, all: false, left, query, words } if left.len() == 1 && super::is_text_in_numbers(&left[0].1, &left[0].0.ty, &self.subqueries[*query].query.columns[0].ty) => {
                let (a, by) = &left[0];
                let v = self.eval(a, row)?;
                let answers = self.answers;
                let Some(Answer::Set(set)) = &answers[*query] else { return Err(Stop::Needs(vec![(*query, Want::Set(by.clone()))])) };
                if set.keys.is_empty() && !set.null {
                    return Ok(truth(Some(false)));
                }
                let Value::Bytes(text) = &v else { return Ok(Value::Null) };
                let mut key = Vec::new();
                key_part(&Value::Real(mysql_types::cast::parse_real(text).0), &Type::double(), by, self.env, &mut key)?;
                let found = set.keys.contains(&key);
                // (Nothing is said of an ENUM's text.)
                let is_member = matches!(&a.kind, ExprKind::Cast(e) if matches!(e.ty.kind, mysql_types::Kind::Enum | mysql_types::Kind::Set));
                if !is_member && (!self.env.writing || !self.env.mode.strict) || *words == Words::Compared || found && *words == Words::Found {
                    mysql_types::cast::to_f64(&v, &a.ty, self.env)?;
                }
                truth(if found { Some(true) } else if set.null { None } else { Some(false) })
            }
            ExprKind::Quantified { op, all, left, query, .. } => {
                let mut l = Vec::with_capacity(left.len());
                for (a, by) in left {
                    l.push((self.eval(a, row)?, by));
                }
                // ANY is an OR of the comparisons, ALL an AND: the same loop with the ends changed.
                let mut null = false;
                for r in self.answer(*query, usize::MAX)?.iter() {
                    let pairs: Vec<_> = l.iter().zip(r).map(|((a, by), b)| (a.clone(), b.clone(), *by)).collect();
                    match self.compare_rows(*op, &pairs)? {
                        Some(t) if t != *all => return Ok(truth(Some(t))),
                        Some(_) => {}
                        None => null = true,
                    }
                }
                truth(if null { None } else { Some(*all) })
            }
        })
    }

    /// A condition's value: `None` is unknown.
    pub fn truth(&mut self, e: &Expr, row: &[Value]) -> Out<Option<bool>> {
        let v = self.eval(e, row)?;
        Ok(mysql_types::cast::to_bool(&v, &e.ty, self.env)?)
    }

    /// All of them hold.
    pub fn all(&mut self, on: &[Expr], row: &[Value]) -> Out<bool> {
        for e in on {
            if self.truth(e, row)? != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// AND (`ends` false) and OR (`ends` true).
    fn connect(&mut self, list: &[Expr], row: &[Value], ends: bool) -> Out {
        let mut null = false;
        for e in list {
            match self.truth(e, row)? {
                Some(t) if t == ends => return Ok(truth(Some(ends))),
                Some(_) => {}
                None => null = true,
            }
        }
        Ok(truth(if null { None } else { Some(!ends) }))
    }

    /// A user variable as this type: as its own, the one that it had when the statement began (`typing::variable`), or as another.
    /// (Apart: every other cast passes here.)
    #[inline(never)]
    fn variable_as(&mut self, e: &Expr, ty: &Type, row: &[Value]) -> Out {
        let v = self.eval(e, row)?;
        Ok(match &v {
            Value::Null => v,
            _ if e.ty == *ty => mysql_types::cast::as_begun(v, ty, self.env)?,
            // (Of one that never had a value, taken for an integer: a double is cut, and a text is the number that it begins with.)
            Value::Real(_) | Value::Bytes(_) if ty.is_integer() => mysql_types::cast::as_begun(v, ty, self.env)?,
            // (An exact number with the digits that it has.)
            _ if ty.is_widest() => Value::Decimal(mysql_types::cast::to_decimal(&v, &e.ty, self.env)?),
            _ => {
                let mut v = mysql_types::cast::cast_of_a_row(&v, &e.ty, ty, self.env)?;
                super::stored(&mut v, ty);
                v
            }
        })
    }

    fn eval_as(&mut self, e: &Expr, ty: &Type, row: &[Value]) -> Out {
        let v = self.eval(e, row)?;
        if v.is_null() || e.ty == *ty {
            return Ok(v);
        }
        let made = mysql_types::cast::cast_of_a_row(&v, &e.ty, ty, self.env)?;
        // A document may be long, but the text of one that a function made may not: a text in a document in a text …
        // doubles with each.
        let made_by = match &e.kind {
            ExprKind::Call { function, .. } => Some(function.0.name()),
            // (Of which function isn't known any more.)
            ExprKind::Const(_) => Some("cast_as_char"),
            _ => None,
        };
        if let (Value::Json(_), Value::Bytes(b), Some(name)) = (&v, &made, made_by) && b.len() > self.env.max_allowed_packet {
            let max = self.env.max_allowed_packet;
            self.env.strict(1301, format!("Result of {name}() was larger than max_allowed_packet ({max}) - truncated"))?;
            return Ok(Value::Null);
        }
        Ok(made)
    }

    /// What CASE chose, as its type. A number keeps the digits it has beyond those it shows: a quotient's.
    fn chosen(&mut self, e: &Expr, ty: &Type, row: &[Value]) -> Out {
        if ty.kind != mysql_types::Kind::Decimal {
            return self.eval_as(e, ty, row);
        }
        Ok(match self.eval(e, row)? {
            Value::Null => Value::Null,
            v => Value::Decimal(mysql_types::cast::to_decimal(&v, &e.ty, self.env)?),
        })
    }

    fn or_null(&mut self, e: &Option<Box<Expr>>, ty: &Type, row: &[Value]) -> Out {
        e.as_ref().map_or(Ok(Value::Null), |e| self.chosen(e, ty, row))
    }

    fn compare(&mut self, op: Compare, a: &Value, b: &Value, by: &By) -> Out<Option<bool>> {
        if op == Compare::NullSafeEq && (a.is_null() || b.is_null()) {
            return Ok(Some(a.is_null() && b.is_null()));
        }
        Ok(by.0.compare(a, b, self.env)?.map(|o| op.holds(o)))
    }

    /// `(a, b) op (c, d)`. Equality asks every pair (one that differs decides, whatever is NULL);
    /// order stops at the first pair that isn't equal.
    fn compare_rows(&mut self, op: Compare, pairs: &[(Value, Value, &By)]) -> Out<Option<bool>> {
        if let [(a, b, by)] = pairs {
            return self.compare(op, a, b, by);
        }
        let mut null = false;
        for (a, b, by) in pairs {
            if op == Compare::NullSafeEq {
                if self.compare(op, a, b, by)? == Some(false) {
                    return Ok(Some(false));
                }
                continue;
            }
            match (by.0.compare(a, b, self.env)?, op) {
                (Some(Ordering::Equal), _) => {}
                (Some(_), Compare::Eq | Compare::Ne) => return Ok(Some(op == Compare::Ne)),
                (Some(o), _) => return Ok(Some(op.holds(o))),
                (None, Compare::Eq | Compare::Ne) => null = true,
                (None, _) => return Ok(None),
            }
        }
        Ok(if null { None } else { Some(op.holds(Ordering::Equal)) })
    }

    /// The answer of what is met now, if it was done already.
    fn answered(&mut self) -> Option<Value> {
        self.met += 1;
        self.done.get(self.met - 1).cloned()
    }

    fn keep(&mut self, v: Value) -> Value {
        self.done.push(v.clone());
        v
    }

    fn answer(&self, n: usize, rows: usize) -> Out<Arc<[Row]>> {
        match &self.answers[n] {
            Some(Answer::Rows(r, _)) => Ok(r.clone()),
            _ => Err(Stop::Needs(vec![(n, Want::Rows(rows))])),
        }
    }
}

/// LEFT, SUBSTRING or TRIM of a large text is a piece of its buffer: whoever kept the piece would keep all
/// of it, and count the piece alone. Then it gets a buffer of its own.
fn own(v: Value, args: &[Value]) -> Value {
    match v {
        Value::Bytes(b) if args.iter().any(|a| matches!(a, Value::Bytes(a) if a.len() > 2 * b.len() + 64)) => Value::bytes(b.to_vec()),
        v => v,
    }
}

pub fn truth(t: Option<bool>) -> Value {
    t.map_or(Value::Null, Value::bool)
}
