//! The value of a bound expression for a row.

use crate::plan::{By, Compare, Expr, ExprKind, Subquery};
use mysql_types::{Env, Error, Row, Type, Value};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

/// Why an expression has no value yet.
#[derive(Debug)]
pub enum Stop {
    /// The answer of this subquery of the block is missing: run it, then evaluate again.
    Needs(usize),
    Failed(Error),
}

impl From<Error> for Stop {
    fn from(e: Error) -> Stop {
        Stop::Failed(e)
    }
}

/// What a subquery answered.
#[derive(Clone, Debug)]
pub struct Answer {
    pub rows: Arc<Vec<Row>>,
}

/// One block's surroundings while it runs.
pub struct Scope<'a> {
    pub env: &'a mut Env,
    pub params: &'a [Value],
    pub user_vars: &'a mut HashMap<String, (Value, Type)>,
    /// The rows of the enclosing blocks, the next one out last.
    pub outer: &'a [Row],
    pub subqueries: &'a [Subquery],
    /// By subquery. The executor empties those that aren't [`Subquery::once`] at each row.
    pub answers: &'a mut Vec<Option<Answer>>,
}

type Out<T = Value> = Result<T, Stop>;

impl Scope<'_> {
    pub fn eval(&mut self, e: &Expr, row: &[Value]) -> Out {
        Ok(match &e.kind {
            ExprKind::Const(v) => v.clone(),
            ExprKind::Slot(n) => row[*n].clone(),
            ExprKind::Outer(up, n) => self.outer[self.outer.len() - up][*n].clone(),
            ExprKind::Param(n) => self.params.get(*n).cloned().ok_or_else(|| Error::new(1210, "Incorrect arguments to EXECUTE"))?,
            ExprKind::UserVar(name) => self.user_vars.get(name).map_or(Value::Null, |(v, _)| v.clone()),
            ExprKind::AssignUserVar(name, value) => {
                let v = self.eval(value, row)?;
                self.user_vars.insert(name.clone(), (v.clone(), value.ty.clone()));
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
                let (x, y) = (self.eval(a, row)?, self.eval(b, row)?);
                truth(self.compare(*op, &x, &y, by)?)
            }
            ExprKind::CompareRows(op, pairs) => {
                let mut values = Vec::with_capacity(pairs.len());
                for (a, b, by) in pairs {
                    values.push((self.eval(a, row)?, self.eval(b, row)?, by));
                }
                truth(self.compare_rows(*op, &values)?)
            }
            ExprKind::In(a, list) => {
                let x = self.eval(a, row)?;
                if x.is_null() {
                    return Ok(Value::Null);
                }
                let mut null = false;
                for (b, by) in list {
                    let y = self.eval(b, row)?;
                    match self.compare(Compare::Eq, &x, &y, by)? {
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
                        return self.eval_as(then, &e.ty, row);
                    }
                }
                return self.or_null(otherwise, &e.ty, row);
            }
            ExprKind::Switch { operand, whens, otherwise } => {
                let x = self.eval(operand, row)?;
                for (when, by, then) in whens {
                    let y = self.eval(when, row)?;
                    if self.compare(Compare::Eq, &x, &y, by)? == Some(true) {
                        return self.eval_as(then, &e.ty, row);
                    }
                }
                return self.or_null(otherwise, &e.ty, row);
            }
            ExprKind::Cast(a) => return self.eval_as(a, &e.ty, row),
            ExprKind::Call { function, args } => {
                let mut values = Vec::with_capacity(args.len());
                for a in args {
                    values.push(self.eval(a, row)?);
                }
                function.0.eval(&values, self.env)?
            }
            ExprKind::Scalar(n) => {
                let rows = self.answer(*n)?;
                match rows.len() {
                    0 => Value::Null,
                    1 => rows[0][0].clone(),
                    _ => return Err(Error::new(1242, "Subquery returns more than 1 row").into()),
                }
            }
            ExprKind::Exists(n) => truth(Some(!self.answer(*n)?.is_empty())),
            ExprKind::Quantified { op, all, left, query } => {
                let mut l = Vec::with_capacity(left.len());
                for (a, by) in left {
                    l.push((self.eval(a, row)?, by));
                }
                // ANY is an OR of the comparisons, ALL an AND: the same loop with the ends changed.
                let mut null = false;
                for r in self.answer(*query)?.iter() {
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

    fn eval_as(&mut self, e: &Expr, ty: &Type, row: &[Value]) -> Out {
        let v = self.eval(e, row)?;
        if v.is_null() || e.ty == *ty {
            return Ok(v);
        }
        Ok(mysql_types::cast::cast(&v, &e.ty, ty, self.env)?)
    }

    fn or_null(&mut self, e: &Option<Box<Expr>>, ty: &Type, row: &[Value]) -> Out {
        e.as_ref().map_or(Ok(Value::Null), |e| self.eval_as(e, ty, row))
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

    fn answer(&self, n: usize) -> Out<Arc<Vec<Row>>> {
        self.answers[n].as_ref().map(|a| a.rows.clone()).ok_or(Stop::Needs(n))
    }
}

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

    fn eval_as(&mut self, e: &Expr, ty: &Type, row: &[Value]) -> Out {
        let v = self.eval(e, row)?;
        if v.is_null() || e.ty == *ty {
            return Ok(v);
        }
        Ok(mysql_types::cast::cast(&v, &e.ty, ty, self.env)?)
    }

    fn or_null(&mut self, e: &Option<Box<Expr>>, ty: &Type, row: &[Value]) -> Out {
        e.as_ref().map_or(Ok(Value::Null), |e| self.eval_as(e, ty, row))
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

    fn answer(&self, n: usize) -> Out<Arc<Vec<Row>>> {
        self.answers[n].as_ref().map(|a| a.rows.clone()).ok_or(Stop::Needs(n))
    }

    fn call(&mut self, name: &str, values: &[Value], args: &[Expr], ty: &Type) -> Out {
        let types: Vec<&Type> = args.iter().map(|a| &a.ty).collect();
        Ok(mysql_types::call(name, values, &types, ty, self.env)?)
    }
}

pub fn truth(t: Option<bool>) -> Value {
    t.map_or(Value::Null, Value::bool)
}
