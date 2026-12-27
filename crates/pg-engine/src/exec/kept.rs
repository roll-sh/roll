//! What a plan run again for another outer row keeps from its runs before (ExecReScan). A node
//! PostgreSQL gives a tuplestore or a hash table reads that again as long as no parameter below
//! it has changed (its `chgParam`): a FunctionScan and a TableFuncScan, a CTE, a hashed
//! Aggregate or SetOp, a hash join's table, a nested loop's Materialize. So a function called
//! there runs once, not once for each outer row.

use super::nodes::{self, CteState};
use super::{BoxNode, ExecCtx, Node, Row};
use crate::error::Result;
use crate::sql::expr::{Expr, Subquery};
use crate::types::Value;
use crate::sql::plan::{Plan, SetOpKind};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// What a plan reads that isn't its own.
struct Reads {
    /// The enclosing rows' values: the row, counted from the nearest (1), and the column.
    rows: Vec<(usize, usize)>,
    /// The CTEs of a WITH above it.
    ctes: Vec<usize>,
}

impl Reads {
    /// None: a recursive query's work table, which each round changes.
    fn of(p: &Plan) -> Option<Reads> {
        let rows = RefCell::new(Vec::new());
        let (ctes, own) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
        let (work, terms) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
        super::anywhere(
            p,
            0,
            false,
            &|p| {
                match p {
                    Plan::CteScan { id, .. } => ctes.borrow_mut().push(*id),
                    Plan::With { ctes, .. } => own.borrow_mut().extend(ctes.iter().map(|c| c.0)),
                    Plan::WorkScan { id, .. } => work.borrow_mut().push(*id),
                    Plan::Recursive { id, .. } => terms.borrow_mut().push(*id),
                    _ => {}
                }
                false
            },
            &|x, d| {
                if let Expr::Outer(l, i, ..) = x
                    && *l > d
                {
                    rows.borrow_mut().push((*l - d, *i));
                }
                false
            },
        );
        let (mut rows, mut ctes, own) = (rows.into_inner(), ctes.into_inner(), own.into_inner());
        rows.sort_unstable();
        rows.dedup();
        ctes.sort_unstable();
        ctes.dedup();
        ctes.retain(|c| !own.contains(c));
        let terms = terms.into_inner();
        work.into_inner().iter().all(|w| terms.contains(w)).then_some(Reads { rows, ctes })
    }
}

/// What a run read, held so that another at the same address isn't taken for it.
struct Read {
    /// Each value by the row it comes from and its column there.
    rows: Vec<(Rc<Row>, usize)>,
    ctes: Vec<Rc<RefCell<CteState>>>,
}

impl Read {
    fn same(&self, now: &Read) -> bool {
        now.rows.iter().zip(&self.rows).all(|(a, b)| Rc::ptr_eq(&a.0, &b.0) && a.1 == b.1) && now.ctes.iter().zip(&self.ctes).all(|(a, b)| Rc::ptr_eq(a, b))
    }
}

/// The rows of an ANY or ALL sub-select under an enclosing row (`ExecCtx::list_rows`).
pub(super) struct List {
    plan: Arc<Plan>,
    /// None: they depend on the row it is tested for.
    reads: Option<Reads>,
    made: Option<(Read, Rc<Vec<Row>>)>,
    /// A hashed SubPlan's: read whole before it is tested. Else read as far as a test needs (`ExecCtx::scan_list`).
    hashed: bool,
    /// The left side is computed again for each row it is compared with.
    volatile: bool,
    /// One that isn't hashed, under the Materialize build_subplan puts over it: what its tests have read so far.
    store: Option<(Read, Rc<RefCell<Store>>)>,
}

impl List {
    fn of(s: &Subquery, ctx: &ExecCtx) -> List {
        let mut reads = if s.params.iter().all(super::outer_only) { Reads::of(&s.plan) } else { None };
        if let Some(r) = &mut reads
            && !s.params.is_empty()
        {
            // (The nearest row of its plan is the parameters'.)
            r.rows.retain(|c| c.0 > 1);
            r.rows.iter_mut().for_each(|c| c.0 -= 1);
            for p in &s.params {
                p.walk(&mut |x| {
                    if let Expr::Outer(l, i, ..) = x {
                        r.rows.push((*l, *i));
                    }
                });
            }
        }
        let hashed = crate::sql::explain::subplan_hashed(s, ctx);
        // (ExecMaterializesOutput: build_subplan puts no Materialize over a Sort nor over a scan of rows that are kept anyway,
        // whose select list and WHERE are computed again each time.)
        let mut scan = &s.plan;
        let mut volatile = false;
        while let Plan::Project { input, .. } | Plan::Filter { input, .. } = &**scan {
            let mut exprs = Vec::new();
            crate::sql::explain::node_exprs(scan, &mut exprs);
            volatile |= exprs.iter().any(|e| crate::sql::paths::expr_volatile_deep(e));
            scan = input;
        }
        let kept = match &**scan {
            Plan::FunctionScan { .. } | Plan::PlCall { .. } | Plan::CteScan { .. } => !volatile,
            _ => matches!(*s.plan, Plan::Sort { .. }) || crate::sql::joins::JoinGucs::read(ctx).material,
        };
        if !hashed && !kept {
            reads = None;
        }
        let volatile = s.left.iter().any(crate::sql::paths::expr_volatile_deep);
        List { plan: s.plan.clone(), reads, made: None, hashed, volatile, store: None }
    }
}

/// Where the values passed to a plan that runs again come from: for each, the enclosing row and
/// column it is one of unchanged (`Expr::Outer`'s). PostgreSQL passes such a value as the outer
/// query's own Param, which doesn't change with the row between.
pub(super) type Passed = [Option<(usize, usize)>];

pub(super) fn passed(params: &[Expr]) -> Option<Rc<Passed>> {
    let from: Vec<Option<(usize, usize)>> = params.iter().map(|p| if let Expr::Outer(l, i, ..) = p { Some((*l, *i)) } else { None }).collect();
    from.iter().any(Option::is_some).then(|| from.into())
}

/// Beside its plan's own counters (by the plan's address), those of a sub-select's Materialize (`ExecCtx::scan_list`).
pub(crate) const LIST_READS: usize = 3;

/// A plan's rows as far as they were asked for, and where the rest come from.
struct Store {
    node: Option<BoxNode>,
    rows: Vec<Row>,
}

/// A plan run under an enclosing row, by its address (`Subplans::kept`).
pub(super) struct Kept {
    /// (Held: its address is this one's as long as the entry is here.)
    plan: Arc<Plan>,
    /// None: it runs again each time.
    reads: Option<Reads>,
    /// A WITH query, whose rows are in its own state.
    cte: bool,
    /// What its last run read, with its rows.
    made: Option<(Read, Option<Rc<RefCell<Store>>>)>,
}

impl ExecCtx<'_> {
    /// `with_outer` for a plan that runs for one row after another: its nodes keep what
    /// they can from the runs before (`kept`).
    pub(super) fn with_outer_again<T>(&self, row: Rc<Row>, passed: Option<&Rc<Passed>>, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let Some(from) = passed else { return self.again(|| self.with_outer(row, f)) };
        self.passed.borrow_mut().push((row.clone(), from.clone()));
        let r = self.again(|| self.with_outer(row, f));
        self.passed.borrow_mut().pop();
        r
    }

    /// `passed` of a sub-select's parameters (None: there is no row outside this one's).
    pub(super) fn passed_to(&self, s: &crate::sql::expr::Subquery) -> Option<Rc<Passed>> {
        if self.outer.borrow().is_empty() {
            return None;
        }
        self.subplans().passed.entry(s.id).or_insert_with(|| passed(&s.params)).clone()
    }

    pub(super) fn again<T>(&self, f: impl FnOnce() -> T) -> T {
        let n = self.reruns.replace(true);
        let r = f();
        self.reruns.set(n);
        r
    }

    /// The entry of `plan` (`keep`: whether it is one to keep), and whether what its last run
    /// read is as it was.
    fn kept_entry<T>(&self, plan: &Arc<Plan>, keep: impl FnOnce() -> bool, f: impl FnOnce(&mut Kept, bool) -> T) -> T {
        let key = Arc::as_ptr(plan) as usize;
        if !self.subplans().kept.contains_key(&key) {
            let reads = keep().then(|| Reads::of(plan)).flatten();
            self.subplans().kept.insert(key, Kept { plan: plan.clone(), reads, cte: false, made: None });
        }
        let mut s = self.subplans();
        let k = s.kept.get_mut(&key).expect("the entry");
        debug_assert!(Arc::ptr_eq(&k.plan, plan));
        let same = match (&k.reads, &k.made) {
            (Some(r), Some((read, _))) => self.read_now(r).is_some_and(|now| read.same(&now)),
            _ => false,
        };
        f(k, same)
    }

    /// The row value `c` of row `at` of `outer` comes from, and its column there.
    fn origin(&self, outer: &[Rc<Row>], mut at: usize, mut c: usize) -> Option<(Rc<Row>, usize)> {
        let passed = self.passed.borrow();
        loop {
            let row = outer.get(at)?;
            let from = passed.iter().rev().find(|p| Rc::ptr_eq(&p.0, row)).and_then(|p| p.1.get(c).copied().flatten());
            match from.and_then(|(l, i)| Some((at.checked_sub(l)?, i))) {
                Some(up) => (at, c) = up,
                None => return Some((row.clone(), c)),
            }
        }
    }

    /// What a run started now reads.
    fn read_now(&self, r: &Reads) -> Option<Read> {
        let outer = self.outer.borrow();
        let ctes = self.ctes.borrow();
        Some(Read {
            rows: r.rows.iter().map(|&(l, c)| self.origin(&outer, outer.len().checked_sub(l)?, c)).collect::<Option<_>>()?,
            ctes: r.ctes.iter().map(|c| ctes.get(c).cloned()).collect::<Option<_>>()?,
        })
    }

    /// The entry of ANY or ALL sub-select `s`, made if it has none: whether it is a hashed SubPlan's, and whether its left
    /// side is volatile.
    pub(super) fn list(&self, s: &Subquery) -> (bool, bool) {
        if let Some(l) = self.subplans().lists.get(&s.id)
            && Arc::ptr_eq(&l.plan, &s.plan)
        {
            return (l.hashed, l.volatile);
        }
        let l = List::of(s, self);
        let r = (l.hashed, l.volatile);
        self.subplans().lists.insert(s.id, l);
        r
    }

    /// Drop what `scan_list` keeps of `s`.
    pub(super) fn forget_list(&self, s: &Subquery) {
        if let Some(l) = self.subplans().lists.get_mut(&s.id) {
            l.store = None;
        }
    }

    /// The rows of ANY or ALL sub-select `s`, which isn't hashed, one after another until `test` has enough (ExecScanSubPlan):
    /// those kept from the tests before first, where they don't depend on `row`, and the rest from where those stopped.
    pub(super) fn scan_list(&self, s: &Subquery, row: &[Value], test: &mut dyn FnMut(&Row) -> Result<bool>) -> Result<()> {
        let (now, had) = {
            let subplans = self.subplans();
            let l = subplans.lists.get(&s.id);
            let now = l.and_then(|l| l.reads.as_ref()).and_then(|r| self.read_now(r));
            let had = now.as_ref().and_then(|now| l?.store.as_ref().filter(|(read, _)| read.same(now)).map(|m| m.1.clone()));
            (now, had)
        };
        let Some(now) = now else {
            // (The test is the row's own: what it reads from further out is without the parameters' row.)
            let own = !s.params.is_empty();
            let mut outside = |r: Row| {
                let params = if own { self.outer.borrow_mut().pop() } else { None };
                let enough = test(&r);
                self.outer.borrow_mut().extend(params);
                enough
            };
            return self.again(|| self.with_params(s, row, || self.subplan_each(s, None, &mut outside)));
        };
        let store = match had {
            Some(store) => store,
            None => {
                let node = self.with_params(s, row, || nodes::open_bounded(&s.plan, None, self))?;
                let store = Rc::new(RefCell::new(Store { node: Some(node), rows: Vec::new() }));
                if let Some(l) = self.subplans().lists.get_mut(&s.id) {
                    l.store = Some((now, store.clone()));
                }
                store
            }
        };
        let mut at = 0;
        let done = loop {
            if let Some(r) = store.borrow().rows.get(at) {
                at += 1;
                self.check()?;
                if test(r)? {
                    break Ok(());
                }
                continue;
            }
            let Some(mut node) = store.borrow_mut().node.take() else { break Ok(()) };
            if let Some(r) = self.with_params(s, row, || node.next(self))? {
                let mut store = store.borrow_mut();
                store.rows.push(r);
                store.node = Some(node);
            }
        };
        if let Some(instr) = self.instr.borrow().as_ref() {
            instr.update(Arc::as_ptr(&s.plan) as usize + LIST_READS, |s| {
                s.loops += 1;
                s.rows += at as u64;
            });
        }
        done
    }

    /// The rows of ANY or ALL sub-select `s`, inside another, where they don't depend on `row`, which it is tested for: run once
    /// for the values it reads from further out, as a SubPlan without build_subplan's parParam keeps its hash table, or the
    /// Materialize over it, until one of those is set again. None: they do.
    pub(super) fn list_rows(&self, s: &Subquery, row: &[Value]) -> Result<Option<Rc<Vec<Row>>>> {
        let now = {
            self.list(s);
            let mut subplans = self.subplans();
            let Some(l) = subplans.lists.get_mut(&s.id) else { return Ok(None) };
            let now = l.reads.as_ref().and_then(|r| self.read_now(r));
            if let (Some(now), Some((read, rows))) = (&now, &l.made)
                && read.same(now)
            {
                return Ok(Some(rows.clone()));
            }
            l.made = None;
            now
        };
        if now.is_none() && !s.params.is_empty() {
            return Ok(None);
        }
        let rows = Rc::new(self.run_with_params(s, row, None)?);
        if let Some(now) = now
            && let Some(l) = self.subplans().lists.get_mut(&s.id)
        {
            l.made = Some((now, rows.clone()));
        }
        Ok(Some(rows))
    }

    /// Whether CTE `p`'s state from the run before is read again; else it is noted as made now.
    pub(super) fn cte_kept(&self, p: &Arc<Plan>) -> bool {
        self.reruns.get()
            && self.kept_entry(p, || true, |k, same| {
                k.cte = true;
                if !same {
                    k.made = k.reads.as_ref().and_then(|r| self.read_now(r)).map(|r| (r, None));
                }
                same
            })
    }
}

/// `plan`'s node when it keeps its rows from one run to the next, opened by `open` when it has
/// none for the rows outside it now.
pub(super) fn node(plan: &Arc<Plan>, need: Option<&[bool]>, ctx: &ExecCtx) -> Option<BoxNode> {
    if !keeps(plan, ctx) {
        return None;
    }
    Some(Box::new(KeptNode { plan: plan.clone(), need: need.map(Rc::from), store: None, at: 0 }))
}

/// Whether `plan` keeps its rows, and running it can be seen (`explain::plan_observable`: any
/// other gives the same rows again).
#[inline(never)]
fn keeps(plan: &Arc<Plan>, ctx: &ExecCtx) -> bool {
    let table = match &**plan {
        Plan::FunctionScan { .. } => true,
        // (A user function's call in FROM: the join that passes it its arguments.)
        Plan::Join { meta, .. } if meta.from_call.is_some() => true,
        Plan::Agg { groups, .. } => !groups.is_empty(),
        Plan::Distinct { .. } => true,
        Plan::SetOp { all, kind, .. } => !*all || *kind != SetOpKind::Union,
        // (Its inner side's: noted for when that opens.)
        Plan::Join { left, right, hash, params, meta, .. } => {
            use crate::sql::plan::JoinMethod;
            let hashed = hash.is_some() && !matches!(meta.method, Some(JoinMethod::Merge));
            if params.is_empty() && (hashed || meta.material) {
                let inner = if hashed && meta.swapped { left } else { right };
                ctx.kept_entry(inner, || crate::sql::explain::plan_observable(inner), |_, _| ());
            }
            false
        }
        _ => ctx.subplans().kept.contains_key(&(Arc::as_ptr(plan) as usize)),
    };
    table && ctx.kept_entry(plan, || crate::sql::explain::plan_observable(plan) && hashed(plan, ctx), |k, _| k.reads.is_some() && !k.cte)
}

/// Whether a grouping is a hash table's, not of sorted rows (which are read again).
fn hashed(plan: &Arc<Plan>, ctx: &ExecCtx) -> bool {
    match &**plan {
        Plan::Agg { sets: Some(_), .. } => !super::pghash::sets_strategy(plan, ctx).0,
        Plan::Agg { .. } => super::pghash::agg_estimate(plan, ctx).sorted.is_none(),
        Plan::Distinct { .. } => {
            let e = super::pghash::agg_estimate(plan, ctx);
            e.sorted.is_none() && !e.unique
        }
        Plan::SetOp { .. } => super::pghash::setop_order(plan, ctx).is_none(),
        _ => true,
    }
}

struct KeptNode {
    plan: Arc<Plan>,
    need: Option<Rc<[bool]>>,
    store: Option<Rc<RefCell<Store>>>,
    at: usize,
}

impl Node for KeptNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.store.is_none() {
            let had = ctx.kept_entry(&self.plan, || true, |k, same| if same { k.made.as_ref().and_then(|m| m.1.clone()) } else { None });
            self.store = Some(match had {
                Some(s) => s,
                None => {
                    let read = ctx.kept_entry(&self.plan, || true, |k, _| {
                        k.made = None;
                        k.reads.as_ref().and_then(|r| ctx.read_now(r))
                    });
                    let node = nodes::open_node(&self.plan, self.need.as_deref(), ctx)?;
                    let s = Rc::new(RefCell::new(Store { node: Some(node), rows: Vec::new() }));
                    ctx.kept_entry(&self.plan, || true, |k, _| k.made = read.map(|r| (r, Some(s.clone()))));
                    s
                }
            });
        }
        let store = self.store.as_ref().expect("the rows");
        let mut s = store.borrow_mut();
        if let Some(r) = s.rows.get(self.at) {
            self.at += 1;
            ctx.check()?;
            return Ok(Some(r.clone()));
        }
        let Some(node) = s.node.as_mut() else { return Ok(None) };
        match node.next(ctx)? {
            Some(r) => {
                s.rows.push(r.clone());
                self.at += 1;
                Ok(Some(r))
            }
            None => {
                s.node = None;
                Ok(None)
            }
        }
    }
}
