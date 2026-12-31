//! EvalPlanQual: what a statement does with a row that another transaction changed while the statement waited for its
//! lock (READ COMMITTED). The row's newest version is put beside the same rows of the other tables, and everything the
//! statement asked of the pair is asked again: UPDATE and DELETE (`Recheck`), MERGE (`put_newer`), SELECT ... FOR
//! UPDATE / SHARE (`relocked`). A foreign key's actions, of one table each, take theirs from `scan::lock_current`.

use super::{ExecCtx, Row};
use crate::catalog::Table;
use crate::error::Result;
use crate::sql::expr::{Expr, Joined, Subquery, SubqueryKind, eval, eval_bool};
use crate::sql::plan::{Asked, Plan};
use crate::types::Value;
use std::rc::Rc;
use std::sync::Arc;

/// What a table's scans give in a recheck.
#[derive(Clone)]
pub enum Test {
    /// One row, by its key: its newest version when the lock found one, else the version the statement read.
    Row(Vec<u8>, Option<bytes::Bytes>),
    /// None: it had no row there (an outer join's nullable side).
    Absent,
    /// What they read without one.
    Reads,
}

impl Test {
    /// The row as it was read, by its key as a scan returns it.
    fn of(key: &Value) -> Test {
        match key {
            Value::Bytea(k) => Test::Row(k.to_vec(), None),
            _ => Test::Absent,
        }
    }
}

pub fn key_table(key: &[u8]) -> u32 {
    key.get(..4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// The first row that `take` takes of `plan` run with `tests`, one for each of its tables (`level_scans`).
pub fn run(plan: &Arc<Plan>, tests: Vec<Test>, ctx: &ExecCtx, mut take: impl FnMut(&Row) -> Result<bool>) -> Result<Option<Row>> {
    let groups = if tests.is_empty() { Vec::new() } else { crate::sql::paths::level_scans(plan) };
    if groups.len() != tests.len() {
        return Err(crate::error::internal("EvalPlanQual: row marks and scans differ"));
    }
    let snap = ctx.snapshot();
    let mut rows = super::EpqRows::default();
    for (scans, test) in groups.iter().zip(tests) {
        let test = match test {
            Test::Reads => continue,
            Test::Absent => None,
            Test::Row(k, Some(b)) => Some((k, b)),
            // (A foreign table's mark is a copy of its row, ROW_MARK_COPY: the key holds
            // it, `scan::copy_key`; nothing to read.)
            Test::Row(k, None) if scans.iter().any(|s| s.table.foreign.is_some() && s.table.oid == key_table(&k)) => {
                Some((k, bytes::Bytes::new()))
            }
            Test::Row(k, None) => {
                let b = match snap.as_deref() {
                    Some(s) => ctx.txn.borrow().get_snap(&k, s)?,
                    None => ctx.txn.borrow().get(&k)?,
                };
                b.map(|b| (k, b))
            }
        };
        for s in scans {
            let mine = test.clone().filter(|(k, _)| key_table(k) == s.table.oid);
            rows.insert(*s as *const crate::sql::plan::ScanPlan as usize, mine);
        }
    }
    let prev = ctx.epq.replace(Some(Rc::new(rows)));
    // (Not counted in EXPLAIN ANALYZE's numbers.)
    let instr = ctx.instr.borrow_mut().take();
    let r = super::nodes::open(plan, ctx).and_then(|mut n| {
        while let Some(row) = n.next(ctx)? {
            if take(&row)? {
                return Ok(Some(row));
            }
        }
        Ok(None)
    });
    *ctx.instr.borrow_mut() = instr;
    *ctx.epq.borrow_mut() = prev;
    r
}

/// A target row's newest version `bytes` in place of the one read in the joined row `src`, from `at`: its columns, as
/// the named table's (`map`: it is a member's), and with `sys` its system columns after the key. Returns the version.
pub fn put_newer(src: &mut Row, at: usize, sys: bool, (t, map, key): (&Table, Option<&[Option<usize>]>, &[u8]), bytes: &[u8], ctx: &ExecCtx) -> Result<Row> {
    let fresh = super::scan::decode_table_row(t, bytes)?;
    let named = match map {
        Some(map) => crate::sql::plan::row_as_parent(map, &fresh),
        None => fresh.clone(),
    };
    let n = named.len();
    src.splice(at..at + n, named);
    if sys {
        src.splice(at + n + 1..at + n + 1 + super::scan::NUM_SYS_COLS, super::scan::version_sys(t.oid, key, bytes, ctx)?);
    }
    Ok(fresh)
}

/// What an UPDATE or DELETE asks again of a row changed meanwhile.
pub struct Recheck<'p> {
    /// The columns of the table named.
    pub ncols: usize,
    /// Over the source's row (`UpdatePlan::recheck`).
    pub asked: &'p Asked,
    pub source: &'p Plan,
    pub sys: bool,
    /// `ExecCtx::begin_recheck`'s.
    pub twice: bool,
}

impl Recheck<'_> {
    /// `src`, the source's row, gets the newest version (`bytes`) of its target's row, beside the same rows of the
    /// other tables, and the condition is checked again. The version, or None: the statement passes this pair over
    /// (the row may come again beside other rows).
    pub fn newer(&self, src: &mut Row, target: (&Table, Option<&[Option<usize>]>, &[u8]), bytes: &bytes::Bytes, ctx: &ExecCtx) -> Result<Option<Row>> {
        let read = self.asked.quals.iter().any(|q| finds(q) || with_by_row(q)).then(|| src.clone());
        let by_row = read.as_ref().filter(|_| self.asked.quals.iter().any(with_by_row)).map(|r| Rc::new(r.clone()));
        begin(self.asked.secure.iter().chain(&self.asked.quals), src, self.twice, ctx)?;
        let alike = reads_alike(self.source);
        let fresh = put_newer(src, 0, self.sys, target, bytes, ctx)?;
        // (A policy is asked of the row as it is now, and so is a WITH in it.)
        for q in &self.asked.secure {
            if !ctx.in_recheck(false, || eval_bool(q, src, ctx))? {
                return Ok(None);
            }
        }
        for q in in_turn(self.source, &self.asked.quals, false, &|_| false) {
            let held = match (&read, q) {
                (Some(read), q) if asked_in_turn(q) => asked_again(q, read, src, ctx)?,
                _ => ctx.read_for(by_row.clone(), || ctx.in_recheck(alike, || holds(q, src, ctx)))?,
            };
            if !held {
                return Ok(None);
            }
        }
        // (A TID scan's condition, on the new version's TID.)
        if let Some(tid) = super::scan::stored_tid(bytes)
            && super::scan::tid_recheck(self.source, target.0.oid, tid, ctx)? == Some(false)
        {
            return Ok(None);
        }
        if let Some(read) = read {
            for q in &self.asked.quals {
                if !found_again(q, &read, src, ctx)? {
                    return Ok(None);
                }
            }
        }
        Ok(Some(fresh))
    }
}

/// A row is to be asked again: the InitPlans of its conditions `quals` have their values first, if they aren't there yet, the statement's
/// (EvalPlanQualStart copies the parent's, and has it make them).
pub(super) fn begin<'q>(quals: impl Iterator<Item = &'q Expr>, row: &Row, twice: bool, ctx: &ExecCtx) -> Result<()> {
    if !ctx.makes_init_plans() {
        let mut init = Vec::new();
        quals.for_each(|q| {
            q.walk(&mut |x| {
                if let Expr::Subquery(s) = x
                    && s.func.is_none()
                    && s.params.is_empty()
                    && !matches!(s.kind, SubqueryKind::Any | SubqueryKind::All)
                    && crate::sql::explain::plan_observable(&s.plan)
                {
                    init.push(&**s);
                }
            });
        });
        for s in init {
            ctx.eval_subquery(s, row)?;
        }
    }
    ctx.begin_recheck(twice);
    Ok(())
}

/// The conditions of `plan`'s own query level, for `begin`.
fn level_exprs(plan: &Plan) -> Vec<Expr> {
    fn go(p: &Plan, out: &mut Vec<Expr>) {
        let mut exprs = Vec::new();
        crate::sql::explain::node_exprs(p, &mut exprs);
        out.extend(exprs.into_iter().cloned());
        crate::sql::explain::plan_inputs(p).iter().for_each(|c| go(c, out));
    }
    let mut out = Vec::new();
    if crate::sql::explain::plan_observable(plan) {
        go(plan, &mut out);
    }
    out
}

/// Conditions `quals` of `plan`'s rows, each AND apart, in the order a recheck asks them, which runs the plan for one row of each table and stops at
/// the first that finds none: a table's own as it is read, those with a sub-select last, then a join's once both its sides are there (before the
/// inner side's own where that is looked up by them). Conditions over an outer join wait for it where they read its nullable side; those of its own ON
/// (`on`: of the topmost join) where they read the other. A sub-select that is a join (none of those `none_joined` says) is
/// taken for one with the table it reads, after that one's own conditions and before other joins: it leaves fewer rows. As written, where asking or not asking one can't be seen later.
pub(super) fn in_turn<'q>(plan: &Plan, quals: &'q [Expr], on: bool, none_joined: &dyn Fn(&Expr) -> bool) -> Vec<&'q Expr> {
    use crate::sql::plan::JoinKind;
    fn apart<'q>(q: &'q Expr, out: &mut Vec<&'q Expr>) {
        match q {
            Expr::And(all) => all.iter().for_each(|q| apart(q, out)),
            q => out.push(q),
        }
    }
    /// The tables there once a scan or join has run, and whether it asks only what reads several.
    type Turn = (Vec<usize>, bool);
    /// `p`'s turns are put after `turns`, none where they wait for a join above (`waits`). Its columns' tables, and all its tables.
    fn walk(p: &Plan, tables: &mut usize, turns: &mut Vec<Turn>, on: bool, waits: bool) -> (Vec<Option<usize>>, Vec<usize>) {
        match p {
            Plan::Project { input, exprs } => {
                let (cols, all) = walk(input, tables, turns, on, waits);
                (exprs.iter().map(|e| if let Expr::Col(c, _) = e { cols.get(*c).copied().flatten() } else { None }).collect(), all)
            }
            Plan::Filter { input, .. } | Plan::Context { input, .. } | Plan::Sort { input, .. } | Plan::Limit { input, .. } => walk(input, tables, turns, on, waits),
            Plan::Join { kind, left, right, hash, params, nleft, meta, .. } => {
                let hashed = hashes(meta, hash.is_some());
                let null = (matches!(kind, JoinKind::Right | JoinKind::Full), matches!(kind, JoinKind::Left | JoinKind::Full));
                let null = if on { (null.1, null.0) } else { null };
                let (lwaits, rwaits) = (waits || null.0, waits || null.1);
                let ((mut cols, mut all), (rcols, rall)) = if hashed && !meta.outer_first {
                    let r = walk(right, tables, turns, false, rwaits);
                    (walk(left, tables, turns, false, lwaits), r)
                } else {
                    let l = walk(left, tables, turns, false, lwaits);
                    let at = turns.len();
                    let r = walk(right, tables, turns, false, rwaits);
                    if (meta.indexed || !params.is_empty()) && !waits && !rwaits {
                        turns.insert(at, (l.1.iter().chain(&r.1).copied().collect(), true));
                    }
                    (l, r)
                };
                cols.resize(*nleft, None);
                if !matches!(kind, JoinKind::Semi | JoinKind::Anti) {
                    cols.extend(rcols);
                }
                all.extend(rall);
                if !waits {
                    turns.push((all.clone(), false));
                }
                (cols, all)
            }
            p => {
                let t = *tables;
                *tables += 1;
                if !waits {
                    turns.push((vec![t], false));
                }
                (vec![Some(t); crate::sql::binder::optimize::width(p)], vec![t])
            }
        }
    }
    let mut left = Vec::new();
    quals.iter().for_each(|q| apart(q, &mut left));
    let seen = |q: &Expr| {
        let mut seen = q.is_volatile();
        q.walk(&mut |x| seen = seen || matches!(x, Expr::Subquery(s) if crate::sql::explain::plan_observable(&s.plan)));
        seen
    };
    if left.len() < 2 || !left.iter().any(|q| seen(q)) {
        return left;
    }
    let (joined, mut left): (Vec<_>, Vec<_>) = left.into_iter().partition(|q| matches!(q, Expr::Subquery(s) if made_join(s)) && !none_joined(q));
    let joins = joined.len();
    let (mut tables, mut turns) = (0, Vec::new());
    let (cols, _) = walk(plan, &mut tables, &mut turns, on, false);
    // (Those of one table are in the order the plan has them, by their costs.)
    let planned = std::cell::RefCell::new(Vec::new());
    super::anywhere(plan, 0, false, &|_| false, &|x, _| {
        if let Expr::Subquery(s) = x {
            planned.borrow_mut().push(s.id);
        }
        false
    });
    let planned = planned.into_inner();
    let place = |q: &Expr| {
        let mut first = None;
        q.walk(&mut |x| {
            if let (None, Expr::Subquery(s)) = (first, x) {
                first = Some(planned.iter().position(|&id| id == s.id).unwrap_or(usize::MAX));
            }
        });
        first.map_or(0, |p| p.saturating_add(1))
    };
    left.sort_by_key(|q| place(q));
    left.extend(joined);
    let reads = |q: &Expr| q.columns().iter().map(|&c| cols.get(c).copied().flatten()).collect::<Option<std::collections::BTreeSet<usize>>>();
    let mut asked = Vec::with_capacity(left.len());
    let mut take = |left: &mut Vec<&'q Expr>, now: &dyn Fn(&Expr) -> bool| {
        left.retain(|q| {
            let now = now(q);
            if now {
                asked.push(*q);
            }
            !now
        });
    };
    take(&mut left, &|q| q.columns().is_empty() && !seen(q));
    for (there, several) in turns {
        take(&mut left, &|q| reads(q).is_some_and(|r| !r.is_empty() && (!several || r.len() > 1) && r.iter().all(|t| there.contains(t))));
    }
    take(&mut left, &|_| true);
    debug_assert!(asked.len() >= joins);
    asked
}

/// Whether row security or a security barrier has conditions in `plan`'s query level: a recheck that runs it asks those of the row as it is now
/// (`Recheck::newer`).
fn secured(plan: &Plan) -> bool {
    match plan {
        Plan::Scan(s) => s.secured.is_some(),
        Plan::Barrier { secure: true, .. } => true,
        p => crate::sql::explain::plan_inputs(p).iter().any(|c| secured(c)),
    }
}

/// Whether a join is a hash join: one the planner chose no method for is, if it has keys (`JoinMeta::method`).
fn hashes(meta: &crate::sql::plan::JoinMeta, keys: bool) -> bool {
    match meta.method {
        Some(m) => m == crate::sql::plan::JoinMethod::Hash,
        None => keys,
    }
}

/// Whether every WITH in `plan`'s conditions that reads the row outside was read for the row given last, as PostgreSQL's was. So where a side is read to its
/// end before a row is given (sorted, or hashed), and a row at a time on the outer side of a join. A nested loop reads its inner side to its end too where
/// several of its rows may match, but stops at one that is unique, as a merge join does past a match; ours may not.
pub(super) fn reads_alike(plan: &Plan) -> bool {
    use crate::sql::plan::JoinMethod;
    let by_row = |p: &Plan| super::anywhere(p, 0, false, &|p| matches!(p, Plan::With { ctes, .. } if ctes.iter().any(|(_, c)| super::reads_enclosing(c, 0))), &|_, _| false);
    match plan {
        Plan::Scan(_) | Plan::Sort { .. } | Plan::Append { inh: Some(_), .. } => true,
        Plan::Project { input, .. } | Plan::Filter { input, .. } | Plan::Context { input, .. } | Plan::Limit { input, .. } => reads_alike(input),
        Plan::Join { left, hash, meta, .. } if hashes(meta, hash.is_some()) => reads_alike(left),
        Plan::Join { left, right, cond, meta, .. } => {
            let with = |e: &Expr| {
                let mut with = false;
                e.walk(&mut |x| with = with || matches!(x, Expr::Subquery(s) if by_row(&s.plan)));
                with
            };
            let merge = matches!(meta.method, Some(JoinMethod::Merge));
            reads_alike(left) && (!merge || matches!(**left, Plan::Sort { .. }) || !by_row(left)) && (matches!(**right, Plan::Sort { .. }) || !merge && !meta.inner_unique || !by_row(right)) && !cond.as_ref().is_some_and(with)
        }
        p => !by_row(p),
    }
}

/// Whether PostgreSQL reads the rows of ANY sub-select `s` of no row outside only as far as one that matches, keeping those (a Materialize): no hash table
/// is made of them where the test isn't all of columns, as `true = x` isn't (it is `x`). Ours are all read at once: at a recheck, for each row anew.
pub(super) fn read_in_part(s: &Subquery) -> bool {
    s.kind == SubqueryKind::Any && s.params.is_empty() && s.left.iter().any(|e| matches!(e, Expr::Const(Value::Bool(_), _)))
}

pub(super) fn with_by_row(e: &Expr) -> bool {
    let mut with = false;
    e.walk(&mut |x| {
        if let Expr::Subquery(s) = x {
            with = with || super::anywhere(&s.plan, 0, false, &|p| matches!(p, Plan::With { ctes, .. } if ctes.iter().any(|(_, c)| super::reads_enclosing(c, 0))), &|_, _| false);
        }
    });
    with
}

/// Whether condition `q` has a sub-select that pull_up_sublinks makes a join (`found_again`).
pub fn finds(q: &Expr) -> bool {
    match q {
        Expr::And(all) => all.iter().any(finds),
        Expr::Subquery(s) => asks_found(s),
        _ => false,
    }
}

/// Whether the row that `s` had found for the version read has a say at a recheck.
fn asks_found(s: &Subquery) -> bool {
    found_by(s).is_some() || kept_partner(s) || asked_of_found(s)
}

/// Whether joined sub-select `q` is read again whole, in its turn: a UNION ALL in its FROM (`joined_state`).
pub(super) fn read_whole(q: &Expr) -> bool {
    matches!(q, Expr::Subquery(s) if made_join(s) && own(s)[2])
}

/// Whether `q` is asked of the row it had found, in its turn (`asked_of_found`).
pub(super) fn asked_in_turn(q: &Expr) -> bool {
    matches!(q, Expr::Subquery(s) if asked_of_found(s))
}

/// Whether `s` is an EXISTS made a join over a volatile function's rows: `found_by` has nothing to find its row by, as the function would run again.
fn kept_partner(s: &Subquery) -> bool {
    s.kind == SubqueryKind::Exists
        && made_join(s)
        && !own(s)[2]
        && (!joins(s) || (crate::sql::paths::calls_volatile_sql(&s.plan) || row_kept(s)) && !equalities(s).is_empty())
}

/// Whether the FROM of joined EXISTS `s` is a sub-select that isn't pulled up (is_simple_subquery: something volatile in its select list, a security
/// barrier): the statement has a copy of its row, which a recheck compares again, and nothing in it runs once more.
fn row_kept(s: &Subquery) -> bool {
    let mut p = body(s);
    while let Plan::Filter { input, .. } | Plan::Context { input, .. } = &**p {
        p = input;
    }
    s.kind == SubqueryKind::Exists
        && made_join(s)
        && matches!(**p, Plan::Barrier { .. })
        && crate::sql::paths::plan_volatile_deep(p)
        // (`partner_stands` knows of equalities alone.)
        && compared(s).1
}

/// What the equalities of `s`'s own query level compare its rows with, of the row outside.
fn equalities(s: &Subquery) -> Vec<Expr> {
    compared(s).0
}

/// `equalities`, and whether nothing else there reads the row outside.
fn compared(s: &Subquery) -> (Vec<Expr>, bool) {
    fn equal_to(p: &Plan, out: &mut Vec<Expr>, alone: &mut bool) {
        if !matches!(p, Plan::Project { .. } | Plan::Filter { .. } | Plan::Context { .. } | Plan::Barrier { .. } | Plan::Join { .. } | Plan::Distinct { .. } | Plan::Sort { .. } | Plan::Limit { .. } | Plan::Scan(_)) {
            return;
        }
        let pred = match p {
            Plan::Filter { pred, .. } | Plan::Join { cond: Some(pred), .. } => Some(pred),
            Plan::Scan(s) => s.filter.as_ref(),
            _ => None,
        };
        // (An index's equalities are its first keys'.)
        if let Plan::Scan(s) = p
            && let Some((_, b)) = &s.index
        {
            out.extend(b.eq.iter().filter(|e| e.has_outer_refs() && e.columns().is_empty() && !e.is_volatile()).cloned());
        }
        if let Some(pred) = pred {
            let mut parts = Vec::new();
            crate::sql::binder::optimize::conjuncts(pred.clone(), &mut parts);
            for q in parts {
                let had = out.len();
                // (Perhaps in a sub-select: `x = (SELECT t.k)`.)
                let around = |e: &Expr| e.has_outer_refs() && e.columns().is_empty() && !asks_volatile(e);
                if let Expr::Call(d, args, ..) = &q
                    && d.name == "="
                    && args.len() == 2
                {
                    match (around(&args[0]), around(&args[1])) {
                        (true, false) if !args[1].has_outer_refs() => out.push(args[0].clone()),
                        (false, true) if !args[0].has_outer_refs() => out.push(args[1].clone()),
                        _ => {}
                    }
                }
                *alone &= out.len() > had || !q.has_outer_refs();
            }
        }
        crate::sql::explain::plan_inputs(p).iter().for_each(|c| equal_to(c, out, alone));
    }
    let (mut of, mut alone) = (Vec::new(), true);
    equal_to(&s.plan, &mut of, &mut alone);
    alone &= !of.is_empty();
    (of, alone)
}

/// Whether the row that `kept_partner` sub-select `s` had for the version `read` can be one for `now`: what it was equal to hasn't changed. (Of a condition
/// that isn't an equality nothing is known.)
fn partner_stands(s: &Subquery, read: &Row, now: &Row, ctx: &ExecCtx) -> Result<bool> {
    let of = equalities(s);
    let values = |row: &Row| -> Result<Row> {
        let params = s.params.iter().map(|e| eval(e, row, ctx)).collect::<Result<Row>>()?;
        ctx.with_outer(Rc::new(params), || of.iter().map(|e| eval(e, &Vec::new(), ctx)).collect())
    };
    Ok(of.is_empty() || values(read)?.iter().zip(&values(now)?).all(|(a, b)| a.same_image(b)))
}

/// Whether PostgreSQL makes a join of EXISTS or ANY sub-select `s`: `Subquery::joined`, and what only the bound expressions tell. Its test, or an EXISTS's
/// conditions, read this query's rows, and no test nor condition is volatile (convert_EXISTS_sublink_to_join,
/// convert_ANY_sublink_to_join).
pub(crate) fn joins(s: &Subquery) -> bool {
    let reads = |e: &[Expr]| e.iter().any(|e| !e.columns().is_empty());
    s.joined != Joined::No
        && s.func.is_none()
        && match s.kind {
            SubqueryKind::Any => reads(&s.left) && !s.left.iter().any(crate::sql::paths::expr_volatile_deep),
            SubqueryKind::Exists => reads(&s.params) && !crate::sql::paths::plan_volatile_deep(&s.plan),
            _ => false,
        }
}

/// Whether condition `e` calls something volatile, or a sub-select in it does, in its FROM too (contain_volatile_functions).
pub(crate) fn asks_volatile(e: &Expr) -> bool {
    let mut v = crate::sql::paths::expr_volatile_deep(e);
    e.walk(&mut |x| v = v || matches!(x, Expr::Subquery(s) if s.func.is_none() && crate::sql::paths::calls_volatile_sql(&s.plan)));
    v
}

/// Whether PostgreSQL makes a join of EXISTS or IN sub-select `s`, a NOT EXISTS's too: unlike `joins`, a volatile function in its FROM doesn't
/// count against it, and in an IN's sub-select nothing does. Any other is a sub-plan (or an InitPlan), which a recheck runs anew.
pub(crate) fn made_join(s: &Subquery) -> bool {
    s.func.is_none()
        && match s.kind {
            SubqueryKind::Any => {
                !matches!(s.joined, Joined::No | Joined::Union)
                    && s.left.iter().any(|e| !e.columns().is_empty())
                    && !s.left.iter().any(crate::sql::paths::expr_volatile_deep)
            }
            SubqueryKind::Exists => s.joined == Joined::Merged,
            _ => false,
        }
}

/// What the query of joined sub-select `s` has at its own level, its merged FROM sub-selects' too: a condition whose asking can be seen (a volatile call, a
/// sub-plan with one), a function's rows, a UNION ALL.
fn own(s: &Subquery) -> [bool; 3] {
    fn look(p: &Plan, found: &mut [bool; 3]) {
        match p {
            Plan::Append { inh: None, .. } => found[2] = true,
            Plan::FunctionScan { .. } | Plan::PlCall { .. } => found[1] = true,
            Plan::Join { meta, .. } if meta.from_call.is_some() => found[1] = true,
            Plan::Project { .. } | Plan::Filter { .. } | Plan::Context { .. } | Plan::Join { .. } | Plan::Scan(_) | Plan::Sort { .. } => {
                let mut exprs = Vec::new();
                crate::sql::explain::node_exprs(p, &mut exprs);
                let list = matches!(p, Plan::Project { .. });
                let seen = |x: &Expr| match x {
                    Expr::Subquery(s) => s.func.is_some() || crate::sql::explain::plan_observable(&s.plan),
                    Expr::Call(d, ..) => d.volatility == 'v' && !list,
                    _ => false,
                };
                exprs.iter().for_each(|e| e.walk(&mut |x| found[0] = found[0] || seen(x)));
                crate::sql::explain::plan_inputs(p).iter().for_each(|c| look(c, found));
            }
            _ => {}
        }
    }
    let mut found = [false; 3];
    if s.joined == Joined::Merged {
        look(body(s), &mut found);
    }
    found
}

/// The query of `s` without what simplify_EXISTS_query throws away of an EXISTS's: the select list, DISTINCT, ORDER BY and a LIMIT.
fn body(s: &Subquery) -> &Arc<Plan> {
    let mut p = &s.plan;
    if s.kind == SubqueryKind::Exists {
        while let Plan::Project { input, .. } | Plan::Distinct { input, .. } | Plan::Sort { input, .. } | Plan::Limit { input, offset: None, .. } = &**p {
            p = input;
        }
    }
    p
}

/// Whether a recheck asks the conditions of joined sub-select `s` once more, of the row it had found (`found_again`): one of them can be seen. (Not where it
/// reads a function: to find the row that would run again. Nor where nothing says which row that was: it is one of several for a `<`.)
fn asked_of_found(s: &Subquery) -> bool {
    let known = match s.kind {
        SubqueryKind::Any => s.ops.iter().all(|o| o.name == "="),
        _ => !equalities(s).is_empty(),
    };
    known && made_join(s) && own(s) == [true, false, false]
}

/// `p` without the conditions of its own level whose asking can be seen, but with the columns it has.
fn unseen(p: &Plan) -> Plan {
    let mut p = p.clone();
    let strip = |q: Option<Expr>| -> Option<Expr> {
        let mut parts = Vec::new();
        crate::sql::binder::optimize::conjuncts(q?, &mut parts);
        parts.retain(|q| {
            let mut seen = false;
            q.walk(&mut |x| {
                seen = seen
                    || match x {
                        Expr::Subquery(s) => s.func.is_some() || crate::sql::explain::plan_observable(&s.plan),
                        Expr::Call(d, ..) => d.volatility == 'v',
                        _ => false,
                    }
            });
            !seen
        });
        (!parts.is_empty()).then(|| Expr::And(parts))
    };
    match &mut p {
        Plan::Scan(s) => s.filter = strip(s.filter.take()),
        Plan::Project { input, .. } | Plan::Context { input, .. } | Plan::Sort { input, .. } => *input = Arc::new(unseen(input)),
        Plan::Filter { input, pred, .. } => {
            *input = Arc::new(unseen(input));
            *pred = strip(Some(pred.clone())).unwrap_or(Expr::Const(Value::Bool(true), crate::types::DataType::Bool));
        }
        Plan::Join { left, right, cond, .. } => {
            (*left, *right) = (Arc::new(unseen(left)), Arc::new(unseen(right)));
            *cond = strip(cond.take());
        }
        _ => {}
    }
    p
}

/// How a recheck asks a sub-select that is made a join (`made_join`). Its functions' rows are the statement's, each a copy (ROW_MARK_COPY), but a
/// sub-plan or volatile call of its own conditions is asked anew, as the statement's are. What a UNION ALL in its FROM reads has no row of its own: read again whole.
pub(super) fn joined_state(s: &Subquery) -> super::Rechecking {
    match own(s) {
        [_, false, true] | [true, false, _] => super::Rechecking::SubPlan,
        [true, true, false] if !s.params.is_empty() => super::Rechecking::Level,
        [_, true, true] => super::Rechecking::SubPlan,
        _ => super::Rechecking::No,
    }
}

/// The sub-select of a top-level EXISTS or IN / ANY that `joins`, whose rows the statement has; None for one that is asked again whole for the new
/// version: a sub-plan, or a UNION ALL.
fn found_by(s: &Subquery) -> Option<&Arc<Plan>> {
    if !joins(s) || s.joined == Joined::Union || kept_partner(s) {
        return None;
    }
    let mut p = &s.plan;
    if s.kind == SubqueryKind::Any {
        // (A list of values is `= ANY (ARRAY[...])`, or `=`: no sub-select at all.)
        while let Plan::Project { input, .. } = &**p {
            p = input;
        }
        // (Not one with a sub-select or a volatile call in it: convert_VALUES_to_ANY leaves that.)
        let mut exprs = Vec::new();
        crate::sql::explain::node_exprs(p, &mut exprs);
        let mut stays = false;
        exprs.iter().for_each(|e| e.walk(&mut |x| stays = stays || matches!(x, Expr::Subquery(_)) || matches!(x, Expr::Call(d, ..) if d.volatility == 'v')));
        return (stays || !matches!(**p, Plan::Values { ncols: 1, .. }) || !s.params.is_empty()).then_some(&s.plan);
    }
    // (simplify_EXISTS_query: the select list, DISTINCT, ORDER BY and a LIMIT don't matter.)
    while let Plan::Project { input, .. } | Plan::Distinct { input, .. } | Plan::Sort { input, .. } | Plan::Limit { input, offset: None, .. } = &**p {
        p = input;
    }
    Some(p)
}

/// Whether the statement has a copy of a row of `q`'s sub-select: not run again, but the row found again (`found_again`).
fn copied(q: &Expr) -> bool {
    matches!(q, Expr::Subquery(s) if s.joined == Joined::Copy && found_by(s).is_some())
}

/// Whether `q`, a condition of the statement or of a MERGE's join, holds for `now`, but for its parts that `found_again` answers alone.
pub fn holds(q: &Expr, now: &Row, ctx: &ExecCtx) -> Result<bool> {
    match q {
        Expr::And(all) => all.iter().try_fold(true, |held, q| Ok(held && holds(q, now, ctx)?)),
        q => Ok(copied(q) || asked_in_turn(q) || matches!(q, Expr::Subquery(s) if row_kept(s) && kept_partner(s)) || eval_bool(q, now, ctx)?),
    }
}

/// The conditions of `asked_in_turn` sub-select `q`, for `now`, of the row it had found for the version `read`.
pub(super) fn asked_again(q: &Expr, read: &Row, now: &Row, ctx: &ExecCtx) -> Result<bool> {
    let Expr::Subquery(s) = q else { return Ok(true) };
    let values = |es: &[Expr], row: &Row| es.iter().map(|e| eval(e, row, ctx)).collect::<Result<Row>>();
    let framed = |row: &Row, f: &mut dyn FnMut() -> Result<Option<Row>>| match s.params.is_empty() {
        true => f(),
        false => ctx.with_outer(Rc::new(values(&s.params, row)?), f),
    };
    let left = (values(&s.left, read)?, values(&s.left, now)?);
    let (Some((bare, marks)), Some((whole, _))) = (crate::sql::paths::with_rows(&unseen(body(s))), crate::sql::paths::with_rows(body(s))) else {
        return ctx.in_recheck(false, || ctx.eval_subquery(s, now).map(|v| v == Value::Bool(true)));
    };
    let holds = |left: &Row, r: &Row| {
        let right: Row = (0..left.len()).map(|c| marks.column(c).map_or(Value::Null, |k| r[k].clone())).collect();
        Ok(s.kind != SubqueryKind::Any || ctx.any_row(s, left, &right)? == Some(true))
    };
    let bare = Arc::new(bare);
    // (Of several nothing says which it was: then as where it can't be found again, `found_again`.)
    let mut found: Option<Row> = None;
    let more = framed(read, &mut || {
        run(&bare, marks.tests(&[], |_| Test::Reads), ctx, |r| {
            if !holds(&left.0, r)? {
                return Ok(false);
            }
            Ok(found.replace(r.clone()).is_some())
        })
    })?;
    if more.is_some() {
        return Ok(q.columns().iter().all(|&c| read[c] == now[c]) && ctx.eval_subquery(s, now)? == Value::Bool(true));
    }
    let Some(found) = found else { return Ok(false) };
    let pinned = Arc::new(crate::sql::paths::pinned(&whole, &marks.copies, &found));
    let again = || framed(now, &mut || run(&pinned, marks.tests(&[], |col| Test::of(&found[col])), ctx, |r| holds(&left.1, r)));
    Ok(ctx.in_recheck(false, again)?.is_some())
}

/// An EXISTS or IN of `q` that PostgreSQL makes a join has found a row for the version `read`, and it is that row which
/// the new version, `now`, is checked beside: that there is another for it doesn't count. (Whether there is one at all
/// is asked before, `holds`, but where the row is a copy, and one of `asked_again` was.)
pub fn found_again(q: &Expr, read: &Row, now: &Row, ctx: &ExecCtx) -> Result<bool> {
    let s = match q {
        Expr::And(all) => {
            for q in all {
                if !found_again(q, read, now, ctx)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        Expr::Subquery(s) => s,
        _ => return Ok(true),
    };
    if asked_of_found(s) {
        return Ok(true);
    }
    if kept_partner(s) {
        return partner_stands(s, read, now, ctx);
    }
    let Some(plan) = found_by(s) else { return Ok(true) };
    // (The same version, for all that it reads: the row it found is there.)
    if q.columns().iter().all(|&c| read[c] == now[c]) {
        return Ok(true);
    }
    let values = |es: &[Expr], row: &Row| es.iter().map(|e| eval(e, row, ctx)).collect::<Result<Row>>();
    let left = (values(&s.left, read)?, values(&s.left, now)?);
    // (The copy was equal to these values, and is.)
    if copied(q) && s.ops.iter().all(|o| o.name == "=") && left.0.iter().zip(&left.1).all(|(a, b)| a.same_image(b)) {
        return Ok(true);
    }
    // Which row it was is found again from the version read; not where that would lock rows, or may find another. (What
    // an `=` had found isn't what it finds now.)
    if crate::sql::paths::plan_volatile_deep(plan) || crate::sql::paths::locks_rows(plan) {
        return Ok(false);
    }
    let framed = |row: &Row, f: &mut dyn FnMut() -> Result<Option<Row>>| match s.params.is_empty() {
        true => f(),
        false => ctx.with_outer(Rc::new(values(&s.params, row)?), f),
    };
    if copied(q) {
        let mut found = framed(read, &mut || run(plan, Vec::new(), ctx, |r| Ok(ctx.any_row(s, &left.0, r)? == Some(true))))?;
        return found.take().map_or(Ok(false), |r| Ok(ctx.any_row(s, &left.1, &r)? == Some(true)));
    }
    let Some((plan, marks)) = crate::sql::paths::with_rows(plan) else { return Ok(false) };
    let plan = Arc::new(plan);
    let holds = |left: &Row, r: &Row| {
        let right: Row = (0..left.len()).map(|c| marks.column(c).map_or(Value::Null, |k| r[k].clone())).collect();
        Ok(s.kind != SubqueryKind::Any || ctx.any_row(s, left, &right)? == Some(true))
    };
    let Some(found) = framed(read, &mut || run(&plan, marks.tests(&[], |_| Test::Reads), ctx, |r| holds(&left.0, r)))? else { return Ok(false) };
    let pinned = Arc::new(crate::sql::paths::pinned(&plan, &marks.copies, &found));
    Ok(framed(now, &mut || run(&pinned, marks.tests(&[], |col| Test::of(&found[col])), ctx, |r| holds(&left.1, r)))?.is_some())
}

/// What `Recheck::newer` asks of the rows that joined sub-selects had found, for a `plan` that has those sub-selects as conditions of its scans: of each
/// row changed, the version read beside the newest one. (Not where row security has conditions there: those are asked of the row as it is now alone.)
fn partners_stand(plan: &Plan, tests: &[Test], ctx: &ExecCtx) -> Result<bool> {
    for (scans, test) in crate::sql::paths::level_scans(plan).iter().zip(tests) {
        let Test::Row(key, Some(_)) = test else { continue };
        for s in scans.iter().filter(|s| s.table.oid == key_table(key) && s.secured.is_none()) {
            let Some(filter) = s.filter.as_ref().filter(|f| finds(f)) else { continue };
            let mut bare = (*s).clone();
            (bare.filter, bare.index, bare.access, bare.reverse) = (None, None, crate::sql::plan::Access::Seq, false);
            let bare = Arc::new(Plan::Scan(Box::new(bare)));
            let version = |t: Test| run(&bare, vec![t], ctx, |_| Ok(true));
            let (Some(read), Some(now)) = (version(Test::Row(key.clone(), None))?, version(test.clone())?) else { continue };
            let mut quals = Vec::new();
            crate::sql::binder::optimize::conjuncts(filter.clone(), &mut quals);
            for q in &quals {
                // (A sub-plan has no partner, and of no `=` nothing says which one it was. A UNION ALL has been read again whole, and an EXISTS for a row that has what it had asked
                // anew, just now.)
                let Expr::Subquery(sub) = q else { continue };
                if !made_join(sub) || sub.ops.iter().any(|o| o.name != "=") || read_whole(q) || !sub.params.is_empty() && q.columns().iter().all(|&c| read[c] == now[c]) {
                    continue;
                }
                let held = match asked_in_turn(q) {
                    true => asked_again(q, &read, &now, ctx)?,
                    false => found_again(q, &read, &now, ctx)?,
                };
                if !held {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

/// EvalPlanQual for SELECT ... FOR UPDATE / SHARE: the level's plan run again with `tests`, one for each table with a row
/// mark, beside the same rows of its other sources (`copies`, in `row`); its semi joins with the rows they had found.
pub fn relocked(plan: &Arc<Plan>, copies: &crate::sql::paths::Copies, row: &Row, tests: Vec<Test>, ctx: &ExecCtx) -> Result<Option<Row>> {
    let up = crate::sql::paths::pulled_up(plan) && !crate::sql::paths::locks_rows(plan);
    let volatile = up && crate::sql::paths::plan_volatile_deep(plan);
    let alike = reads_alike(plan) && !secured(plan);
    let again = |tests: Vec<Test>| {
        begin(level_exprs(plan).iter(), row, false, ctx)?;
        let changed = tests.clone();
        let now = ctx.in_recheck(alike, || run(&Arc::new(crate::sql::paths::pinned(plan, copies, row)), tests, ctx, |_| Ok(true)))?;
        Ok(match now {
            Some(r) if partners_stand(plan, &changed, ctx)? => Some(r),
            _ => None,
        })
    };
    let Some((joined, marks)) = up.then(|| crate::sql::paths::with_rows(plan)).flatten() else { return again(tests) };
    let joined = Arc::new(joined);
    let col = |r: &Row, c: usize| marks.column(c).map_or(Value::Null, |k| r[k].clone());
    let read: Vec<Test> = tests.iter().map(|t| match t {
        Test::Row(k, _) => Test::Row(k.clone(), None),
        t => t.clone(),
    }).collect();
    // (Nothing volatile is asked again to look the row up: its tables' rows are given, and the other sources' tell which it was.)
    let look = volatile.then(|| Arc::new(crate::sql::paths::looked_up(&joined)));
    let told: Vec<usize> = if volatile { copies.copied().collect() } else { (0..row.len()).collect() };
    let same = |r: &Row| Ok(told.iter().all(|&c| col(r, c) == row[c]));
    let Some(found) = run(look.as_ref().unwrap_or(&joined), marks.tests(&read, |_| Test::Reads), ctx, same)? else {
        return if volatile { again(tests) } else { Ok(None) };
    };
    let pinned = Arc::new(crate::sql::paths::pinned(&joined, &marks.copies, &found));
    begin(level_exprs(plan).iter(), row, false, ctx)?;
    let now = ctx.in_recheck(alike, || run(&pinned, marks.tests(&tests, |col| Test::of(&found[col])), ctx, |_| Ok(true)))?;
    if volatile && now.is_some() && !partners_stand(plan, &tests, ctx)? {
        return Ok(None);
    }
    Ok(now.map(|r| (0..row.len()).map(|c| col(&r, c)).collect()))
}
