//! What a plan run again for another outer row keeps from its runs before (ExecReScan). A node
//! PostgreSQL gives a tuplestore or a hash table reads that again as long as no parameter below
//! it has changed (its `chgParam`): a FunctionScan and a TableFuncScan, a CTE, a hashed
//! Aggregate or SetOp, a hash join's table, a nested loop's Materialize. So a function called
//! there runs once, not once for each outer row.

use super::nodes::{self, CteState};
use super::{BoxNode, ExecCtx, Node, Row};
use crate::error::Result;
use crate::sql::expr::Expr;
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

/// Where the values passed to a plan that runs again come from: for each, the enclosing row and
/// column it is one of unchanged (`Expr::Outer`'s). PostgreSQL passes such a value as the outer
/// query's own Param, which doesn't change with the row between.
pub(super) type Passed = [Option<(usize, usize)>];

pub(super) fn passed(params: &[Expr]) -> Option<Rc<Passed>> {
    let from: Vec<Option<(usize, usize)>> = params.iter().map(|p| if let Expr::Outer(l, i, ..) = p { Some((*l, *i)) } else { None }).collect();
    from.iter().any(Option::is_some).then(|| from.into())
}

/// A plan's rows as far as they were asked for, and where the rest come from.
pub(super) struct Store {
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
            (Some(r), Some((read, _))) => self.read_now(r).is_some_and(|now| {
                now.rows.iter().zip(&read.rows).all(|(a, b)| Rc::ptr_eq(&a.0, &b.0) && a.1 == b.1) && now.ctes.iter().zip(&read.ctes).all(|(a, b)| Rc::ptr_eq(a, b))
            }),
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

/// A user function's call in FROM, told from every other of the statement by what its clones share: the plan's and a recheck's conditions'
/// (`Asked`, made as they were bound) are clones of one call.
pub(super) fn call(plan: &Plan) -> Option<usize> {
    match plan {
        Plan::PlCall { func, .. } => Some(Arc::as_ptr(func) as usize),
        Plan::Join { meta, .. } => meta.from_call.as_ref().map(|fc| Arc::as_ptr(fc) as usize),
        // (WITH ORDINALITY, ROWS FROM.)
        Plan::FunctionScan { calls, .. } => calls.iter().find_map(|c| c.body.as_ref()).map(|b| Arc::as_ptr(b) as usize),
        _ => None,
    }
}

/// Whether a function's call in `plan` reads the rows around it (LATERAL): each of its runs has rows of its own, and `call_node` keeps none.
pub(super) fn lateral_call(plan: &Plan) -> bool {
    match call(plan) {
        Some(_) => crate::sql::explain::plan_observable(plan) && !Reads::of(plan).is_some_and(|r| r.rows.is_empty() && r.ctes.is_empty()),
        None => crate::sql::explain::plan_inputs(plan).into_iter().any(|p| lateral_call(p)),
    }
}

/// `plan`'s node where it is a function's call whose rows a recheck may want (`ExecCtx::keep_calls`): PostgreSQL has a copy of the row of a
/// function that it joined with (ROW_MARK_COPY), and doesn't run it again. One run, read by the statement as it goes and by its
/// rechecks from the start.
pub(super) fn call_node(plan: &Arc<Plan>, ctx: &ExecCtx) -> Result<Option<BoxNode>> {
    if !ctx.calls_kept() {
        return Ok(None);
    }
    if let Some(n) = super::epq::given_node(plan, ctx)? {
        return Ok(Some(n));
    }
    let Some(id) = call(plan) else { return Ok(None) };
    let had = (ctx.replays.get() || ctx.reruns.get()).then(|| ctx.subplans().calls.as_ref().and_then(|c| c.get(&id).cloned())).flatten();
    let store = match had {
        Some(s) => s,
        // (One that reads the rows around has others for each of them.)
        None if !crate::sql::explain::plan_observable(plan) || !Reads::of(plan).is_some_and(|r| r.rows.is_empty() && r.ctes.is_empty()) => return Ok(None),
        None => {
            let s = Rc::new(RefCell::new(Store { node: Some(nodes::open_node(plan, None, ctx)?), rows: Vec::new() }));
            if let Some(c) = ctx.subplans().calls.as_mut() {
                c.insert(id, s.clone());
            }
            s
        }
    };
    Ok(Some(Box::new(KeptNode { plan: plan.clone(), need: None, store: Some(store), at: 0 })))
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
