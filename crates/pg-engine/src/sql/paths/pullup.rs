//! pull_up_simple_subquery for a FROM item that is one row of constants (`(SELECT 123 AS
//! x) ss`, a subquery without FROM): an inner join with it is its other side, the
//! constants put in for its columns (in the join's clauses, which then restrict that
//! side, and in the row).

use super::*;
use crate::sql::binder::optimize::add_filter;

/// The constants a one-row FROM item without a FROM list returns; or a FROM-clause call
/// of an immutable non-set function over constants, made its value
/// (pull_up_constant_function).
fn const_rel(p: &Plan, ctx: &ExecCtx) -> Option<Vec<Expr>> {
    if let Plan::FunctionScan {
        calls,
        ordinality: false,
        ..
    } = p
        && let [c] = &calls[..]
        && c.ncols == 1
        && c.body.is_none()
        && c.func.srf.is_none()
        && c.func.volatility == 'i'
        && c.args.iter().all(|a| matches!(a, Expr::Const(..)))
        && !matches!(c.ty, DataType::Row(_) | DataType::Record)
    {
        let call = Expr::Call(c.func.clone(), c.args.clone(), c.ty.clone());
        let v = crate::sql::expr::eval_now(&call, &[], ctx).ok()?;
        return Some(vec![Expr::Const(v, c.ty.clone())]);
    }
    // (A one-row VALUES list is pulled up as that row: pull_up_simple_values.)
    // (A projection over such a row composes with it: a rule's `*RULE*` row over a
    // statement's VALUES.)
    let composed;
    let exprs = match p {
        Plan::Project { input, exprs } if matches!(&**input, Plan::One) => exprs,
        Plan::Values { rows, .. } if rows.len() == 1 => &rows[0],
        Plan::Project { input, exprs } if matches!(&**input, Plan::Values { rows, .. } if rows.len() == 1) => {
            let inner = const_rel(input, ctx)?;
            composed = exprs
                .iter()
                .map(|e| {
                    e.clone()
                        .transform(&mut |x| {
                            Ok(match x {
                                Expr::Col(i, t) => inner.get(i).cloned().unwrap_or(Expr::Col(i, t)),
                                x => x,
                            })
                        })
                        .unwrap()
                })
                .collect::<Vec<_>>();
            &composed
        }
        _ => return None,
    };
    // (An uncorrelated sub-select too, is_simple_values takes any expression neither
    // volatile nor returning a set: put in where the column is read, an InitPlan each. A
    // SQL function's call isn't one: its own rules, `lift`'s.)
    let ok = exprs.iter().all(|e| {
        let mut plain = e.columns().is_empty() && !super::expr_volatile_deep(e) && !e.has_outer_refs();
        e.walk(&mut |x| match x {
            Expr::Subquery(s) if !s.params.is_empty() || s.call.is_some() || s.func.is_some() => plain = false,
            Expr::Agg(..) | Expr::Window(..) | Expr::Srf(..) => plain = false,
            _ => {}
        });
        plain
    });
    ok.then(|| exprs.clone())
}

/// eval_const_expressions over `e`, which reads no column, parameter or sub-select: what is immutable
/// is its value. The rest runs with the statement: a plan is kept, and `now()`, a setting or a
/// conversion that goes by one is another value at its next run.
pub(super) fn fold_immutable(e: Expr, ctx: &ExecCtx) -> Expr {
    if matches!(e, Expr::Const(..)) {
        return e;
    }
    if e.is_immutable()
        && let Ok(v) = crate::sql::expr::eval_now(&e, &[], ctx)
    {
        return Expr::Const(v, e.ty());
    }
    e.clone().transform(&mut |x| Ok(fold_node(x, ctx))).unwrap_or(e)
}

/// `fold_immutable` of one node, whose arguments are folded.
fn fold_node(e: Expr, ctx: &ExecCtx) -> Expr {
    let is = |e: &Expr, b: bool| matches!(e, Expr::Const(Value::Bool(v), _) if *v == b);
    let null = |e: &Expr| matches!(e, Expr::Const(Value::Null, _));
    match e {
        Expr::Coalesce(mut args, ty) => {
            args.retain(|a| !null(a));
            if let Some(i) = args.iter().position(Expr::is_const) {
                args.truncate(i + 1);
            }
            match args.first() {
                None => Expr::Const(Value::Null, ty),
                Some(Expr::Const(..)) => args.swap_remove(0),
                Some(_) => Expr::Coalesce(args, ty),
            }
        }
        Expr::And(args) => fold_bool(args, true),
        Expr::Or(args) => fold_bool(args, false),
        // (`CASE 1 WHEN 1`: decided where every comparison with the constant is.)
        Expr::Case { operand: Some(o), whens, else_, ty } if o.is_const() => {
            let put = |c: &Expr| fold_immutable(crate::sql::binder::substitute_case_test(c.clone(), &o), ctx);
            let conds: Vec<Expr> = whens.iter().map(|(c, _)| put(c)).collect();
            if !conds.iter().all(Expr::is_const) {
                return Expr::Case { operand: Some(o), whens, else_, ty };
            }
            let whens = conds.into_iter().zip(whens).map(|(c, (_, r))| (c, r)).collect();
            fold_node(Expr::Case { operand: None, whens, else_, ty }, ctx)
        }
        Expr::Case { operand: None, mut whens, mut else_, ty } => {
            whens.retain(|(c, _)| !is(c, false) && !null(c));
            if let Some(i) = whens.iter().position(|(c, _)| is(c, true)) {
                whens.truncate(i + 1);
                else_ = whens.pop().map(|(_, r)| Box::new(r));
            }
            if whens.is_empty() {
                return else_.map_or(Expr::Const(Value::Null, ty), |e| *e);
            }
            Expr::Case { operand: None, whens, else_, ty }
        }
        Expr::Call(def, args, ty) if def.strict && !def.is_srf() && args.iter().any(null) && !args.iter().any(failed) => {
            let _ = (def, args);
            Expr::Const(Value::Null, ty)
        }
        e => {
            let plain = match &e {
                Expr::Call(def, ..) => !def.is_srf(),
                Expr::Cast(..) | Expr::Relabel(..) | Expr::Not(_) | Expr::IsNull(..) | Expr::BoolTest(..) | Expr::IsDistinct(..)
                | Expr::Case { .. } | Expr::MinMax(..) | Expr::NullIf(..) | Expr::InList(..) | Expr::ArrayOp { .. } | Expr::Array(..)
                | Expr::Row(..) | Expr::Subscript(..) | Expr::Field(..) | Expr::RowCompare(_) => true,
                _ => false,
            };
            if plain
                && e.children().iter().all(|c| c.is_const())
                && e.is_immutable()
                && let Ok(v) = crate::sql::expr::eval_now(&e, &[], ctx)
            {
                return Expr::Const(v, e.ty());
            }
            e
        }
    }
}

/// Whether something in `e`, which is folded, failed to: planning raises its error, and nothing beside it decides first.
fn failed(e: &Expr) -> bool {
    let mut any = false;
    e.walk(&mut |x| {
        any |= matches!(x, Expr::Call(..) | Expr::Cast(..)) && x.children().iter().all(|c| c.is_const()) && x.is_immutable();
    });
    any
}

fn fold_bool(mut args: Vec<Expr>, and: bool) -> Expr {
    let is = |e: &Expr, b: bool| matches!(e, Expr::Const(Value::Bool(v), _) if *v == b);
    if let Some(i) = args.iter().position(|a| is(a, !and))
        && !args[..i].iter().any(failed)
    {
        return Expr::Const(Value::Bool(!and), DataType::Bool);
    }
    args.retain(|a| !is(a, and));
    match args.len() {
        0 => Expr::Const(Value::Bool(and), DataType::Bool),
        1 => args.swap_remove(0),
        _ if and => Expr::And(args),
        _ => Expr::Or(args),
    }
}

impl Planner<'_, '_> {
    pub(super) fn pull_up_consts(&self, p: &mut Plan) {
        // A WHERE can discard a literal row below the target list. Keep its values
        // for substitution: Postgres simplifies the targets before applying the qual.
        let filtered = if let Plan::Project { input, .. } = p
            && let Plan::Filter { input, .. } = &**input
        {
            match &**input {
                Plan::Project { input, exprs } if matches!(&**input, Plan::One) && exprs.iter().all(Expr::is_const) => Some(exprs.clone()),
                Plan::Values { rows, .. } if rows.len() == 1 && rows[0].iter().all(Expr::is_const) => Some(rows[0].clone()),
                _ => None,
            }
        } else {
            None
        };
        match p {
            Plan::With { ctes, body, .. } => {
                for (_, c) in ctes.iter_mut() {
                    self.pull_up_consts(take(c));
                }
                self.pull_up_consts(take(body));
            }
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::ProjectSet { input, .. }
            | Plan::Agg { input, .. }
            | Plan::Window { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Limit { input, .. }
            | Plan::Distinct { input, .. }
            | Plan::LockRows { input, .. }
            | Plan::Barrier { input, .. } | Plan::Context { input, .. } => self.pull_up_consts(take(input)),
            Plan::SetOp { left, right, .. } | Plan::Join { left, right, .. } => {
                self.pull_up_consts(take(left));
                self.pull_up_consts(take(right));
            }
            Plan::Append { inputs, .. } => {
                for i in inputs.iter_mut() {
                    self.pull_up_consts(take(i));
                }
            }
            Plan::Recursive {
                base, recursive, ..
            } => {
                self.pull_up_consts(take(base));
                self.pull_up_consts(take(recursive));
            }
            Plan::Insert(i) => self.pull_up_consts(take(&mut i.source)),
            Plan::Update(u) => self.pull_up_consts(take(&mut u.source)),
            Plan::Delete(d) => self.pull_up_consts(take(&mut d.source)),
            Plan::Merge(m) => self.pull_up_consts(take(&mut m.source)),
            _ => {}
        }
        // pull_up_constant_function: a function in FROM whose call folds to a scalar
        // constant is a one-row item of it.
        if let Plan::Join { meta, .. } = p
            && let Some(fc) = &meta.from_call
            && let Some(e @ Expr::Const(..)) = &fc.call
            && fc.cols.len() == 1
            && !matches!(e.ty(), DataType::Row(_) | DataType::Record)
        {
            *p = Plan::Project {
                input: Arc::new(Plan::One),
                exprs: vec![e.clone()],
            };
        }
        // A filter over a constant row is constant itself: the row, or no rows.
        if let Plan::Filter { input, pred } = p
            && let Some(consts) = const_rel(input, self.ctx)
        {
            let q = pred
                .clone()
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Col(i, t) => consts.get(i).cloned().unwrap_or(Expr::Col(i, t)),
                        x => x,
                    })
                })
                .unwrap();
            let mut plain = q.columns().is_empty() && !q.is_volatile() && !q.has_outer_refs();
            q.walk(&mut |x| plain &= !matches!(x, Expr::Subquery(_) | Expr::Param(..)));
            let q = if plain { fold_immutable(q, self.ctx) } else { q };
            if plain && let Expr::Const(v, _) = &q {
                *p = if matches!(v, Value::Bool(true)) {
                    (**input).clone()
                } else {
                    Plan::Empty {
                        ncols: consts.len(),
                        cols: None,
                        info: None,
                    }
                };
            } else if q.columns().is_empty() && !super::expr_volatile_deep(&q) && !q.has_outer_refs() && pred.columns() != q.columns() {
                // (One with a sub-select: the row's values put in for its columns, its
                // parameters too (ReplaceVarsFromTargetList), a clause of no variable left,
                // the sub-select uncorrelated: a gating qual, an InitPlan.)
                *pred = q;
            }
        }
        // A projection over a one-row FROM item of constants (the item pulled up, an
        // RTE_RESULT): its values put in for its columns, then folded as
        // eval_const_expressions folds the pulled-up query's target list.
        if let Plan::Project { input, exprs } = p
            && !matches!(&**input, Plan::One)
            && let Some(consts) = filtered.or_else(|| const_rel(input, self.ctx))
        {
            let put: Vec<Expr> = exprs
                .iter()
                .map(|e| {
                    e.clone()
                        .transform(&mut |x| {
                            Ok(match x {
                                Expr::Col(i, t) => consts.get(i).cloned().unwrap_or(Expr::Col(i, t)),
                                x => x,
                            })
                        })
                        .unwrap()
                })
                .collect();
            // (One that doesn't fold, a volatile call's, stays an expression over the
            // constants: the item is an RTE_RESULT all the same. Not one with a sub-select,
            // whose parameters may read the item's columns.)
            let folded: Option<Vec<Expr>> = put
                .into_iter()
                .map(|e| {
                    let mut plain = e.columns().is_empty() && !super::expr_volatile_deep(&e) && !e.has_outer_refs();
                    let mut opaque = false;
                    e.walk(&mut |x| {
                        plain &= !matches!(x, Expr::Subquery(_) | Expr::Param(..) | Expr::Agg(..) | Expr::Window(..) | Expr::Srf(..));
                        opaque |= matches!(x, Expr::Subquery(_) | Expr::Param(..) | Expr::Agg(..) | Expr::Window(..) | Expr::Srf(..));
                    });
                    if !plain {
                        return (!opaque && e.columns().is_empty() && !e.has_outer_refs()).then_some(e);
                    }
                    Some(fold_immutable(e, self.ctx))
                })
                .collect();
            if let Some(folded) = folded {
                *exprs = folded;
                if !matches!(&**input, Plan::Filter { .. } | Plan::Empty { .. }) {
                    *input = Arc::new(Plan::One);
                }
            }
        }
        // A FROM call folding to a constant read as it is (no projection above): the
        // item an RTE_RESULT returning the value (pull_up_constant_function).
        if let Plan::FunctionScan { .. } = p
            && let Some(consts) = const_rel(p, self.ctx)
        {
            *p = Plan::Project {
                input: Arc::new(Plan::One),
                exprs: consts,
            };
        }
        // An aggregation without grouping over such an item: its values put in for its
        // columns in the aggregates' arguments, the Result returning none (the item an
        // RTE_RESULT, its Vars replaced).
        if let Plan::Agg { input, groups, sets: None, aggs } = p
            && groups.is_empty()
            && !matches!(&**input, Plan::One)
            && let Some(consts) = const_rel(input, self.ctx)
            && !consts.iter().any(|c| {
                let mut sub = false;
                c.walk(&mut |x| sub |= matches!(x, Expr::Subquery(_)));
                sub
            })
        {
            // (Then simplified, eval_const_expressions over the pulled-up query.)
            let ctx = self.ctx;
            let put = |e: &Expr| -> Expr {
                let e = e
                    .clone()
                    .transform(&mut |x| {
                        Ok(match x {
                            Expr::Col(i, t) => consts.get(i).cloned().unwrap_or(Expr::Col(i, t)),
                            x => x,
                        })
                    })
                    .unwrap();
                let mut plain = !matches!(e, Expr::Const(..)) && !super::expr_volatile_deep(&e) && !e.has_outer_refs();
                e.walk(&mut |x| plain &= !matches!(x, Expr::Col(..) | Expr::Subquery(_) | Expr::Param(..) | Expr::Agg(..) | Expr::Window(..) | Expr::Srf(..)));
                if plain { fold_immutable(e, ctx) } else { e }
            };
            for a in aggs.iter_mut() {
                a.args = a.args.iter().map(put).collect();
                a.direct = a.direct.iter().map(put).collect();
                a.filter = a.filter.as_ref().map(put);
                for k in &mut a.order_by {
                    k.expr = put(&k.expr);
                }
            }
            *input = Arc::new(Plan::One);
        }
        if let Some(out) = lateral_one_row(p) {
            *p = out;
            // (Its range table entry stays: EXPLAIN qualifies the columns.)
            self.removed.set(self.removed.get() + 1);
        }
        if let Some(out) = self.pulled_join(p) {
            *p = out;
        }
        flatten_union_all(p);
    }

    fn pulled_join(&self, p: &Plan) -> Option<Plan> {
        let Plan::Join {
            kind: kind @ (JoinKind::Inner | JoinKind::Left | JoinKind::Right),
            left,
            right,
            cond,
            hash,
            params,
            nleft,
            nright,
            meta,
        } = p
        else {
            return None;
        };
        if !params.is_empty() {
            return None;
        }
        let (nl, nr) = (*nleft, *nright);
        // (On an outer join's preserved side the constants are never nulled: they go into
        // its clauses all the same, the side staying as the row it is.)
        // (An inner join's constant side may be gated by a clause of no variable (a rule's
        // qualification over the statement's VALUES row): the gate goes over the join's
        // other side.)
        let gated = |s: &Plan| -> Option<(Vec<Expr>, Expr)> {
            let Plan::Filter { input, pred } = s else { return None };
            (*kind == JoinKind::Inner && pred.columns().is_empty() && !super::expr_volatile_deep(pred) && !pred.has_outer_refs())
                .then(|| const_rel(input, self.ctx).map(|c| (c, pred.clone())))
                .flatten()
        };
        let (consts, const_left, gate) = match (const_rel(left, self.ctx), const_rel(right, self.ctx)) {
            (_, Some(c)) => (c, false, None),
            (Some(c), _) => (c, true, None),
            _ => match (gated(left), gated(right)) {
                (_, Some((c, g))) => (c, false, Some(g)),
                (Some((c, g)), _) => (c, true, Some(g)),
                _ => return None,
            },
        };
        // (An outer join's nullable constants: in its own clauses only; above it they
        // go NULL with the row, so that side stays, a Result.)
        let outer = *kind != JoinKind::Inner;
        if outer && cond.is_none() && hash.is_none() {
            return None;
        }
        // The join's clauses over the other side's row. (A sub-select among the values: a
        // copy of its own in each place, pullup_replace_vars', its own InitPlan.)
        let value = |i: usize| -> Expr {
            let v = consts[i].clone();
            let mut sub = false;
            v.walk(&mut |x| sub |= matches!(x, Expr::Subquery(_)));
            if !sub {
                return v;
            }
            v.transform(&mut |y| {
                Ok(match y {
                    Expr::Subquery(mut q) => {
                        super::sublinkcopy::make_copy(&mut q);
                        q.tlist = false;
                        Expr::Subquery(q)
                    }
                    y => y,
                })
            })
            .unwrap()
        };
        let subst = |e: Expr| -> Expr {
            e.transform(&mut |x| {
                Ok(match x {
                    Expr::Col(i, t) => {
                        if const_left {
                            if i < nl {
                                value(i)
                            } else if outer {
                                // (An outer join keeps its row.)
                                Expr::Col(i, t)
                            } else {
                                Expr::Col(i - nl, t)
                            }
                        } else if i >= nl {
                            value(i - nl)
                        } else {
                            Expr::Col(i, t)
                        }
                    }
                    x => x,
                })
            })
            .unwrap()
        };
        let mut conds = Vec::new();
        if let Some(c) = cond {
            conds.push(subst(c.clone()));
        }
        if let Some((lk, rk)) = hash {
            let mut b = crate::sql::binder::Binder::new(self.ctx, Vec::new());
            for (i, (a, k)) in lk.iter().zip(rk).enumerate() {
                let unwrap = |k: &Expr| match k {
                    Expr::Call(d, args, _) if d.name == crate::sql::binder::INDETERMINATE_HASH => {
                        args[0].clone()
                    }
                    k => k.clone(),
                };
                let (a, k) = (unwrap(a), unwrap(k).shift_cols(nl as isize));
                // (The clause as written, the constants put in: an inner join's is its
                // class's one source clause then, which generate_base_implied_equalities_const
                // gives back as it is (`1 = t1.a`); one sharing its class with others has its
                // members put first where the filters meet, `ec_const_order`.)
                let (a, k) = if meta.hash_swapped.get(i) == Some(&true) { (k, a) } else { (a, k) };
                let eq = b.builtin_binop("=", subst(a), subst(k)).ok()?;
                conds.push(eq);
            }
        }
        if outer {
            let j = crate::sql::binder::optimize::join(
                &self.cat,
                *kind,
                (**left).clone(),
                (**right).clone(),
                Some(Expr::And(conds)),
                Vec::new(),
                nl,
                nr,
            );
            return Some(j);
        }
        let other = if const_left { right } else { left };
        let mut other = (**other).clone();
        if !conds.is_empty() {
            other = add_filter(&self.cat, other, Expr::And(conds));
        }
        let types = super::analyzejoins::col_types(&other);
        let n_other = if const_left { nr } else { nl };
        // (The values read above: the query's target list's, preprocessed before its
        // quals.)
        let consts: Vec<Expr> = consts
            .into_iter()
            .map(|v| {
                v.transform(&mut |y| {
                    Ok(match y {
                        Expr::Subquery(mut q) => {
                            q.tlist = true;
                            Expr::Subquery(q)
                        }
                        y => y,
                    })
                })
                .unwrap()
            })
            .collect();
        let cols = (0..n_other).map(|i| Expr::Col(i, types.get(i).cloned().unwrap_or(DataType::Unknown)));
        let exprs: Vec<Expr> = if const_left {
            consts.into_iter().chain(cols).collect()
        } else {
            cols.chain(consts).collect()
        };
        let merged = Plan::Project {
            input: Arc::new(other),
            exprs,
        };
        Some(match gate {
            Some(pred) => Plan::Filter {
                input: Arc::new(merged),
                pred,
            },
            None => merged,
        })
    }
}

/// An expression a UNION ALL member's output can be made of (pull_up_simple_union_all's
/// simple subquery target list): nothing volatile, set-returning or nested.
fn simple_target(e: &Expr) -> bool {
    let mut ok = !e.is_volatile();
    e.walk(&mut |x| {
        if matches!(
            x,
            Expr::Subquery(_) | Expr::Agg(..) | Expr::Window(..) | Expr::Srf(..) | Expr::Param(..)
        ) {
            ok = false
        }
    });
    ok
}

/// Nested UNION ALLs as one (pull_up_simple_union_all's flattened append relation): a
/// member that is itself a UNION ALL, through a simple projection of its rows, gives its
/// members, each projected as the outer one says.
fn flatten_union_all(p: &mut Plan) {
    let Plan::Append { inputs, inh: None, .. } = p else {
        return;
    };
    let nested = |i: &Plan| match i {
        Plan::Append { inh: None, .. } => true,
        Plan::Project { input, exprs } => {
            matches!(&**input, Plan::Append { inh: None, .. }) && exprs.iter().all(simple_target)
        }
        _ => false,
    };
    if !inputs.iter().any(|i| nested(i)) {
        return;
    }
    let mut out: Vec<Arc<Plan>> = Vec::new();
    for i in std::mem::take(inputs) {
        if !nested(&i) {
            out.push(i);
            continue;
        }
        let (members, exprs) = match &*i {
            Plan::Append { inputs, .. } => (inputs.clone(), None),
            Plan::Project { input, exprs } => match &**input {
                Plan::Append { inputs, .. } => (inputs.clone(), Some(exprs.clone())),
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };
        let Some(exprs) = exprs else {
            out.extend(members);
            continue;
        };
        for m in members {
            out.push(Arc::new(match &*m {
                Plan::Empty { .. } => Plan::Empty {
                    ncols: exprs.len(),
                    cols: None,
                    info: None,
                },
                // (A member's own projection, composed with the outer one.)
                Plan::Project { input, exprs: inner } if inner.iter().all(simple_target) => {
                    let composed = exprs
                        .iter()
                        .map(|e| {
                            e.clone()
                                .transform(&mut |x| {
                                    Ok(match x {
                                        Expr::Col(k, t) => {
                                            inner.get(k).cloned().unwrap_or(Expr::Col(k, t))
                                        }
                                        x => x,
                                    })
                                })
                                .unwrap()
                        })
                        .collect();
                    Plan::Project {
                        input: input.clone(),
                        exprs: composed,
                    }
                }
                _ => Plan::Project {
                    input: m.clone(),
                    exprs: exprs.clone(),
                },
            }));
        }
    }
    *inputs = out;
}

/// pull_up_simple_subquery of a LATERAL subquery without FROM (an inlined SQL function's
/// body, `(SELECT f(t.x)) ss`): its one row's expressions, over the other side's row, in
/// place of the join.
fn lateral_one_row(p: &Plan) -> Option<Plan> {
    let Plan::Join {
        kind: JoinKind::Inner | JoinKind::Left,
        left,
        right,
        cond: None,
        hash: None,
        params,
        nleft,
        nright,
        meta,
    } = p
    else {
        return None;
    };
    if meta.from_call.is_some() {
        return None;
    }
    // (Without params the right side reads the enclosing frames directly.)
    let framed = !params.is_empty();
    if !framed && !matches!(&**left, Plan::One) {
        return None;
    }
    let exprs = &one_row_exprs(right)?;
    if exprs.len() != *nright {
        return None;
    }
    // (Nothing evaluated apart: sub-selects, set-returning or volatile calls.)
    let mut plain = true;
    for e in exprs {
        plain &= !e.is_volatile();
        e.walk(&mut |x| {
            plain &= !matches!(x, Expr::Subquery(_) | Expr::Srf(..) | Expr::Agg(..) | Expr::Window(..))
        });
    }
    if !plain {
        return None;
    }
    let mut out: Vec<Expr> = (0..*nleft)
        .map(|i| Expr::Col(i, DataType::Unknown))
        .collect();
    let types = super::analyzejoins::col_types(left);
    for (i, e) in out.iter_mut().enumerate() {
        if let Some(t) = types.get(i) {
            *e = Expr::Col(i, t.clone());
        }
    }
    for e in exprs {
        out.push(
            e.clone()
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Outer(1, i, t) if framed => {
                            params.get(i).cloned().unwrap_or(Expr::Outer(1, i, t))
                        }
                        Expr::Outer(l, i, t) if framed && l > 1 => Expr::Outer(l - 1, i, t),
                        // (A field of a whole-row argument: its column.)
                        Expr::Field(r, i, t) => match *r {
                            Expr::Row(items, _) if i < items.len() && items[i].ty() == t => {
                                items.into_iter().nth(i).expect("checked")
                            }
                            r => Expr::Field(Box::new(r), i, t),
                        },
                        x => x,
                    })
                })
                .ok()?,
        );
    }
    Some(Plan::Project {
        input: Arc::new(crate::sql::plan::mark_phv_eval(left)),
        exprs: out,
    })
}

/// The expressions of a one-row plan of projections over no input (composed).
fn one_row_exprs(p: &Plan) -> Option<Vec<Expr>> {
    match p {
        Plan::Project { input, exprs } if matches!(&**input, Plan::One) => Some(exprs.clone()),
        Plan::Project { input, exprs } => {
            let below = one_row_exprs(input)?;
            exprs
                .iter()
                .map(|e| {
                    e.clone()
                        .transform(&mut |x| {
                            Ok(match x {
                                Expr::Col(i, t) => below.get(i).cloned().unwrap_or(Expr::Col(i, t)),
                                x => x,
                            })
                        })
                        .ok()
                })
                .collect()
        }
        _ => None,
    }
}
