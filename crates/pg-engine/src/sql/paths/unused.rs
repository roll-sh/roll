//! remove_unused_subquery_outputs: the output columns of a subquery (or view) that nothing
//! above reads aren't computed, so an error one would raise (`1/0`) doesn't happen.
//! Volatile and set-returning ones still run, as do those a sort, grouping, DISTINCT or set
//! operation uses.

use super::*;

/// contain_volatile_functions: a sub-select counts by what it runs, not as volatile itself.
pub(super) fn volatile(e: &Expr) -> bool {
    let mut v = false;
    e.walk(&mut |x| match x {
        Expr::Call(d, ..) if d.volatility == 'v' => v = true,
        Expr::Subquery(s) => match s.func {
            Some('i' | 's') => {}
            Some(_) => v = true,
            None => v |= plan_volatile(&s.plan),
        },
        _ => {}
    });
    v
}

pub(super) fn plan_volatile(p: &Plan) -> bool {
    if p.writes() {
        return true;
    }
    let mut es = Vec::new();
    crate::sql::explain::node_exprs(p, &mut es);
    if es.iter().any(|e| volatile(e)) {
        return true;
    }
    match p {
        Plan::FunctionScan { calls, .. } | Plan::ProjectSet { srfs: calls, .. }
            if calls
                .iter()
                .any(|c| c.func.volatility == 'v' || c.body.as_deref().is_some_and(plan_volatile)) =>
        {
            return true;
        }
        Plan::PlCall { func, .. } if func.volatility == 'v' => return true,
        // (A SQL function's statement: by what the function is declared, contain_volatile_functions.)
        Plan::Context { volatile: true, .. } => return true,
        _ => {}
    }
    crate::sql::explain::plan_children(p).iter().any(|c| plan_volatile(c))
}

/// An output column to drop: not volatile, not set-returning (and not a constant already).
fn droppable(e: &Expr) -> bool {
    let mut srf = false;
    e.walk(&mut |x| srf |= matches!(x, Expr::Srf(..)));
    // (A column read costs nothing and raises nothing: left alone, so the plan's
    // shapes — an inheritance member's projection of the parent's columns — stay.)
    !srf && !matches!(e, Expr::Const(..) | Expr::Col(..)) && !volatile(e)
}

/// A query level's FROM is one table (preprocess_minmax_aggregates: a single RangeTblRef to a
/// relation, an inheritance parent too, or a flattened UNION ALL), filtered or projected.
fn one_table(p: &Plan) -> bool {
    match p {
        Plan::Scan(_) => true,
        Plan::Filter { input, .. } | Plan::Project { input, .. } => one_table(input),
        Plan::Append { inputs, .. } => inputs.iter().all(|c| one_table(c)),
        _ => false,
    }
}

impl Planner<'_, '_> {
    /// `p` is a FROM subquery whose whole row goes up the plan, its row mark's copy (ROW_MARK_COPY: one an UPDATE, DELETE
    /// or MERGE joins, or of a level that locks rows): all its columns are read, so each is computed and can fail.
    pub(super) fn copy_marked(&self, p: &Plan) -> bool {
        matches!(p, Plan::Barrier { rti, .. } if rti.0 != 0 && self.copy_marks.borrow().contains(&rti.0))
    }

    /// `p` is a UNION ALL of the FROM of a level with row marks: its mark is its whole row (`ROW(..)` in each arm), as a
    /// subquery's planned apart is. Or one that isn't merged into the query (`union_apart`): a set operation's subquery, of which
    /// every column is computed whatever is read of it (remove_unused_subquery_outputs leaves it alone).
    pub(super) fn whole_union(&self, p: &Plan) -> bool {
        super::union_apart(p) || self.level_marked.get() && matches!(p, Plan::Append { inh: None, pw: None, alias: Some(_), .. })
    }

    /// Whether a relation of the level in `p` has a row mark: its ctid or whole row goes to the level's target list
    /// (preprocess_targetlist), so a join to it isn't removed (join_is_removable: attr_needed).
    pub(super) fn row_marked(&self, p: &Plan) -> bool {
        match p {
            Plan::Scan(s) => s.mark.is_some() || (s.rti.0 != 0 && self.ref_marks.borrow().contains(&s.rti.0)),
            Plan::FunctionScan { rti, .. } | Plan::Values { rti, .. } | Plan::CteScan { rti, .. } | Plan::Barrier { rti, .. } => {
                rti.0 != 0 && self.copy_marks.borrow().contains(&rti.0)
            }
            p => crate::sql::explain::plan_inputs(p).into_iter().any(|c| self.row_marked(c)),
        }
    }

    /// remove_unused_subquery_outputs on a query level's select list (its top projection,
    /// under a LIMIT, sort or row locking): an output nothing reads that isn't a sort or
    /// group key, volatile or set-returning is a NULL — plain columns too (`drop_unused_outputs`
    /// leaves those to the projections below).
    pub(super) fn null_unused_level_outputs(&self, p: &mut Plan, needed: &[bool]) {
        if needed.iter().all(|n| *n) {
            return;
        }
        match p {
            Plan::Limit { .. } | Plan::Sort { .. } | Plan::LockRows { .. } => {
                let n = child_needs(p, needed).pop().unwrap_or_default();
                let (Plan::Limit { input, .. } | Plan::Sort { input, .. } | Plan::LockRows { input, .. }) = p else {
                    unreachable!()
                };
                self.null_unused_level_outputs(take(input), &n);
            }
            Plan::Project { input, exprs } => {
                // (Over an aggregation its group keys are sort / group clauses' outputs; over a
                // set-returning projection the calls' outputs stay.)
                let keys = match &**input {
                    Plan::Agg { groups, .. } => groups.len(),
                    Plan::ProjectSet { .. } | Plan::Window { .. } | Plan::Distinct { .. } => return,
                    _ => 0,
                };
                for (i, e) in exprs.iter_mut().enumerate() {
                    // (A constant too: makeNullConst replaces whatever isn't volatile or
                    // set-returning.)
                    if !needed.get(i).copied().unwrap_or(true)
                        && (matches!(e, Expr::Col(j, _) if *j >= keys)
                            || matches!(e, Expr::Const(v, _) if !matches!(v, Value::Null)))
                    {
                        *e = Expr::Const(Value::Null, e.ty());
                    }
                }
            }
            _ => {}
        }
    }

    /// `needed`: the columns of `p`'s row its consumers read.
    pub(super) fn drop_unused_outputs(&self, p: &mut Plan, needed: &[bool]) {
        let all: Vec<bool>;
        // (Of a level planned apart: its own marks.)
        let marked = match &*p {
            Plan::Barrier { input, .. } => {
                super::rowmarks::level_marked(input, false) || self.level_marked.get() && super::rowmarks::taken_in(p)
            }
            _ => self.level_marked.get(),
        };
        let _marked = FlagScope::set(&self.level_marked, marked);
        let needed = if self.copy_marked(p) || self.whole_union(p) {
            all = vec![true; crate::sql::binder::plan_width(p)];
            &all
        } else {
            needed
        };
        let unused = |i: usize| !needed.get(i).copied().unwrap_or(true);
        // (An aggregation returning its row as it is, a query level's top: a projection of
        // it, its unread aggregates NULL, so they aren't computed.)
        if let Plan::Agg { groups, aggs, sets: None, .. } = &*p
            && aggs.iter().enumerate().any(|(k, a)| {
                unused(groups.len() + k)
                    && !a.args.iter().chain(&a.direct).chain(&a.filter).any(volatile)
                    && !a.order_by.iter().any(|o| volatile(&o.expr))
            })
        {
            let types = super::analyzejoins::col_types(p);
            let input = std::mem::replace(p, Plan::One);
            *p = Plan::Project {
                input: Arc::new(input),
                exprs: types.into_iter().enumerate().map(|(i, t)| Expr::Col(i, t)).collect(),
            };
        }
        match p {
            Plan::Project { input, exprs } => {
                // (Over a ProjectSet: an expression of a call's value is set-returning.)
                let srf_cols: Vec<usize> = match &**input {
                    Plan::ProjectSet {
                        input: pin,
                        exprs: pexprs,
                        ..
                    } => {
                        let iw = crate::sql::binder::plan_width(pin);
                        (0..pexprs.len())
                            .filter(|&k| pexprs[k].columns().iter().any(|&c| c >= iw))
                            .collect()
                    }
                    _ => Vec::new(),
                };
                for (i, e) in exprs.iter_mut().enumerate() {
                    if unused(i) && droppable(e) && !e.columns().iter().any(|c| srf_cols.contains(c)) {
                        *e = Expr::Const(Value::Null, e.ty());
                    }
                }
            }
            Plan::ProjectSet { input, exprs, .. } => {
                // (Not those over the calls' values: the calls run anyway.)
                let iw = crate::sql::binder::plan_width(input);
                for (i, e) in exprs.iter_mut().enumerate() {
                    if unused(i) && droppable(e) && e.columns().iter().all(|&c| c < iw) {
                        *e = Expr::Const(Value::Null, e.ty());
                    }
                }
            }
            _ => {}
        }
        // An aggregate the projection above doesn't read isn't computed either.
        if let Plan::Project { input, exprs } = p
            && let Plan::Agg { groups, aggs, .. } = &**input
        {
            let ng = groups.len();
            let mut read = vec![false; ng + aggs.len()];
            for (i, e) in exprs.iter().enumerate() {
                if !unused(i) || !matches!(e, Expr::Col(..)) {
                    mark(&mut read, e);
                }
            }
            let gone: Vec<usize> = (0..aggs.len())
                .filter(|&k| {
                    let a = &aggs[k];
                    !read[ng + k]
                        && !a.args.iter().chain(&a.direct).chain(&a.filter).any(volatile)
                        && !a.order_by.iter().any(|o| volatile(&o.expr))
                })
                .collect();
            if !gone.is_empty() {
                let Plan::Agg { aggs, .. } = take(input) else { unreachable!() };
                for &k in gone.iter().rev() {
                    aggs.remove(k);
                }
                for e in exprs.iter_mut() {
                    // (An unread column of a dropped aggregate: NULL.)
                    if let Expr::Col(i, t) = e
                        && *i >= ng
                        && gone.contains(&(*i - ng))
                    {
                        *e = Expr::Const(Value::Null, t.clone());
                        continue;
                    }
                    *e = std::mem::replace(e, Expr::Const(Value::Null, DataType::Unknown))
                        .transform(&mut |x| {
                            Ok(match x {
                                Expr::Col(i, t) if i >= ng => {
                                    let below = gone.iter().filter(|&&k| ng + k < i).count();
                                    Expr::Col(i - below, t)
                                }
                                x => x,
                            })
                        })
                        .unwrap();
                }
                // No aggregate left to compute, no grouping, one table: the path
                // preprocess_minmax_aggregates makes of a level whose aggregates are all
                // MIN / MAX holds for none at all, and costs nothing: a Result, one row
                // whatever the table holds, which is never read.
                if let Plan::Agg { input: below, groups, sets: None, aggs } = &**input
                    && groups.is_empty()
                    && aggs.is_empty()
                    && one_table(below)
                {
                    *take(input) = Plan::One;
                }
            }
        }
        // A window function the projection above doesn't read isn't computed either
        // (remove_unused_subquery_outputs makes that output of the subquery a NULL), and a
        // window left without functions is not active: no WindowAgg, and no Sort for it. The
        // rows then come as the windows' input gives them, as PostgreSQL's.
        let mut scan_of: Option<Arc<(String, Vec<String>)>> = None;
        if let Plan::Project { input, exprs } = p
            && let Plan::Window { input: wi, calls } = &**input
        {
            let nin = crate::sql::binder::plan_width(wi);
            let mut read = vec![false; nin + calls.len()];
            for (i, e) in exprs.iter().enumerate() {
                if !unused(i) || !matches!(e, Expr::Col(..)) {
                    mark(&mut read, e);
                }
            }
            // (A volatile argument keeps the function: contain_volatile_functions over the
            // output. The window's own keys are no part of it.)
            let runs = |c: &crate::sql::plan::WindowCall| {
                c.args.iter().any(volatile)
                    || matches!(&c.func, crate::sql::plan::WinFunc::Agg(a) if a.args.iter().chain(&a.filter).any(volatile))
            };
            let gone: Vec<usize> = (0..calls.len()).filter(|&k| !read[nin + k] && !runs(&calls[k])).collect();
            if !gone.is_empty() {
                let all = gone.len() == calls.len();
                let below = wi.clone();
                // (The subquery whose top this projection was: its scan stays, a subquery
                // planned apart now, `Plan::Barrier`. Not one reading a value of the query
                // above: its expressions count their levels as part of that query's.)
                let sub = calls
                    .first()
                    .filter(|c| all && c.sub_top)
                    .and_then(|c| c.subquery.clone())
                    .filter(|info| info.1.len() == exprs.len());
                for e in exprs.iter_mut() {
                    // (An unread column of a dropped function: NULL.)
                    if let Expr::Col(i, t) = e
                        && *i >= nin
                        && gone.contains(&(*i - nin))
                    {
                        *e = Expr::Const(Value::Null, t.clone());
                        continue;
                    }
                    *e = std::mem::replace(e, Expr::Const(Value::Null, DataType::Unknown))
                        .transform(&mut |x| {
                            Ok(match x {
                                Expr::Col(i, t) if i >= nin => {
                                    let before = gone.iter().filter(|&&k| nin + k < i).count();
                                    Expr::Col(i - before, t)
                                }
                                x => x,
                            })
                        })
                        .unwrap();
                }
                if all {
                    *input = below;
                    scan_of = sub;
                } else {
                    let Plan::Window { calls, .. } = take(input) else { unreachable!() };
                    // (The windows' input target stays with their first call.)
                    let target = calls.first().and_then(|c| c.input_target.clone());
                    for &k in gone.iter().rev() {
                        calls.remove(k);
                    }
                    if let Some(c) = calls.first_mut()
                        && c.input_target.is_none()
                    {
                        c.input_target = target;
                    }
                }
            }
        }
        if let Some(info) = scan_of
            && !crate::exec::reads_enclosing(p, 0)
        {
            let level = std::mem::replace(p, Plan::One);
            *p = Plan::Barrier {
                input: Arc::new(level),
                alias: info.0.clone(),
                cols: info.1.clone(),
                secure: false,
                sorted: None,
                path: None,
                rti: Default::default(),
                copies: Vec::new(),
            };
        }
        let mut needs = child_needs(p, needed);
        // DISTINCT ON: its keys (the sort below has them too) and what's read.
        if let Plan::Distinct { input, on: Some(on), .. } = &*p {
            let mut n = vec![false; crate::sql::binder::plan_width(input)];
            for (i, x) in needed.iter().enumerate() {
                if *x && i < n.len() {
                    n[i] = true;
                }
            }
            on.iter().for_each(|e| mark(&mut n, e));
            needs = vec![n];
        }
        let mut needs = needs.into_iter();
        let mut visit = |c: &mut Arc<Plan>| {
            let n = needs
                .next()
                .unwrap_or_else(|| vec![true; crate::sql::binder::plan_width(c)]);
            self.drop_unused_outputs(take(c), &n);
        };
        match p {
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::ProjectSet { input, .. }
            | Plan::Agg { input, .. }
            | Plan::Window { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Limit { input, .. }
            | Plan::Distinct { input, .. }
            | Plan::LockRows { input, .. }
            | Plan::Barrier { input, .. } | Plan::Context { input, .. } => visit(input),
            Plan::Join { left, right, .. } => {
                visit(left);
                visit(right);
            }
            // (Not into an inheritance tree's members: scans of the parent's columns.)
            // (A UNION ALL appendrel's members' outputs are its translated vars, which
            // Postgres simplifies all: a constant left unfolded there (it failed to fold)
            // stays, to fail the statement.)
            Plan::Append { inputs, inh: None, .. } => {
                for c in inputs.iter_mut() {
                    let mut n = needs
                        .next()
                        .unwrap_or_else(|| vec![true; crate::sql::binder::plan_width(c)]);
                    if let Plan::Project { exprs, .. } = &**c {
                        for (k, e) in exprs.iter().enumerate() {
                            if k < n.len() && !crate::sql::binder::fold::candidates_in(std::slice::from_ref(e)).is_empty() {
                                n[k] = true;
                            }
                        }
                    }
                    self.drop_unused_outputs(take(c), &n);
                }
            }
            // (Each arm's whole row: the set operation compares them.)
            Plan::SetOp { left, right, .. } => {
                for c in [left, right] {
                    let w = crate::sql::binder::plan_width(c);
                    self.drop_unused_outputs(take(c), &vec![true; w]);
                }
            }
            Plan::With { body, .. } => visit(body),
            // (Of what a write is joined with: what it reads of it, `child_needs`.)
            Plan::Update(u) => visit(&mut u.source),
            Plan::Delete(d) => visit(&mut d.source),
            Plan::Merge(m) => visit(&mut m.source),
            _ => {}
        }
    }
}
