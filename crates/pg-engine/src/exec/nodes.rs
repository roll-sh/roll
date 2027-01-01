//! Plan nodes other than scans, aggregation, windows and DML.

use super::{BoxNode, ExecCtx, Node, Row, collect, eval_all};
use crate::error::{Error, Result, code};
use crate::sql::expr::{Expr, eval, eval_bool};
use crate::sql::func::{FnCtx, SrfIter, call2};
use crate::sql::plan::{JoinKind, Plan, SetOpKind, SortKey, SrfCall};
use crate::types::Value;
use std::cell::RefCell;
use std::cmp::Ordering;
use super::fasthash::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// A scan of a system catalog (not a system view) the statement runs: the catalog's
/// sequential scan or its index's scan in pg_stat_sys_tables / _indexes, as a scan of the
/// relation counts. (The engine's own catalog lookups read no relation: not counted.)
fn count_catalog_scan(table: crate::catalog::system::SysTable, path: Option<&crate::sql::plan::SysPath>, ctx: &ExecCtx) {
    use crate::sql::plan::Access;
    if table.is_view() {
        return;
    }
    match path.and_then(|p| p.scan.index.as_ref().filter(|_| !matches!(p.scan.access, Access::Seq))) {
        Some((ix, _)) => super::pgstat::count_index_scan(ctx, ix.oid),
        None => super::pgstat::count_seqscan(ctx, table.oid()),
    }
}

/// Start running `plan`.
/// `open` of a plan whose caller reads at most `rows` of its rows (an EXISTS sub-select's one,
/// a scalar one's two): a scan right below (through projections) counts that fraction of its
/// rows in its choice of workers, as PostgreSQL plans a sub-select for the rows it is read
/// for (make_subplan's tuple_fraction).
pub fn open_bounded(plan: &Arc<Plan>, rows: Option<usize>, ctx: &ExecCtx) -> Result<BoxNode> {
    let Some(at) = rows.and_then(|_| bounded_scan(plan)) else {
        return open(plan, ctx);
    };
    let prev = ctx.scan_bound.replace(rows.map(|n| (at, n)));
    let n = open(plan, ctx);
    ctx.scan_bound.set(prev);
    n
}

/// The scan a bound on `p`'s rows bounds (its `ScanPlan`'s address): `p`'s, or one right below
/// projections (ExecSetTupleBound's walk).
fn bounded_scan(mut p: &Plan) -> Option<usize> {
    loop {
        match p {
            Plan::Project { input, .. } | Plan::Barrier { input, .. } => p = input,
            Plan::Scan(s) => return Some(&**s as *const crate::sql::plan::ScanPlan as usize),
            _ => return None,
        }
    }
}

pub fn open(plan: &Arc<Plan>, ctx: &ExecCtx) -> Result<BoxNode> {
    let others = super::others::opened(plan, ctx);
    let plan = others.as_ref().unwrap_or(plan);
    // (Taken first: a mask is for this node alone, whatever happens next.)
    let mut need = ctx.need.take();
    // (Under EXPLAIN ANALYZE a join or a window is told what its parent reads all the
    // same: the Sorts below count their tuples by it.)
    if need.is_none()
        && matches!(**plan, Plan::Join { .. } | Plan::Project { .. } | Plan::Filter { .. } | Plan::Window { .. } | Plan::Barrier { .. })
    {
        need = ctx.logical_need.take();
    }
    let kept = if ctx.reruns.get() { super::kept::node(plan, need.as_deref(), ctx) } else { None };
    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut node = match kept {
        Some(k) => k,
        None => crate::stack::guard(|| open_node(plan, need.as_deref(), ctx))?,
    };
    #[cfg(debug_assertions)]
    {
        node = super::widths::Width::wrap(node, plan, need, ctx);
    }
    if let Some(part) = ctx.worker_parts.borrow().iter().find(|p| p.key == Arc::as_ptr(plan) as usize) {
        node = super::parallel_part::WorkerPart::wrap(node, part.initplans.clone(), part.alone);
    }
    Ok(match &*ctx.instr.borrow() {
        Some(i) => super::InstrNode::wrap(node, Arc::as_ptr(plan) as usize, i.clone()),
        None => node,
    })
}

/// Open `plan`, whose rows' columns outside `need` nothing reads (None: all are read).
pub fn open_need(plan: &Arc<Plan>, need: Option<Vec<bool>>, ctx: &ExecCtx) -> Result<BoxNode> {
    if !ctx.instrumented() {
        ctx.need.set(need.map(Rc::from));
    } else if matches!(
        **plan,
        Plan::Sort { .. } | Plan::Join { .. } | Plan::Project { .. } | Plan::Filter { .. } | Plan::Window { .. } | Plan::Barrier { .. }
    ) {
        ctx.logical_need.set(need.map(Rc::from));
    }
    open(plan, ctx)
}

/// An Aggregate's input, opened with the columns its groups and aggregates read (as its
/// node opens it, and as a rescan opens it again when the input can't rescan itself).
pub(super) fn open_agg_input(input: &Arc<Plan>, groups: &[Expr], aggs: &[crate::sql::plan::AggCall], ctx: &ExecCtx) -> Result<BoxNode> {
    open_need(input, agg_input_need(groups, aggs), ctx)
}

/// An Aggregate over a projection of which it reads some outputs only (`agg_input_need`): the
/// same Aggregate over a projection of those outputs alone, its groups' and aggregates' columns
/// numbered in it, for `AggNode::narrowed` (None: not such an Aggregate, or one this doesn't
/// take). A projection under the Aggregate's mask made its unread outputs NULL and still a row
/// of all of them, which the Aggregate dropped: TPC-H q11's of 16, 3 read. One it reads none of
/// (count(*) over joins) is a projection of no outputs, its rows of none: a chain of nine joins'
/// 21 NULLs evaluated and dropped for each joined row were 53% of its count. Not under EXPLAIN
/// ANALYZE (nothing is masked there), nor for grouping sets, user-defined aggregates, direct
/// arguments, or a projection a worker's part is keyed by.
fn narrow_agg(plan: &Plan, ctx: &ExecCtx) -> Option<Arc<Plan>> {
    let Plan::Agg { input, groups, sets: None, aggs } = plan else { return None };
    let Plan::Project { input: below, exprs } = &**input else { return None };
    if ctx.instrumented() || aggs.iter().any(|a| a.user.is_some() || !a.direct.is_empty()) {
        return None;
    }
    if ctx.worker_parts.borrow().iter().any(|p| p.key == Arc::as_ptr(input) as usize) {
        return None;
    }
    let need = agg_input_need(groups, aggs)?;
    let keep: Vec<usize> = (0..exprs.len()).filter(|&i| need.get(i).copied().unwrap_or(false)).collect();
    if keep.len() == exprs.len() || need.len() > exprs.len() {
        return None;
    }
    // (None read: only when every output is a plain column, whose reading has no effect; any
    // other is evaluated for each row as the projection's arm evaluates it.)
    if keep.is_empty() && !exprs.iter().all(|e| matches!(e, Expr::Col(..))) {
        return None;
    }
    let mut at = vec![usize::MAX; exprs.len()];
    for (j, &i) in keep.iter().enumerate() {
        at[i] = j;
    }
    let map = |i: usize| at[i];
    let re = |e: &Expr| e.clone().remap_cols(&map);
    let aggs = aggs
        .iter()
        .map(|a| {
            let mut a = a.clone();
            a.args = a.args.iter().map(re).collect();
            a.filter = a.filter.as_ref().map(re);
            for k in &mut a.order_by {
                k.expr = re(&k.expr);
            }
            a
        })
        .collect();
    Some(Arc::new(Plan::Agg {
        input: Arc::new(Plan::Project { input: below.clone(), exprs: keep.iter().map(|&i| exprs[i].clone()).collect() }),
        groups: groups.iter().map(re).collect(),
        sets: None,
        aggs,
    }))
}

/// An Aggregate with a volatile grouping key: the same one over a projection that computes
/// the key, once for each row (as the target list below PostgreSQL's Aggregate and its Sort
/// does), its keys and the equal expressions in its aggregates read as that column. Else the
/// key was computed again for each grouping set, after a sort by it, and in `sum(k)` over
/// `GROUP BY k`. None: no such key.
fn keys_once(plan: &Plan) -> Option<Arc<Plan>> {
    let Plan::Agg { input, groups, sets, aggs } = plan else { return None };
    if !groups.iter().any(Expr::is_volatile) {
        return None;
    }
    let n = crate::sql::binder::optimize::width(input);
    let mut exprs: Vec<Expr> = crate::sql::paths::analyzejoins::col_types(input).into_iter().enumerate().map(|(i, t)| Expr::Col(i, t)).collect();
    exprs.resize_with(n, || Expr::Const(Value::Null, crate::types::DataType::Unknown));
    for g in groups.iter().map(Expr::uncollated).filter(|g| g.is_volatile()) {
        if !exprs[n..].iter().any(|e| e.same_as(g)) {
            exprs.push(g.clone());
        }
    }
    let made = exprs.split_off(n);
    exprs.extend(made.iter().map(|m| m.unwritten().clone()));
    let read = |e: &Expr| e.clone().read_as(&made, n);
    let aggs = aggs
        .iter()
        .map(|a| {
            let mut a = a.clone();
            a.args = a.args.iter().map(read).collect();
            a.filter = a.filter.as_ref().map(read);
            for k in &mut a.order_by {
                k.expr = read(&k.expr);
            }
            a
        })
        .collect();
    let groups = groups.iter().map(read).collect();
    Some(Arc::new(Plan::Agg {
        input: Arc::new(Plan::Project { input: input.clone(), exprs }),
        groups,
        sets: sets.clone(),
        aggs,
    }))
}

/// The columns an Aggregate's groups and aggregates read of its input (None: all).
fn agg_input_need(groups: &[Expr], aggs: &[crate::sql::plan::AggCall]) -> Option<Vec<bool>> {
    let mut ex: Vec<&Expr> = groups.iter().collect();
    for a in aggs {
        ex.extend(super::need::agg_exprs(a)?);
    }
    super::need::of(ex)
}

/// `node`, the input of the aggregation `agg` (its plan) opened by `open_agg_input` and about
/// to be read to its end: as a `WholeScan` when it is an index scan under an enclosing row
/// (a correlated SubPlan's aggregate over an index scan), else as it is.
pub(super) fn whole_scan(agg: Option<&Plan>, node: BoxNode, ctx: &ExecCtx) -> BoxNode {
    use crate::sql::plan::Access;
    let Some(Plan::Agg { input, groups, aggs, .. }) = agg else { return node };
    let Plan::Scan(s) = &**input else { return node };
    if !matches!(s.access, Access::Index { .. }) || s.index.is_none() || ctx.outer.borrow().is_empty() || ctx.instrumented() {
        return node;
    }
    Box::new(WholeScan {
        scan: node,
        plan: input.clone(),
        need: agg_input_need(groups, aggs),
        run: 0,
        scan_run: 0,
        lk: None,
        left: 0,
        got: Vec::new(),
        rows: Vec::new(),
        at: None,
        started: false,
        width: s.table.columns.len(),
        whole: false,
    })
}

/// An aggregate's input that is an index scan under an enclosing row, run again for each
/// (a correlated SubPlan's: TPC-H q20's sum over lineitem by l_partkey and l_suppkey, 8,332
/// runs of 7 rows): from its second run on, a plain scan by equality with the enclosing
/// row's values reads its index entries, its rows and its filter as a nested loop's lookup
/// reads an outer row's (`Lookup::batch` of one outer row, the enclosing row: the entries
/// where the last level holds them, the rows by one sorted multi-get, the filter over the
/// stored values, only the columns read decoded), where the scan node's rescan binds its
/// ranges, opens its iterators and fetches again. The aggregate reads every row of a run, so
/// the scan's rows, their order and its counts are the scan node's. The first run is the
/// scan node's own (its scan is counted as it opens), and so is a run the lookup leaves (a
/// value a kernel leaves to `eval`, a key with more rows than a batch holds), and every run
/// of a scan a lookup can't read (`Lookup::new`).
struct WholeScan {
    scan: BoxNode,
    plan: Arc<Plan>,
    need: Option<Vec<bool>>,
    /// The runs before this one, and the run `scan` was opened or last rescanned for.
    run: u64,
    scan_run: u64,
    /// The lookup and its scratch, made at the second run (None inside: not a scan a lookup
    /// reads), and the runs it left to `scan` one after another (after a few: every run).
    lk: Option<Option<Box<(super::lookup::Lookup, super::lookup::LookupScratch)>>>,
    left: u32,
    got: Vec<super::lookup::Got>,
    /// This run's rows (the table's columns a row) and the next one's place (None: the run
    /// is `scan`'s).
    rows: Vec<Value>,
    at: Option<usize>,
    started: bool,
    width: usize,
    /// Nothing the aggregate computes can fail on a row (`AggNode::reads_every_row`): a run's
    /// rows, read and counted together, are all taken. What a lookup asks of a modelled
    /// table's key of several rows.
    whole: bool,
}

impl WholeScan {
    /// The lookup for the scan under the enclosing row as it is now: that row's values are
    /// the lookup's outer row (`Outer(1, k)`: its column `k`).
    fn lookup(&self, ctx: &ExecCtx) -> Result<Option<Box<(super::lookup::Lookup, super::lookup::LookupScratch)>>> {
        let Plan::Scan(s) = &*self.plan else { return Ok(None) };
        let Some(frame) = ctx.outer.borrow().last().cloned() else { return Ok(None) };
        let nleft = frame.len();
        // (Each value's type, as the scan's conditions read it.)
        let mut types: Vec<Option<crate::types::DataType>> = vec![None; nleft];
        let mut note = |e: &Expr| {
            e.walk(&mut |x| {
                if let Expr::Outer(1, k, t) = x
                    && let Some(slot) = types.get_mut(*k)
                {
                    *slot = Some(t.clone());
                }
            })
        };
        if let Some((_, b)) = &s.index {
            b.eq.iter().for_each(&mut note);
        }
        s.filter.iter().for_each(&mut note);
        let params: Vec<Expr> =
            types.into_iter().enumerate().map(|(k, t)| Expr::Col(k, t.unwrap_or(crate::types::DataType::Text))).collect();
        let keep = self.need.as_ref().map(|n| {
            let mut k = vec![false; nleft];
            k.extend(n.iter().copied());
            k.resize(nleft + self.width, false);
            k.into_boxed_slice()
        });
        let lk = super::lookup::Lookup::new(JoinKind::Inner, &self.plan, &params, None, nleft, self.width, keep, self.whole, ctx)?;
        Ok(lk.filter(|l| l.batches()).map(|l| {
            let mut sc = super::lookup::LookupScratch::default();
            sc.bound(AHEAD_ENTRIES);
            super::lookup::note_serial();
            Box::new((l, sc))
        }))
    }

    /// This run's rows read by the lookup into `rows` (false: the run is `scan`'s).
    fn looked_up(&mut self, ctx: &ExecCtx) -> Result<bool> {
        use super::lookup::Got;
        if self.lk.is_none() {
            self.lk = Some(self.lookup(ctx)?);
        }
        let Some(Some(b)) = &mut self.lk else { return Ok(false) };
        let (lk, sc) = &mut **b;
        let Some(frame) = ctx.outer.borrow().last().cloned() else { return Ok(false) };
        lk.batch(std::slice::from_ref(&*frame), &mut self.got, &mut self.rows, sc, None);
        // (A run whose filter leaves no row gives the aggregate none to look at a cancel for.)
        ctx.check_now()?;
        if matches!(self.got.first(), Some(Got::Rows(..))) {
            lk.take_counts(sc);
            lk.flush(ctx);
            self.left = 0;
            return Ok(true);
        }
        lk.drop_counts(sc);
        super::pipe::truncate_row(&mut self.rows, 0);
        // (Left run after run: a scan the lookup can't decide.)
        self.left += 1;
        if self.left >= 8 {
            self.lk = Some(None);
        }
        Ok(false)
    }
}

impl Node for WholeScan {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if !self.started {
            self.started = true;
            self.at = None;
            if self.run > 0 && self.looked_up(ctx)? {
                self.at = Some(0);
            } else if self.scan_run != self.run {
                if !self.scan.rescan(ctx)? {
                    self.scan = open_need(&self.plan, self.need.clone(), ctx)?;
                }
                self.scan_run = self.run;
            }
        }
        match self.at {
            None => self.scan.next(ctx),
            Some(at) if at >= self.rows.len() => Ok(None),
            Some(at) => {
                self.at = Some(at + self.width);
                Ok(Some(self.rows[at..at + self.width].iter_mut().map(|v| std::mem::replace(v, Value::Null)).collect()))
            }
        }
    }

    /// (Read again under the enclosing row pushed now: what `next` reads first.)
    fn rescan(&mut self, _ctx: &ExecCtx) -> Result<bool> {
        self.run += 1;
        self.started = false;
        Ok(true)
    }

    fn can_rescan(&self) -> bool {
        true
    }

    fn read_whole_for(&mut self, agg: Option<&super::agg::AggNode>, ctx: &ExecCtx) {
        self.whole = agg.is_some_and(super::agg::AggNode::reads_every_row);
        self.scan.read_whole_for(agg, ctx);
    }
}

/// An UPDATE's node: a postgres_fdw statement sent whole, or ModifyTable's. (Out of
/// `open_node`, whose frame is on every plan level's stack.)
#[inline(never)]
fn open_update(plan: &Arc<Plan>, p: &crate::sql::plan::UpdatePlan, ctx: &ExecCtx) -> Result<BoxNode> {
    match crate::ext::postgres_fdw::direct::open_update(p, ctx)? {
        Some(n) => Ok(n),
        None => Ok(Box::new(super::dml::UpdateNode::new(super::planref::update(plan).expect("an UPDATE"), ctx)?)),
    }
}

/// A DELETE's node: a postgres_fdw statement sent whole, or ModifyTable's.
#[inline(never)]
fn open_delete(plan: &Arc<Plan>, p: &crate::sql::plan::DeletePlan, ctx: &ExecCtx) -> Result<BoxNode> {
    match crate::ext::postgres_fdw::direct::open_delete(p, ctx)? {
        Some(n) => Ok(n),
        None => Ok(Box::new(super::dml::DeleteNode::new(super::planref::delete(plan).expect("a DELETE"), ctx)?)),
    }
}

/// An Append's node. (Out of `open_node`, whose frame is on every plan level's stack.)
#[inline(never)]
fn open_append(inputs: &[Arc<Plan>], inh: bool, ctx: &ExecCtx) -> BoxNode {
    let dml = inh && inputs.first().is_some_and(|p| matches!(&**p, Plan::Update(_) | Plan::Delete(_)));
    // (A UNION ALL's members that are partitions are pruned too: make_partition_pruneinfo
    // for an appendrel of several partitioned tables.)
    let inputs = if (inh && !dml) || (!inh && !inputs.iter().any(|p| p.modifies())) {
        runtime_pruned(inputs, crate::sql::binder::partition::Known::Exec, ctx)
    } else {
        inputs.to_vec()
    };
    // The statements a rule made of one: separate commands.
    let commands = !inh && inputs.iter().any(|p| p.modifies());
    // (Async Foreign Scans: the synchronous members' rows come first.)
    let (inputs, first_async) = if dml || commands { (inputs, None) } else { crate::ext::postgres_fdw::scan::async_order(inputs, ctx) };
    Box::new(AppendNode {
        inputs,
        i: 0,
        cur: None,
        first_async,
        pre: Vec::new(),
        dml,
        done: Vec::new(),
        capture: false,
        commands,
    })
}

pub(super) fn open_node(plan: &Arc<Plan>, need: Option<&[bool]>, ctx: &ExecCtx) -> Result<BoxNode> {
    use super::need as nd;
    Ok(match &**plan {
        Plan::One => Box::new(VecNode::new(vec![Vec::new()])),
        Plan::Empty { .. } => Box::new(VecNode::new(Vec::new())),
        Plan::Values { .. } => Box::new(ValuesNode {
            plan: plan.clone(),
            i: 0,
        }),
        Plan::Scan(s) => super::scan::open_scan(s, Some(plan), need, ctx)?,
        Plan::SysScan { mark: Some(_), .. } => open_locked_sys_scan(plan, need, ctx)?,
        Plan::SysScan { table, filter, path, .. } => {
            count_catalog_scan(*table, path.as_deref(), ctx);
            if let Some(rows) = sys_rescan(*table, filter.as_ref(), path.as_deref(), need, ctx)? {
                return Ok(Box::new(VecNode::new(rows)));
            }
            if let Some(node) = sys_shared_scan(*table, filter.as_ref(), path.as_deref(), need, ctx)? {
                return Ok(node);
            }
            // (A statistics view makes only the columns read above or by the filter:
            // `count(*)` of one fetched every relation's statistics, `stat_views::rows_of`.)
            let reads = stat_reads(*table, filter.as_ref(), need);
            let mut rows = match is_named_rows(*table, filter.as_ref(), reads.as_deref(), ctx)? {
                Some(r) => r,
                None if let Some(r) = sys_obj_rows(*table, filter.as_ref(), path.as_deref(), ctx)? => r,
                None if reads.is_some() => {
                    let sel = crate::catalog::stat_views::StatSel { reads, ..Default::default() };
                    crate::catalog::stat_views::rows_of(*table, ctx, &sel)?
                }
                None => crate::catalog::system::rows(*table, ctx)?,
            };
            // An index scan reads only the rows its conditions select, and checks the filter
            // on those alone (a LIKE's exact prefix as `relname = 'a'`: the pattern `a\` isn't
            // matched against other names; pgjdbc's getTables).
            if let Some(sp) = path.as_deref() {
                rows = sys_index_prefilter(rows, sp, ctx)?;
            }
            let mut deferred = crate::catalog::system::deferred_errors(*table, ctx, &rows);
            // An index path a sort relies on: the rows in that index's order.
            let rows = match path.as_deref() {
                Some(sp) if sp.ordered => {
                    let (rows, perm) = crate::sql::paths::sys_index_order(rows, &sp.scan, ctx)?;
                    for d in deferred.iter_mut() {
                        if let Some(at) = perm.iter().position(|&o| o == d.0) {
                            d.0 = at;
                        }
                    }
                    rows
                }
                _ => rows,
            };
            if !deferred.is_empty() {
                let read = ctx.sys_cols.borrow().get(&table.oid()).cloned().unwrap_or_default();
                let mut in_filter = std::collections::BTreeSet::new();
                if let Some(f) = filter {
                    f.walk(&mut |e| {
                        if let Expr::Col(i, _) = e {
                            in_filter.insert(*i);
                        }
                    });
                }
                return Ok(Box::new(SysScanNode {
                    rows: rows.into_iter().enumerate(),
                    deferred,
                    read,
                    in_filter,
                    filter: filter.clone(),
                }));
            }
            let node: BoxNode = Box::new(VecNode::new(rows));
            match filter {
                Some(f) => Box::new(FilterNode {
                    input: node,
                    pred: f.clone(),
                }),
                None => node,
            }
        }
        Plan::FunctionScan {
            calls, ordinality, ..
        } => Box::new(FunctionScanNode::new(calls, *ordinality, ctx)?),
        // (Called when its first row is asked for: not by a LIMIT 0, nor beside a table without rows.)
        Plan::PlCall { .. } => Box::new(CallNode { plan: plan.clone(), rows: None }),
        // (A subquery read by one of its sorted paths: its rows in that path's order, as
        // its sorted grouping or Unique returns them.)
        Plan::Barrier { input, path: Some(sp), .. } => Box::new(SortNode {
            input: Some(open(input, ctx)?),
            keys: sp.keys.clone(),
            out: Default::default(),
            types: crate::sql::paths::analyzejoins::col_types(input),
            mask: None,
            bound: None,
            presorted: 0,
            key: 0,
            need: None,
            narrow: None,
            target: None,
            below: None,
        }),
        // (Its row is its input's: what is read of it is read of that.)
        Plan::Barrier { input, .. } => return open_need(input, need.map(<[bool]>::to_vec), ctx),
        Plan::Context {
            input,
            frame,
            perms,
            volatile,
            scan,
            custom,
            definer,
            folds,
        } => {
            // STRICT: over a NULL a function in FROM isn't called. (A select list's call has seen to
            // it.)
            if let Some(c) = custom
                && c.func.strict
                && matches!(c.place, crate::sql::plan::SqlFnPlace::From { .. } | crate::sql::plan::SqlFnPlace::FromCols { .. })
                && crate::plpgsql::sql_fn_args(ctx, c)?.iter().any(Value::is_null)
            {
                return Ok(Box::new(VecNode::new(Vec::new())));
            }
            // (The statement is planned, its relations locked and its privileges checked as its owner, the
            // second time too; its arguments are values already.)
            let as_owner = crate::plpgsql::DefinerGuard::of(ctx, *definer);
            let pg_frame = sql_fn_frame(*scan);
            // auto_explain.log_nested_statements: the statement is an executor run of its
            // own in PostgreSQL (fmgr_sql's), its plan logged when it ends.
            let mut explain = if crate::log::logs_nested() {
                crate::ext::auto_explain::start(&ctx.sess.settings.borrow(), true).map(|run| {
                    let instr = run.opts.analyze.then(|| Rc::new(super::Instr::default()));
                    (run, instr)
                })
            } else {
                None
            };
            let outer_instr = explain.as_ref().map(|(_, i)| ctx.instr.replace(i.clone()));
            let mut ran = None;
            let mut snap = None;
            let run = || {
                let _caller = ctx.sess.still_uses();
                ctx.sess.framed(frame.clone(), |_| {
                    let _frame = crate::stack::FnFrame::enter(pg_frame)?;
                    // (Planned per call: a custom plan, or the generic one bound here.)
                    let planned = match custom {
                        Some(c) => crate::plpgsql::sql_fn_context_plan(ctx, c, input, folds.as_deref()),
                        None => Ok(None),
                    };
                    let failed = |e| Ok(Box::new(FailedNode(e)) as Box<dyn Node>);
                    let (plan, own) = match planned {
                        Ok(Some((plan, own))) => (plan, Some(Arc::new(own))),
                        Ok(None) => match folds.as_ref().map_or_else(|| crate::sql::binder::planning_error(input, &[], ctx), |f| f.of_generic(input, ctx)) {
                            Some(e) => return failed(e),
                            None => {
                                if custom.is_some() && !*scan && !*volatile {
                                    ctx.keeps_generic(input);
                                }
                                (input.clone(), perms.clone())
                            }
                        },
                        Err(e) => return failed(e),
                    };
                    let plan = match own {
                        Some(own) => {
                            let made = crate::sql::binder::perms::locked(ctx, (plan, own), |m| &m.1, |now| match custom {
                                Some(c) => {
                                    let (p, o) = crate::plpgsql::sql_fn_again(now, ctx, c)?;
                                    // (The calling statement is planned for the columns there were: more
                                    // after those are left out, others can't be read.)
                                    let types = crate::sql::paths::analyzejoins::col_types;
                                    let (was, is) = (types(input), types(&p));
                                    if !is.starts_with(&was) {
                                        return Err(Error::new(code::SERIALIZATION_FAILURE, "could not serialize access due to concurrent schema change"));
                                    }
                                    let p = match is.len() > was.len() {
                                        true => Arc::new(Plan::Project { input: p, exprs: was.into_iter().enumerate().map(|(i, t)| Expr::Col(i, t)).collect() }),
                                        false => p,
                                    };
                                    Ok((p, Arc::new(o)))
                                }
                                // (A body run when called has no relations of its own.)
                                None => Err(crate::error::internal("a function's statement that can't be bound again")),
                            })?;
                            let p = &made.1;
                            if !volatile && let Some(tag) = p.not_read_only() {
                                return Err(crate::session::cmdtag::not_allowed(tag));
                            }
                            crate::sql::binder::perms::check(p, ctx)?;
                            crate::sql::binder::perms::check_row_security(p, ctx)?;
                            made.0
                        }
                        None => plan,
                    };
                    // A volatile SQL function's statement runs as a command of its own.
                    if *volatile {
                        snap = Some(ctx.fresh_snapshot());
                    }
                    let node = match &snap {
                        Some(s) => ctx.with_snapshot(s.clone(), || open(&plan, ctx)),
                        None => open(&plan, ctx),
                    };
                    ran = Some(plan);
                    node
                })
            };
            // (Planned in it too: a plan made for the call numbers its sub-selects by itself.)
            let mut kept = None;
            let opened = ctx.in_run(&mut kept, run);
            if let Some(outer) = outer_instr {
                *ctx.instr.borrow_mut() = outer;
            }
            drop(as_owner);
            let input = opened?;
            // (One that gives no set stops at its first row, but for a void one's, which isn't used.)
            let set = *scan && custom.as_ref().is_some_and(|c| c.func.returns_set || c.func.ret == crate::types::DataType::Void);
            let whole = ran.as_ref().filter(|p| set || p.modifies()).map(|p| crate::sql::paths::analyzejoins::col_types(p));
            let explain = match (explain.take(), ran) {
                (Some((run, instr)), Some(plan)) => {
                    let params = custom.as_ref().map_or_else(Vec::new, |c| {
                        (0..c.arg_types.len())
                            .map(|i| match ctx.outer_value(1, i) {
                                Ok(Value::Null) | Err(_) => None,
                                Ok(v) => Some(crate::types::text::format_value(&v, &c.arg_types[i], ctx.fmt())),
                            })
                            .collect()
                    });
                    let query = match frame {
                        crate::error::Frame::SqlFn { src, .. } => src.clone(),
                        _ => Arc::from(""),
                    };
                    let scalar = custom.as_ref().is_some_and(|c| matches!(c.place, crate::sql::plan::SqlFnPlace::Scalar));
                    let started = std::time::Instant::now();
                    Some(Box::new(NestedExplain { run, instr, plan, params, query, scalar, started }))
                }
                _ => None,
            };
            Box::new(ContextNode {
                input,
                frame: frame.clone(),
                snap,
                run: kept,
                pg_frame,
                explain,
                definer: *definer,
                whole,
                rest: None,
                failed: None,
            })
        }
        // create_gating_plan: the quals that read no column of the row (pseudoconstant) run
        // once, before the input does; when one fails, the input is never run (a recursive
        // function's `WHERE n > 0` ends its recursion).
        Plan::Filter { input, pred } if gating(pred) && !ctx.instrumented() => Box::new(GateNode {
            plan: input.clone(),
            need: nd::add(need.map(<[bool]>::to_vec), [pred]),
            gates: gates_of(pred),
            filter: rest_of(pred),
            input: None,
        }),
        // (An inner join's: the join runs with the others. Not under EXPLAIN ANALYZE, which
        // counts the join's rows by its plan node.)
        Plan::Join {
            kind: JoinKind::Inner,
            cond: Some(c),
            ..
        } if gating(c) && !ctx.instrumented() => {
            let gates = gates_of(c);
            let mut join = (**plan).clone();
            if let Plan::Join { cond, .. } = &mut join {
                *cond = rest_of(c);
            }
            Box::new(GateNode {
                plan: Arc::new(join),
                need: need.map(<[bool]>::to_vec),
                gates,
                filter: None,
                input: None,
            })
        }
        Plan::Filter { input, pred } => Box::new(FilterNode {
            input: open_need(input, nd::add(need.map(<[bool]>::to_vec), [pred]), ctx)?,
            pred: pred.clone(),
        }),
        Plan::Project { input, exprs } => {
            let (input, exprs) = merge_moves(input, exprs, ctx);
            // (An output nothing reads that is a plain column needs no input column: it
            // evaluates to whatever is there, without effects. Every other is evaluated as
            // ever, its columns read.)
            let input_need = match need {
                Some(m) => nd::of(
                    exprs
                        .iter()
                        .enumerate()
                        .filter(|(i, e)| m.get(*i).copied().unwrap_or(false) || !matches!(e, Expr::Col(..)))
                        .map(|(_, e)| e),
                ),
                None => nd::of(&exprs),
            };
            // (An output nothing reads that is a plain column: NULL, so the input's column isn't
            // moved, and a projection reading few of a join's columns can have the join make
            // only those, `compute_below`. TPC-H q11's aggregate reads 3 of the 16 its
            // projection reordered.)
            let exprs = match need {
                Some(m) => exprs
                    .into_iter()
                    .enumerate()
                    .map(|(i, e)| match e {
                        Expr::Col(_, t) if !m.get(i).copied().unwrap_or(false) => Expr::Const(Value::Null, t),
                        e => e,
                    })
                    .collect(),
                None => exprs,
            };
            Box::new(ProjectNode {
                input: open_need(input, input_need, ctx)?,
                exprs,
                computed: None,
                tried: false,
                topk: None,
                moves: None,
                inplace: None,
                piped: false,
                passed: false,
                plain: None,
                whole: false,
                run: None,
                kernels: None,
                stored: None,
            })
        }
        Plan::ProjectSet { input, exprs, srfs } => Box::new(ProjectSetNode {
            input: open(input, ctx)?,
            exprs: exprs.clone(),
            srfs: srfs.clone(),
            cur: None,
        }),
        // (Grouping sets are a node of their own: none of their code in `AggNode`.)
        Plan::Agg { input, groups, sets: Some(sets), aggs } => {
            if let Some(once) = keys_once(plan)
                && let Plan::Agg { input, groups, aggs, .. } = &*once
            {
                return super::groupsets::open(plan, input, groups, sets, aggs, ctx);
            }
            super::groupsets::open(plan, input, groups, sets, aggs, ctx)?
        }
        Plan::Agg {
            input,
            groups,
            sets,
            aggs,
        } => {
            // (Its estimates from the plan as it is; its expressions and input from the narrowed
            // one, `narrow_agg`.)
            if let Some(narrow) = keys_once(plan).or_else(|| narrow_agg(plan, ctx))
                && let Plan::Agg { input, groups, aggs, .. } = &*narrow
            {
                return Ok(Box::new(
                    super::agg::AggNode::new(open_agg_input(input, groups, aggs, ctx)?, groups.clone(), sets.clone(), aggs.clone())
                        .planned(plan.clone())
                        .narrowed(narrow.clone()),
                ));
            }
            Box::new(
                super::agg::AggNode::new(
                    open_agg_input(input, groups, aggs, ctx)?,
                    groups.clone(),
                    sets.clone(),
                    aggs.clone(),
                )
                    .planned(plan.clone()),
            )
        }
        Plan::Window { input, calls } => {
            // (Its rows are the input's, then the calls' results.)
            let need = (|| {
                let mut ex: Vec<&Expr> = Vec::new();
                for c in calls {
                    ex.extend(c.args.iter().chain(c.key_exprs()));
                    if let crate::sql::plan::WinFunc::Agg(a) = &c.func {
                        ex.extend(nd::agg_exprs(a)?);
                    }
                }
                nd::add(need.map(<[bool]>::to_vec), ex)
            })();
            // (Over a table scan, the Sort PostgreSQL has below its WindowAgg runs as one,
            // within work_mem, and the window reads it a partition at a time.)
            let over_scan = {
                let mut p: &Plan = input;
                loop {
                    match p {
                        Plan::Project { input, .. } | Plan::Filter { input, .. } => p = input,
                        Plan::Scan(s) => break s.index.is_none() && !matches!(s.access, crate::sql::plan::Access::Index { .. }),
                        _ => break false,
                    }
                }
            };
            if over_scan && let Some(keys) = super::window::sort_keys_for(calls, ctx) {
                let sort = Arc::new(Plan::Sort { input: input.clone(), keys: keys.clone() });
                // (Its tuple is the one PostgreSQL's Sort holds: the windows' input target.)
                ctx.sort_target.set(super::window::sort_tuple(calls, need.as_deref()));
                let node = super::window::WindowNode::new(open_need(&sort, need.clone(), ctx)?, calls.clone());
                return Ok(Box::new(node.presorted(&keys).holding(sort).counted(plan, input, need, ctx)));
            }
            let node = super::window::WindowNode::new(open_need(input, need.clone(), ctx)?, calls.clone()).counted(plan, input, need, ctx);
            Box::new(match &**input {
                Plan::Sort { keys, .. } => node.presorted(keys),
                _ => node,
            })
        }
        Plan::Sort { input, keys } => {
            let bound = ctx.sort_bound.take();
            // (A level's Sort over its windows holds their hidden keys too: counted, not carried.)
            let target = ctx.sort_target.take().or_else(|| super::window::level_sort_tuple(input));
            // (A grouping below runs in the form this Sort's plan has of it.)
            super::pghash::note_order_grouping(plan, input, ctx);
            // (A grouping's rows in the sort's order already, as they're made: PostgreSQL's
            // plan has no Sort, and its rows go up as the grouping makes them.)
            if super::pghash::sort_elided(plan, ctx) {
                // (By a collation too, which `output_order` doesn't say: a Sort bounded by a LIMIT would leave its ties in another order than they come in.)
                let collated = keys.iter().all(|k| !k.desc && !k.nulls_first) && same_orders(input, keys, ctx);
                let read = match collated {
                    true => nd::add(need.map(<[bool]>::to_vec), nd::keys(keys)),
                    false => need.map(<[bool]>::to_vec),
                };
                let node = open_need(input, read, ctx)?;
                if collated {
                    return Ok(super::widths::in_order(node, "an ORDER BY", keys));
                }
                let in_order = node.output_order(ctx).is_some_and(|o| {
                    keys.len() <= o.len()
                        && keys.iter().zip(&o).all(|(k, &(c, desc, nf))| {
                            k.using.is_none() && matches!(k.expr, Expr::Col(i, _) if i == c) && k.desc == desc && k.nulls_first == nf
                        })
                });
                if in_order {
                    return Ok(node);
                }
                let need = nd::add(need.map(<[bool]>::to_vec), nd::keys(keys));
                let presorted = super::pghash::presorted_keys(plan, ctx).min(keys.len());
                return Ok(SortNode::boxed(SortNode {
                    presorted: if same_orders(input, &keys[..presorted], ctx) { presorted } else { 0 },
                    key: Arc::as_ptr(plan) as usize,
                    input: Some(node),
                    keys: keys.clone(),
                    out: Default::default(),
                    types: crate::sql::paths::analyzejoins::col_types(input),
                    mask: {
                        let logical = ctx.logical_need.take();
                        need.clone().or_else(|| nd::add(logical.as_deref().map(<[bool]>::to_vec), nd::keys(keys)))
                    },
                    bound,
                    need: need.map(Box::from),
                    narrow: None,
                    target,
                    below: Some(input.clone()),
                }));
            }
            if let Some(d) = distinct_presort(plan, ctx) {
                return Ok(Box::new(SortNode {
                    presorted: 0,
                    key: Arc::as_ptr(plan) as usize,
                    input: Some(d),
                    keys: keys.clone(),
                    out: Default::default(),
                    types: crate::sql::paths::analyzejoins::col_types(input),
                    mask: None,
                    bound,
                    need: None,
                    narrow: None,
                    target,
                    below: None,
                }));
            }
            let need = nd::add(need.map(<[bool]>::to_vec), nd::keys(keys));
            let mut presorted = super::pghash::presorted_keys(plan, ctx).min(keys.len());
            if presorted > 0 && !same_orders(input, &keys[..presorted], ctx) {
                presorted = 0;
            }
            let sorted = presorted > 0 && comes_sorted(input, ctx);
            let node = open_need(input, need.clone(), ctx)?;
            // (As `sorted_for`: all of it sorted, not each run of what isn't in runs.)
            if presorted > 0 && !sorted && !comes_by(&node, &keys[..presorted], ctx) {
                presorted = 0;
            }
            SortNode::boxed(SortNode {
                presorted,
                key: Arc::as_ptr(plan) as usize,
                input: Some(node),
                keys: keys.clone(),
                out: Default::default(),
                types: crate::sql::paths::analyzejoins::col_types(input),
                // (Under EXPLAIN ANALYZE, which reads whole rows, the mask the parent meant.)
                mask: {
                    let logical = ctx.logical_need.take();
                    need.clone().or_else(|| nd::add(logical.as_deref().map(<[bool]>::to_vec), nd::keys(keys)))
                },
                bound,
                need: need.map(Box::from),
                narrow: None,
                target,
                below: Some(input.clone()),
            })
        }
        Plan::Limit {
            input,
            limit,
            offset,
            with_ties,
            sorted,
        } => Box::new(LimitNode {
            input: {
                if *sorted {
                    super::widths::still_sorted(input, ctx);
                }
                note_below_limit(plan, input, ctx);
                // ExecSetTupleBound: a sort right below needs only LIMIT + OFFSET rows; a
                // scan right below is read for them (its choice of workers).
                ctx.sort_bound.set(tuple_bound(input, limit, offset, with_ties, ctx));
                let scan = bounded_scan(input).and_then(|at| Some((at, limit_rows(limit, offset, with_ties, ctx)?)));
                let prev = ctx.scan_bound.get();
                if scan.is_some() {
                    ctx.scan_bound.set(scan);
                }
                let need = match with_ties {
                    Some(k) => nd::add(need.map(<[bool]>::to_vec), nd::keys(k)),
                    None => need.map(<[bool]>::to_vec),
                };
                let n = open_need(input, need, ctx);
                ctx.sort_bound.set(None);
                ctx.scan_bound.set(prev);
                n?
            },
            limit: limit.clone(),
            offset: offset.clone(),
            with_ties: with_ties.clone(),
            state: None,
            last: None,
            drain: input.modifies(),
        }),
        // (Rows a nondeterministic collation finds equal: never a Unique comparing bytes.)
        // (create_final_distinct_paths: no key left to tell rows apart, the first row is the
        // one distinct row, and nothing past it is read.)
        Plan::Distinct { input, on: None, .. } if crate::sql::explain::distinct_keys_fixed(input) => Box::new(LimitNode {
            drain: input.writes(),
            input: open(input, ctx)?,
            limit: Some(Expr::Const(Value::Int8(1), crate::types::DataType::Int8)),
            offset: None,
            with_ties: None,
            state: None,
            last: None,
        }),
        Plan::Distinct { input, on, hashed, nondet, .. } => {
            let unique = if nondet.is_empty() { UniqueNode::of(plan, input, on.is_none(), ctx)? } else { None };
            match unique {
                Some(u) => u,
                None => Box::new(DistinctNode {
                    input: open(input, ctx)?,
                    on: on.clone(),
                    seen: HashMap::default(),
                    prev: None,
                    hashed: (on.is_none() || *hashed).then(|| plan.clone()),
                    out: None,
                    rows: None,
                    presort: None,
                    nondet: nondet.clone(),
                }),
            }
        }
        Plan::SetOp {
            kind,
            all,
            left,
            right,
            nondet,
            ..
        } => match SortedSetOpNode::of(*kind, *all, left, right, nondet, plan, ctx) {
            Some(n) => n,
            None => Box::new(SetOpNode::new(*kind, *all, left.clone(), right.clone()).nondet(nondet).planned(plan.clone())),
        },
        // (A UNION ALL that is the query's own has no row marks: a recheck reads it again whole.)
        Plan::Append { inputs, inh: None, alias: Some(_), .. } if ctx.rechecks_level() => {
            Box::new(Reread { input: ctx.as_recheck_subplan(|| open_append(inputs, false, ctx)) })
        }
        Plan::Append { inputs, inh, .. } => open_append(inputs, inh.is_some(), ctx),
        Plan::Join {
            kind,
            left,
            right,
            cond,
            hash,
            params,
            nleft,
            nright,
            meta,
        } => {
            if *kind == JoinKind::Inner
                && matches!(**left, Plan::One)
                && *nleft == 0
                && cond.is_none()
                && hash.is_none()
                && params.is_empty()
                && !ctx.instrumented()
            {
                // (Beside the one row of no columns, a set-returning function's body put in place of its call, say: that
                // alone, its rows made as they are asked for.)
                return open_need(right, need.map(<[bool]>::to_vec), ctx);
            } else if let Some((left, right, meta)) = merge_as_parallel_hash(plan, ctx)
                && let Some((lk, rk)) = hash
            {
                // A Merge Join PostgreSQL runs as a Parallel Hash Join under its Gather: the
                // inner side hashed unsorted, the outer side read in no order.
                Box::new(HashJoinNode::new(
                    *kind,
                    open_need(&left, nd::join_left(need, *nleft, lk, cond.as_ref()), ctx)?,
                    left,
                    right,
                    lk.clone(),
                    rk.clone(),
                    cond.clone(),
                    *nleft,
                    *nright,
                    &meta,
                    need,
                ))
            } else if let Some((lk, rk)) = hash
                && params.is_empty()
                && meta.swapped
                && matches!(kind, JoinKind::Semi | JoinKind::Anti)
                && meta.method != Some(crate::sql::plan::JoinMethod::Merge)
            {
                // Hash Right Semi / Anti Join: the left rows hashed, the right rows
                // probing.
                Box::new(RightSemiNode {
                    left: left.clone(),
                    right: right.clone(),
                    lneed: nd::join_left(need, *nleft, lk, cond.as_ref()),
                    lup: nd::slice(need, 0, *nleft),
                    rneed: semi_right_need(*nleft, rk, cond.as_ref()),
                    lkeys: lk.clone(),
                    rkeys: rk.clone(),
                    cond: cond.clone(),
                    out: None,
                    anti: *kind == JoinKind::Anti,
                    nbuckets: meta.hash_buckets,
                    est: meta.hash_inner,
                    key: Arc::as_ptr(plan) as usize,
                })
            } else if let Some((lk, rk)) = hash
                && params.is_empty()
            {
                if meta.method == Some(crate::sql::plan::JoinMethod::Merge) {
                    let keys = merge_sort_keys(rk, right, &meta.merge_dirs);
                    let (lnorm, rnorm) = super::pipe::norms(lk, rk);
                    let lkeys = lk.iter().zip(&keys).map(|(e, k)| SortKey { expr: e.clone(), ..k.clone() }).collect();
                    // (An order only the planner's word gives isn't counted on: `sorted_for`,
                    // `merge_passed`, `in_merge_order`.)
                    if comes_sorted(left, ctx) && keys_by_value(left, lk, &meta.merge_dirs, ctx) == lk.len() {
                        super::widths::expect(left, "a merge join's outer side", lkeys, &lnorm, ctx);
                    }
                    if comes_sorted(right, ctx) && keys_by_value(right, rk, &meta.merge_dirs, ctx) == rk.len() {
                        super::widths::expect(right, "a merge join's inner side", keys, &rnorm, ctx);
                    }
                }
                let mut outer = open_need(left, nd::join_left(need, *nleft, lk, cond.as_ref()), ctx)?;
                if meta.method == Some(crate::sql::plan::JoinMethod::Merge) && !matches!(kind, JoinKind::Right | JoinKind::Full) {
                    let keys = merge_sort_keys(rk, right, &meta.merge_dirs);
                    let lkeys: Vec<SortKey> = lk.iter().zip(&keys).map(|(e, k)| SortKey { expr: e.clone(), ..k.clone() }).collect();
                    outer = sorted_for(outer, left, lkeys, ctx);
                }
                let mut join = HashJoinNode::new(
                    *kind,
                    outer,
                    left.clone(),
                    right.clone(),
                    lk.clone(),
                    rk.clone(),
                    cond.clone(),
                    *nleft,
                    *nright,
                    meta,
                    need,
                );
                join.filter_key = Arc::as_ptr(plan) as usize;
                if meta.method == Some(crate::sql::plan::JoinMethod::Merge) {
                    join.outer_by_value = keys_by_value(left, lk, &meta.merge_dirs, ctx);
                }
                Box::new(join)
            } else if *kind == JoinKind::Full
                && params.iter().all(|e| e.columns().is_empty())
                && matches!(cond, Some(Expr::Const(Value::Bool(false) | Value::Null, _)))
            {
                // FULL JOIN ON false: a Merge Full Join whose constant-false clause makes
                // every outer row compare greater (mj_ConstFalseJoin): the inner rows come
                // out first, then the outer ones, each null-extended.
                Box::new(ConstFalseFullNode {
                    left: Some(open(left, ctx)?),
                    right: right.clone(),
                    params: params.clone(),
                    nleft: *nleft,
                    nright: *nright,
                    pending: None,
                })
            } else {
                let memo_keys = meta.memoize.as_ref().map(|m| &m.keys[..]).unwrap_or(&[]);
                let lneed = nd::join_left(need, *nleft, params.iter().chain(memo_keys), cond.as_ref());
                let mut nl = NestLoopNode::new(
                    *kind,
                    open_need(left, lneed.clone(), ctx)?,
                    left.clone(),
                    lneed,
                    right.clone(),
                    cond.clone(),
                    params.clone(),
                    *nleft,
                    *nright,
                );
                nl.key = Arc::as_ptr(plan) as usize;
                nl.report_rescans = !meta.material && !matches!(kind, JoinKind::Right | JoinKind::Full);
                nl.keep = join_keep(need, cond.as_ref(), *nleft + *nright);
                if let Some(m) = meta.memoize.as_ref().filter(|_| !params.is_empty()) {
                    nl.memo = Some(Memoize {
                        keys: m.keys.clone(),
                        key: Arc::as_ptr(plan) as usize + 1,
                        cache: HashMap::default(),
                        binary: m.binary,
                        vals: Vec::new(),
                        tlist: m.tlist.clone(),
                        lru: Default::default(),
                        stamp: 0,
                        mem: 0,
                        limit: super::pghash::hash_mem(ctx) as u64,
                    });
                }
                Box::new(nl)
            }
        }
        Plan::With { ctes, body, names } => {
            // CTEs are computed on demand (so LIMIT stops an endless recursive CTE, and unread
            // rows are never produced). A data-modifying one starts when first read; those not
            // read to their end run to completion after the main query, the last one first
            // (ExecPostprocessPlan). All of them read the statement's snapshot, so none sees
            // what another writes.
            let mut dml = Vec::new();
            for (i, (id, p)) in ctes.iter().enumerate() {
                // (Read again as far as it ran, where nothing it reads has changed. One that stands in for a join's side: where the join keeps that.)
                let stands_in = names.get(i).is_some_and(String::is_empty);
                if !p.modifies() && !(stands_in && super::kept::read_again(body, *id)) && ctx.cte_kept(p) && ctx.ctes.borrow().contains_key(id) {
                    continue;
                }
                // (Nor at a recheck, but one that reads the row: `ExecCtx::in_recheck`.)
                let rechecks = ctx.rechecks_now() && !p.modifies();
                let by_row = super::reads_enclosing(p, 0);
                if rechecks && !by_row && ctx.ctes.borrow().contains_key(id) {
                    continue;
                }
                ctx.cte_plans.borrow_mut().insert(*id, Rc::new(crate::sql::explain::CtePlan::of(p)));
                let state = if p.modifies() {
                    let st = Rc::new(RefCell::new(CteState {
                        node: None,
                        store: CteState::store(p, ctx),
                        dml: Some(p.clone()),
                        failed: None,
                    }));
                    dml.push(st.clone());
                    st
                } else {
                    // (Read by the statement's plan at a recheck too: what a function in it gave can't depend on the row, and stands.)
                    let mut node = match rechecks {
                        true => ctx.as_statement(|| open(p, ctx))?,
                        false => open(p, ctx)?,
                    };
                    let frames = ctx.outer.borrow().clone();
                    if !frames.is_empty() && by_row {
                        node = Box::new(Framed { input: node, frames });
                    }
                    Rc::new(RefCell::new(CteState {
                        node: Some(node),
                        store: CteState::store(p, ctx),
                        dml: None,
                        failed: None,
                    }))
                };
                ctx.temp_cleanup.register_cte(&state);
                ctx.ctes.borrow_mut().insert(*id, state);
            }
            if dml.is_empty() && !ctes.iter().any(|(_, c)| super::reads_enclosing(c, 0)) {
                open(body, ctx)?
            } else if dml.is_empty() {
                // (A CTE that reads a value of the row outside is computed again for the next
                // one: the body can't be rescanned alone, and `WithNode` never is.)
                Box::new(WithNode { body: open(body, ctx)?, dml, queues: false })
            } else {
                // The AFTER triggers of all its statements fire at its end, in the order
                // their events were queued (AfterTriggerEndQuery).
                let queues = !ctx.after_running.replace(true);
                let body = match open(body, ctx) {
                    Ok(b) => b,
                    Err(e) => {
                        if queues {
                            ctx.after_running.set(false);
                            ctx.after_queue.borrow_mut().clear();
                        }
                        return Err(e);
                    }
                };
                Box::new(WithNode { body, dml, queues })
            }
        }
        Plan::CteScan { id, .. } => {
            let state = ctx
                .ctes
                .borrow()
                .get(id)
                .cloned()
                .ok_or_else(|| crate::error::internal(format!("CTE {id} not materialised")))?;
            let instr = ctx.instr.borrow().clone();
            let slot = state.borrow_mut().store.reader();
            Box::new(CteScanNode { state, slot, instr, id: *id })
        }
        Plan::Recursive {
            id,
            base,
            recursive,
            all,
            ..
        } => Box::new(RecursiveNode {
            id: *id,
            base: Some(open(base, ctx)?),
            recursive: recursive.clone(),
            all: *all,
            norms: if *all { Vec::new() } else { output_norms(base, ctx) },
            seen: HashMap::default(),
            working: Vec::new(),
            produced: None,
            gates: Default::default(),
            acct: ctx.instr.borrow().clone().map(|instr| {
                let allowed = super::workmem::work_mem(ctx);
                Box::new(RecursiveAcct {
                    key: Arc::as_ptr(plan) as usize,
                    instr,
                    types: crate::sql::paths::analyzejoins::col_types(base),
                    tables: [super::workmem::StoreMem::new(allowed, false), super::workmem::StoreMem::new(allowed, false)],
                    held: [Vec::new(), Vec::new()],
                    started: false,
                })
            }),
        }),
        Plan::WorkScan { id, .. } => {
            let rows = ctx.work.borrow().get(id).cloned().unwrap_or_default();
            Box::new(RcNode { rows, i: 0 })
        }
        Plan::EnrScan { name, .. } => {
            let rows = ctx
                .enrs
                .borrow()
                .iter()
                .rev()
                .find(|e| e.name == *name)
                .map(|e| e.rows.clone())
                .unwrap_or_default();
            Box::new(RcNode { rows, i: 0 })
        }
        Plan::LockRows {
            input,
            marks,
            width,
        } => {
            // (Row marks: ExecutorStart takes es_output_cid.)
            ctx.txn.borrow_mut().output_cid();
            let (input, copies) = ctx.sess.row_copies.borrow_mut().of(input).unwrap_or_else(|| (input.clone(), Default::default()));
            if let Some(i) = &*ctx.instr.borrow() {
                i.made_of.borrow_mut().extend(copies.nodes.iter().copied());
            }
            Box::new(LockRowsNode {
                node: open(&input, ctx)?,
                plan: input,
                marks: marks.clone(),
                copies,
                width: *width,
            })
        }
        Plan::Insert(_) => Box::new(super::dml::InsertNode::new(super::planref::insert(plan).expect("an INSERT"), ctx)?),
        Plan::Update(p) => open_update(plan, p, ctx)?,
        Plan::Delete(p) => open_delete(plan, p, ctx)?,
        Plan::Merge(p) => Box::new(super::merge::MergeNode::new(p.clone(), ctx)?),
        Plan::Foreign(f) => crate::ext::fdw::open(f, ctx)?,
    })
}

/// ExecLockRows: each row the level returns has its locked relations' rows locked (in row
/// mark order); a row whose lock is skipped (SKIP LOCKED, deleted concurrently) goes, and
/// one a concurrent update changed is rechecked (EvalPlanQual): the level's plan run again
/// over the newest version of the locked rows and the same rows of the others, giving the
/// row to return, or none when it no longer qualifies.
struct LockRowsNode {
    node: BoxNode,
    plan: Arc<Plan>,
    marks: Arc<Vec<crate::sql::plan::LockMark>>,
    /// The sources that are no tables, whose rows `plan` returns too: a recheck joins the same ones.
    copies: Arc<crate::sql::paths::Copies>,
    width: usize,
}

impl Node for LockRowsNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        use super::epq::Test;
        use super::scan::{Locked, Xltw, lock_row};
        'rows: loop {
            let Some(row) = self.node.next(ctx)? else {
                return Ok(None);
            };
            let mut tests: Vec<Test> = Vec::with_capacity(self.marks.len());
            let mut changed = false;
            for m in self.marks.iter() {
                let key = match row.get(m.col) {
                    Some(Value::Bytea(k)) => k.to_vec(),
                    // (The nullable side of an outer join: no row to lock.)
                    _ => {
                        tests.push(Test::Absent);
                        continue;
                    }
                };
                let Some((mark, wait)) = m.lock else {
                    tests.push(Test::Row(key, None));
                    continue;
                };
                let oid = super::epq::key_table(&key);
                let Some(t) = m.tables.iter().find(|t| t.oid == oid).or(m.tables.first()) else {
                    tests.push(Test::Row(key, None));
                    continue;
                };
                // (A foreign table's row: locked by the scan's remote query.)
                if t.foreign.is_some() {
                    tests.push(Test::Row(key, None));
                    continue;
                }
                let locked = lock_row(t, &key, mark, wait, Xltw::Lock, ctx)?;
                if matches!(locked, Locked::Same | Locked::Newer(_)) {
                    crate::exec::sizing::row_locked(t, &key, crate::exec::scan::lock_mode(mark), ctx)?;
                }
                match locked {
                    // (ExecLockRows passes over a row a later command of ours wrote, too.)
                    Locked::Gone | Locked::Skipped | Locked::Later => continue 'rows,
                    Locked::Same => tests.push(Test::Row(key, None)),
                    Locked::Newer(b) => {
                        changed = true;
                        tests.push(Test::Row(key, Some(b)));
                    }
                }
            }
            let mut row = if changed {
                match super::epq::relocked(&self.plan, &self.copies, &row, tests, ctx)? {
                    Some(r) => r,
                    None => continue,
                }
            } else {
                row
            };
            row.truncate(self.width);
            return Ok(Some(row));
        }
    }
}

/// SELECT ... FOR UPDATE / SHARE over a catalog: its scan under a `CatalogLockNode`. (Out of
/// line: `open_node` recurses once per plan node, and an unoptimized build gives every
/// arm's locals room in its frame.)
#[inline(never)]
fn open_locked_sys_scan(plan: &Arc<Plan>, need: Option<&[bool]>, ctx: &ExecCtx) -> Result<BoxNode> {
    let Plan::SysScan { table, filter, path, alias, mark: Some((m, w)) } = &**plan else {
        return open_node(plan, need, ctx);
    };
    let unmarked = Arc::new(Plan::SysScan {
        table: *table,
        filter: filter.clone(),
        path: path.clone(),
        alias: alias.clone(),
        mark: None,
    });
    let col = table.columns().iter().position(|(n, _)| n == "oid");
    // (The lock reads each row's oid, whatever is read above.)
    let need: Option<Vec<bool>> = need.map(|n| {
        let mut n = n.to_vec();
        if let Some(c) = col {
            if n.len() <= c {
                n.resize(c + 1, false);
            }
            n[c] = true;
        }
        n
    });
    let input = open_node(&unmarked, need.as_deref(), ctx)?;
    Ok(match col {
        Some(col) => Box::new(CatalogLockNode {
            input,
            class: table.oid(),
            col,
            mode: super::scan::lock_mode(*m),
            wait: *w,
        }),
        None => input,
    })
}

/// The rows of a call that runs its function (`Plan::PlCall`).
fn call_rows(plan: &Plan, ctx: &ExecCtx) -> Result<Vec<Row>> {
    use crate::sql::plan::CallRow;
    let Plan::PlCall { func, args, ncols, coll, scan, row } = plan else { unreachable!() };
    let vals = eval_all(args, &[], ctx)?;
    let _frame = scan.then(|| crate::stack::FnFrame::hold(crate::stack::PG_FUNCSCAN_FRAME));
    let mut rows = if func.strict && vals.iter().any(Value::is_null) {
        // STRICT: NULL in → NULL out, without running the body.
        if func.returns_set {
            Vec::new()
        } else {
            vec![Vec::new()]
        }
    } else {
        crate::plpgsql::call_function_coll(ctx, func, vals, coll.as_deref())?
    };
    // (An empty row: a NULL result.)
    match row {
        CallRow::Value => rows.iter_mut().for_each(|r| {
            let v = if r.is_empty() { Value::Null } else { Value::Record(Arc::new(std::mem::take(r))) };
            *r = vec![v];
        }),
        CallRow::OrNone => rows.retain(|r| !r.is_empty()),
        CallRow::Columns => rows.iter_mut().filter(|r| r.is_empty()).for_each(|r| r.resize(*ncols, Value::Null)),
    }
    // (In FROM a composite result that is NULL is a row of NULLs: ExecMakeTableFunctionResult. Of the function's columns as above; here
    // of a lone output parameter's.)
    if *scan && let [(_, crate::types::DataType::Row(t))] = &func.out_cols[..] {
        for v in rows.iter_mut().flatten().filter(|v| v.is_null()) {
            *v = Value::Record(Arc::new(vec![Value::Null; t.len()]));
        }
    }
    Ok(rows)
}

/// What the plan of a scalar call gives that only calls its function (`Binder::scalar_fn_body`: one row of it, and maybe a projection of
/// that), as its nodes would: most of what a short function's call cost was opening them. None: another plan.
pub(super) fn called(plan: &Plan, ctx: &ExecCtx) -> Result<Option<Vec<Row>>> {
    let (exprs, p) = match plan {
        Plan::Project { input, exprs } => (Some(exprs), &**input),
        p => (None, p),
    };
    let Plan::Limit { input, limit: Some(Expr::Const(Value::Int8(1), _)), offset: None, with_ties: None, .. } = p else { return Ok(None) };
    if !matches!(**input, Plan::PlCall { .. }) {
        return Ok(None);
    }
    let mut rows = call_rows(input, ctx)?;
    rows.truncate(1);
    if let (Some(exprs), Some(r)) = (exprs, rows.first_mut()) {
        *r = eval_all(exprs, r, ctx)?;
    }
    Ok(Some(rows))
}

/// `Plan::PlCall`: the function called at the first row (ExecFunctionScan, ExecResult).
struct CallNode {
    plan: Arc<Plan>,
    rows: Option<VecNode>,
}

impl Node for CallNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let rows = match &mut self.rows {
            Some(r) => r,
            r => r.insert(VecNode::new(call_rows(&self.plan, ctx)?)),
        };
        rows.next(ctx)
    }
}

pub struct VecNode {
    rows: std::vec::IntoIter<Row>,
}

/// SELECT ... FOR UPDATE / SHARE over a system catalog: each row the scan returns is locked
/// (`locks::catalog_row_key` by its oid) as heap_lock_tuple locks a catalog tuple, so DDL
/// updating it (GRANT, an in-place update) waits, and waits for it.
struct CatalogLockNode {
    input: BoxNode,
    class: u32,
    col: usize,
    mode: crate::txn::locks::RowLockMode,
    wait: crate::sql::plan::Wait,
}

impl Node for CatalogLockNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        use crate::sql::plan::Wait;
        use crate::txn::locks::WaitPolicy;
        loop {
            let Some(row) = self.input.next(ctx)? else {
                return Ok(None);
            };
            let Some(Value::Oid(oid)) = row.get(self.col) else {
                return Ok(Some(row));
            };
            let key = crate::txn::locks::catalog_row_key(self.class, *oid);
            let policy = match self.wait {
                Wait::Block => WaitPolicy::Block,
                Wait::NoWait => WaitPolicy::NoWait,
                Wait::SkipLocked => WaitPolicy::SkipLocked,
            };
            let name = crate::catalog::system::SysTable::by_oid(self.class)
                .map_or_else(String::new, |t| t.name().to_string());
            let got = ctx
                .txn
                .borrow_mut()
                .lock_row(self.class, &key, self.mode, policy, &|| name.clone(), &|| None)?;
            if got {
                return Ok(Some(row));
            }
        }
    }
}

impl VecNode {
    pub fn new(rows: Vec<Row>) -> Self {
        VecNode {
            rows: rows.into_iter(),
        }
    }
}

impl Node for VecNode {
    fn next(&mut self, _: &ExecCtx) -> Result<Option<Row>> {
        Ok(self.rows.next())
    }

    fn count_rest(&mut self, _: &ExecCtx) -> Result<Option<u64>> {
        let n = self.rows.len() as u64;
        self.rows = Vec::new().into_iter();
        Ok(Some(n))
    }
}

struct RcNode {
    rows: Rc<Vec<Row>>,
    i: usize,
}

impl Node for RcNode {
    fn next(&mut self, _: &ExecCtx) -> Result<Option<Row>> {
        let r = self.rows.get(self.i).cloned();
        self.i += 1;
        Ok(r)
    }
}

/// A VALUES list's rows, read through the statement's plan (not a copy of its expressions).
struct ValuesNode {
    plan: Arc<Plan>,
    i: usize,
}

impl Node for ValuesNode {
    fn restartable(&self, _ctx: &ExecCtx) -> bool {
        true
    }

    fn restart(&mut self, _ctx: &ExecCtx) -> Result<()> {
        self.i = 0;
        Ok(())
    }

    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let Plan::Values { rows, .. } = &*self.plan else {
            unreachable!("a VALUES node of another plan")
        };
        let Some(r) = rows.get(self.i) else {
            return Ok(None);
        };
        self.i += 1;
        Ok(Some(eval_all(r, &[], ctx)?))
    }
}

/// A catalog's rows as one statement scans it again and again (`sys_rescan`).
pub struct SysRescan {
    /// The catalog and the role they were generated for.
    cat: Arc<crate::catalog::Catalog>,
    role: u32,
    /// None: the catalog has errors deferred until a column is read (it is scanned whole
    /// each time, as before).
    rows: Option<Arc<crate::catalog::system::SysRows>>,
}

/// The `column = value` among `f`'s conjuncts (only the first conjunct with `first_only`)
/// that a hash on the column can serve and picks the fewest rows (pg_depend's
/// `refclassid = 1259 AND refobjid = x` picked every relation's rows by its first conjunct,
/// and the rest was evaluated on each: Django's sequences query, 150 ms at 10,000 tables): a built-in `=` over an integer, oid or
/// "char" column, or a name / text column under a deterministic collation (whose equality is
/// the bytes'), with a value (constant, or of outer references) of the column's own type.
/// Its column, and the rows whose value equals it, in row order (None: the value is NULL, and
/// the strict `=` is true for no row).
fn sys_equality(
    f: &Expr,
    rows: &crate::catalog::system::SysRows,
    first_only: bool,
    ctx: &ExecCtx,
) -> Result<Option<(usize, Option<Vec<u32>>)>> {
    fn split<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
        match e {
            Expr::And(items) => items.iter().for_each(|i| split(i, out)),
            e => out.push(e),
        }
    }
    let mut conj = Vec::new();
    split(f, &mut conj);
    if first_only {
        // (A later conjunct too when none before it can raise anything: for the rows it
        // leaves out the conjunction is false, whatever the others give.)
        let quiet = conj.iter().take_while(|c| quiet_filter(c)).count();
        conj.truncate((quiet + 1).min(conj.len()));
    }
    let mut best: Option<(usize, Vec<u32>)> = None;
    for c in conj {
        let Some((k, vals)) = sys_eq_values(c, ctx)? else { continue };
        // (`=` NULL: true for no row.)
        if matches!(c, Expr::Call(..)) && vals.first().is_some_and(Value::is_null) {
            return Ok(Some((k, None)));
        }
        let mut picked: Vec<u32> = Vec::new();
        let mut served = true;
        for v in vals.iter().filter(|v| !v.is_null()) {
            let same = |x: &Value| {
                matches!(
                    (x, v),
                    (Value::Oid(_), Value::Oid(_))
                        | (Value::Int2(_), Value::Int2(_))
                        | (Value::Int4(_), Value::Int4(_))
                        | (Value::Int8(_), Value::Int8(_))
                        | (Value::Char(_), Value::Char(_))
                        | (Value::Text(_), Value::Text(_))
                )
            };
            match rows.lookup(k, v, &same) {
                Some(ix) => picked.extend(ix),
                None => {
                    served = false;
                    break;
                }
            }
        }
        if !served {
            continue;
        }
        if vals.len() > 1 {
            picked.sort_unstable();
            picked.dedup();
        }
        if best.as_ref().is_none_or(|b| picked.len() < b.1.len()) {
            best = Some((k, picked));
        }
    }
    Ok(best.map(|(k, ix)| (k, Some(ix))))
}

/// The column and the values conjunct `c` compares it with for equality: a built-in `=`
/// (one value), `= ANY (array)` or `IN (...)` (ORMs' `relname IN ('t')`, which read every
/// row), deterministic collations only, values that read no column of the row and run no
/// subquery. None: another kind of conjunct.
fn sys_eq_values(c: &Expr, ctx: &ExecCtx) -> Result<Option<(usize, Vec<Value>)>> {
    let plain = |e: &Expr| {
        let mut sub = false;
        e.walk(&mut |x| sub |= matches!(x, Expr::Subquery(_)));
        !sub && e.columns().is_empty() && !e.is_volatile()
    };
    let builtin_eq = |d: &crate::sql::func::FuncDef| {
        d.name == "=" && d.oid < crate::catalog::FIRST_USER_OID && d.coll.as_ref().is_none_or(|c| c.deterministic)
    };
    Ok(match c {
        Expr::Call(d, args, _) if args.len() == 2 && builtin_eq(d) => {
            let (k, other) = match (&args[0], &args[1]) {
                (Expr::Col(k, _), o) | (o, Expr::Col(k, _)) => (*k, o),
                _ => return Ok(None),
            };
            if !plain(other) {
                return Ok(None);
            }
            Some((k, vec![crate::sql::expr::eval(other, &[], ctx)?]))
        }
        Expr::ArrayOp { left, right, op, all: false } if builtin_eq(op) && plain(right) => {
            let Expr::Col(k, _) = **left else { return Ok(None) };
            match crate::sql::expr::eval(right, &[], ctx)? {
                Value::Array(a) => Some((k, a.items.clone())),
                _ => None,
            }
        }
        Expr::InList(x, items, false) if items.iter().all(|(e, d)| builtin_eq(d) && plain(e)) => {
            let Expr::Col(k, _) = **x else { return Ok(None) };
            let vals = items.iter().map(|(e, _)| crate::sql::expr::eval(e, &[], ctx)).collect::<Result<Vec<_>>>()?;
            Some((k, vals))
        }
        _ => None,
    })
}

/// A catalog generated per scan whose index conditions or filter's first conjunct fix its
/// object column (`system::obj_column`: pg_description's `objoid = x`): that object's rows
/// alone (`system::rows_of_object`).
fn sys_obj_rows(
    table: crate::catalog::system::SysTable,
    filter: Option<&Expr>,
    path: Option<&crate::sql::plan::SysPath>,
    ctx: &ExecCtx,
) -> Result<Option<Vec<Row>>> {
    let Some(col) = crate::catalog::system::obj_column(table) else { return Ok(None) };
    let mut conds: Vec<&Expr> = Vec::new();
    if let Some(sp) = path
        && let crate::sql::plan::Access::Index { quals, .. } = &sp.scan.access
    {
        conds.extend(quals.iter().map(|q| &q.expr));
    }
    if let Some(f) = filter {
        let mut first = f;
        while let Expr::And(items) = first {
            match items.first() {
                Some(i) => first = i,
                None => break,
            }
        }
        conds.push(first);
    }
    for c in conds {
        match col_pin(col, c, ctx)? {
            Some(Some(o)) => return crate::catalog::system::rows_of_object(table, ctx, o),
            Some(None) => return Ok(Some(Vec::new())),
            None => {}
        }
    }
    Ok(None)
}

/// How many rescans of a catalog per statement read one relation's rows alone
/// (`sys_rel_rows`) before the whole catalog is generated, at least: an eighth of the
/// relations otherwise (`rel_rescans`; a nested loop over a schema's 1,000 relations into
/// pg_attribute generated its 150,000 rows of 11,000 tables, 140 ms against 5).
const REL_RESCANS: u32 = 16;

fn rel_rescans(cat: &crate::catalog::Catalog) -> u32 {
    let rels = cat.tables.len() + cat.views.len() + cat.indexes.len() + cat.sequences.len();
    REL_RESCANS.max((rels / 8) as u32)
}

/// `rel_rescans` for pg_depend's rows of one object (`sys_depend_rows`): fewer, since one
/// object's derivation costs about as much as a sixtieth of the relations' rows do.
fn depend_rescans(cat: &crate::catalog::Catalog) -> u32 {
    let rels = cat.tables.len() + cat.views.len() + cat.indexes.len() + cat.sequences.len();
    REL_RESCANS.max((rels / 64) as u32)
}

/// How many inner rows a hash join asks its outer side to restrict itself to at most
/// (`Node::restrict_keys`; the outer side restricts itself only when the keys are few
/// against its rows: a schema's 1,500 relations against pg_attribute's 150,000 rows).
const RESTRICT_KEYS: usize = 1 << 16;

/// The value conjunct `c` sets `table`'s relation column to (`system::rel_column`), as
/// `sys_equality` reads such a conjunct: a built-in `=` between the column and a value (a
/// constant, or of outer references) of its type. Some(None): the value is NULL.
fn rel_pin(
    table: crate::catalog::system::SysTable,
    c: &Expr,
    ctx: &ExecCtx,
) -> Result<Option<Option<u32>>> {
    let Some(col) = crate::catalog::system::rel_column(table) else {
        return Ok(None);
    };
    col_pin(col, c, ctx)
}

/// The oid conjunct `c` sets column `col` to (`rel_pin`'s reading).
fn col_pin(col: usize, c: &Expr, ctx: &ExecCtx) -> Result<Option<Option<u32>>> {
    let Expr::Call(d, args, _) = c else { return Ok(None) };
    if d.name != "=" || args.len() != 2 || d.oid >= crate::catalog::FIRST_USER_OID {
        return Ok(None);
    }
    let other = match (&args[0], &args[1]) {
        (Expr::Col(k, _), o) | (o, Expr::Col(k, _)) if *k == col => o,
        _ => return Ok(None),
    };
    let mut sub = false;
    other.walk(&mut |e| sub |= matches!(e, Expr::Subquery(_)));
    if sub || !other.columns().is_empty() || other.is_volatile() {
        return Ok(None);
    }
    Ok(match crate::sql::expr::eval(other, &[], ctx)? {
        Value::Null => Some(None),
        Value::Oid(o) => Some(Some(o)),
        _ => None,
    })
}

/// `col_pin`, where the value may also come from sub-selects that read nothing of the
/// enclosing rows (InitPlans: run once per statement, as an index scan's condition on one
/// runs it when the scan starts).
fn oid_pin(col: usize, c: &Expr, ctx: &ExecCtx) -> Result<Option<Option<u32>>> {
    let Expr::Call(d, args, _) = c else { return Ok(None) };
    if d.name != "=" || args.len() != 2 || d.oid >= crate::catalog::FIRST_USER_OID {
        return Ok(None);
    }
    let other = match (&args[0], &args[1]) {
        (Expr::Col(k, _), o) | (o, Expr::Col(k, _)) if *k == col => o,
        _ => return Ok(None),
    };
    let mut ok = other.columns().is_empty();
    other.walk(&mut |e| match e {
        Expr::Subquery(s) if !s.params.is_empty() || s.kind != crate::sql::expr::SubqueryKind::Scalar || s.func.is_some() => {
            ok = false
        }
        Expr::Call(d, ..) if d.volatility == 'v' => ok = false,
        _ => {}
    });
    if !ok {
        return Ok(None);
    }
    Ok(match crate::sql::expr::eval(other, &[], ctx)? {
        Value::Null => Some(None),
        Value::Oid(o) => Some(Some(o)),
        _ => None,
    })
}

/// pg_depend's rows of the one object a rescan's conjuncts pin as dependent (`classid = c AND
/// objid = o`, in any order: a rescan picks its rows by any of its equalities,
/// `sys_equality`), derived alone (`system::depend_rows_of`) when pg_depend's rows aren't
/// generated already: EF Core's `NOT EXISTS (SELECT ... FROM pg_depend WHERE classid =
/// (SELECT ...) AND objid = cls.oid AND deptype IN ('e', 'x'))`.
fn sys_depend_rows(f: &Expr, ctx: &ExecCtx) -> Result<Option<Arc<crate::catalog::system::SysRows>>> {
    use crate::catalog::system::{SysRows, SysTable};
    if crate::catalog::system::rows_cached(SysTable::PgDepend, ctx).is_some() {
        return Ok(None);
    }
    fn split<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
        match e {
            Expr::And(items) => items.iter().for_each(|i| split(i, out)),
            e => out.push(e),
        }
    }
    let mut conj = Vec::new();
    split(f, &mut conj);
    let (mut class, mut obj) = (None, None);
    for c in conj {
        if class.is_none() {
            class = oid_pin(0, c, ctx)?;
        }
        if obj.is_none() {
            obj = col_pin(1, c, ctx)?;
        }
    }
    let rows = match (class, obj) {
        // (`= NULL`: true for no row.)
        (Some(None), _) | (_, Some(None)) => Vec::new(),
        (Some(Some(c)), Some(Some(o))) => match crate::catalog::system::depend_rows_of(ctx, c, o)? {
            Some(r) => r,
            None => return Ok(None),
        },
        _ => return Ok(None),
    };
    Ok(Some(Arc::new(SysRows::new(rows))))
}

/// The rows of the one relation a scan of a cacheable catalog reads, generated alone
/// (`system::rows_of_rel`), when its rows aren't generated already and its index path's
/// conditions or its filter's first conjunct pin the catalog's relation column: the rows
/// those read of the whole catalog are among them, in the same order, so the scan reads the
/// same rows (a catalog query right after DDL, psql's `\d`, would otherwise generate the
/// whole catalog for one relation).
fn sys_rel_rows(
    table: crate::catalog::system::SysTable,
    filter: Option<&Expr>,
    path: Option<&crate::sql::plan::SysPath>,
    ctx: &ExecCtx,
) -> Result<Option<Arc<crate::catalog::system::SysRows>>> {
    if crate::catalog::system::rel_column(table).is_none() {
        return Ok(None);
    }
    let mut conds: Vec<&Expr> = Vec::new();
    if let Some(sp) = path
        && let crate::sql::plan::Access::Index { quals, .. } = &sp.scan.access
    {
        conds.extend(quals.iter().map(|q| &q.expr));
    }
    if let Some(f) = filter {
        // (The first conjunct, as `sys_equality` splits the filter.)
        let mut first = f;
        while let Expr::And(items) = first {
            match items.first() {
                Some(i) => first = i,
                None => break,
            }
        }
        conds.push(first);
    }
    for c in conds {
        if let Some(pin) = rel_pin(table, c, ctx)? {
            if crate::catalog::system::rows_cached(table, ctx).is_some() {
                return Ok(None);
            }
            let rows = match pin {
                Some(rel) => match crate::catalog::system::rows_of_rel(table, ctx, rel)? {
                    Some(r) => r,
                    None => return Ok(None),
                },
                None => Vec::new(),
            };
            return Ok(Some(Arc::new(crate::catalog::system::SysRows::new(rows))));
        }
    }
    // pg_class read through its name index: the relations of those names alone.
    if let Some(bounds) = class_name_bounds(table, filter, path, ctx)?
        && crate::catalog::system::rows_cached(table, ctx).is_none()
        && let Some(rows) = crate::catalog::system::class_rows_named(ctx, &bounds)?
    {
        return Ok(Some(Arc::new(crate::catalog::system::SysRows::new(rows))));
    }
    Ok(None)
}

/// The bounds an index scan of pg_class puts on `relname` (`pg_class_relname_nsp_index`'s
/// first column: `=`, or a pattern's prefix range), with built-in operators comparing bytes.
/// Postgres's scan reads only the index entries within them. A scan without a planned path
/// reads as the index scan its EXPLAIN shows (`sys_derived`).
fn class_name_bounds(
    table: crate::catalog::system::SysTable,
    filter: Option<&Expr>,
    path: Option<&crate::sql::plan::SysPath>,
    ctx: &ExecCtx,
) -> Result<Option<crate::catalog::system::NameBounds>> {
    if table != crate::catalog::system::SysTable::PgClass {
        return Ok(None);
    }
    let Some(sp) = path else {
        return match filter.and_then(|f| sys_derived(table, f)) {
            Some((_, conds)) => derived_name_bounds(&conds, ctx),
            None => Ok(None),
        };
    };
    let crate::sql::plan::Access::Index { quals, .. } = &sp.scan.access else {
        return Ok(None);
    };
    let mut bounds = crate::catalog::system::NameBounds::default();
    let mut any = false;
    for q in quals {
        let Expr::Call(d, args, _) = &q.expr else { continue };
        // (The key as the index applies it: of pg_class's indexes only the name index's first
        // column takes a string, whatever form the key has there. psql's `relname ~ '^(t)$'
        // COLLATE default` gives `relname = 't'::text` with relname read as text, and it
        // generated every pg_class row for one: 30-80 ms at 10,000 tables.)
        if q.col != 0 || args.len() != 2 {
            continue;
        }
        any |= name_bound(&mut bounds, d, &args[1], ctx)?;
    }
    Ok(any.then_some(bounds))
}

/// Narrows `bounds` by `relname op other` (`d` the operator) when it is a built-in operator
/// comparing bytes and `other` reads no column and runs no subquery or volatile function:
/// whether it did.
fn name_bound(
    bounds: &mut crate::catalog::system::NameBounds,
    d: &crate::sql::func::FuncDef,
    other: &Expr,
    ctx: &ExecCtx,
) -> Result<bool> {
    if d.oid >= crate::catalog::FIRST_USER_OID {
        return Ok(false);
    }
    // (An equality under any deterministic collation is the bytes'; a range needs byte
    // order.)
    let equal = d.name == "=";
    if d.coll.as_ref().is_some_and(|c| if equal { !c.deterministic } else { !c.bytewise() }) {
        return Ok(false);
    }
    let mut sub = false;
    other.walk(&mut |e| sub |= matches!(e, Expr::Subquery(_)));
    if sub || !other.columns().is_empty() || other.is_volatile() {
        return Ok(false);
    }
    let v = crate::sql::expr::eval(other, &[], ctx)?;
    let Some(s) = v.as_str() else { return Ok(false) };
    let s = s.to_string();
    let (lo, hi) = match d.name {
        "=" => (Some((s.clone(), true)), Some((s, true))),
        ">=" | "~>=~" => (Some((s, true)), None),
        ">" | "~>~" => (Some((s, false)), None),
        "<=" | "~<=~" => (None, Some((s, true))),
        "<" | "~<~" => (None, Some((s, false))),
        _ => return Ok(false),
    };
    bounds.narrow(lo, hi);
    Ok(true)
}

/// A catalog scan without a planned path whose filter has conditions on a catalog index's
/// leading columns is shown by EXPLAIN as that index's scan (`explain::sys_index_scan`, the
/// index the planner would pick), and runs as one: the filter with the conditions the index
/// uses whole first, then the rest (an index scan checks its filter only on the rows they
/// select; EF Core's `NOT EXISTS (SELECT ... FROM pg_depend ...) AND relname IN ('t')` ran
/// its subplan on every pg_class row, 41,416 at 10,000 tables, 100-200 ms a statement), and
/// those index conditions, a pattern's fixed prefix among them (lossy: psql's `\d t5000`,
/// `relname ~ '^(t5000)$'`, matched the pattern against every name).
fn sys_derived(
    table: crate::catalog::system::SysTable,
    f: &Expr,
) -> Option<(Expr, Vec<crate::sql::explain::SysCond>)> {
    use crate::sql::explain::SysCond;
    if table.is_view() {
        return None;
    }
    let (_, conds, rest) = crate::sql::explain::sys_index_scan(table.name(), f, &table.columns())?;
    let mut all: Vec<Expr> = (conds.iter())
        .filter_map(|c| match c {
            SysCond::Expr(e) => Some(e.clone()),
            SysCond::Bound(..) => None,
        })
        .collect();
    all.extend(rest);
    let filter = match all.len() {
        1 => all.swap_remove(0),
        _ => Expr::And(all),
    };
    Some((filter, conds))
}

/// The bounds `sys_derived`'s index conditions put on pg_class's `relname` (column 1).
fn derived_name_bounds(
    conds: &[crate::sql::explain::SysCond],
    ctx: &ExecCtx,
) -> Result<Option<crate::catalog::system::NameBounds>> {
    use crate::sql::explain::SysCond;
    let relname = |e: &Expr| match e {
        Expr::Col(1, _) => true,
        Expr::Relabel(x, _) | Expr::Cast(x, _, _, false) => matches!(**x, Expr::Col(1, _)),
        _ => false,
    };
    let mut bounds = crate::catalog::system::NameBounds::default();
    let mut any = false;
    for c in conds {
        match c {
            SysCond::Expr(Expr::Call(d, args, _)) if args.len() == 2 => {
                if relname(&args[0]) {
                    any |= name_bound(&mut bounds, d, &args[1], ctx)?;
                } else if d.name == "=" && relname(&args[1]) {
                    any |= name_bound(&mut bounds, d, &args[0], ctx)?;
                }
            }
            // (A pattern's fixed prefix: `=` for an exact pattern, else a range.)
            SysCond::Bound(1, op, v) => {
                let v = v.clone();
                match *op {
                    "=" => bounds.narrow(Some((v.clone(), true)), Some((v, true))),
                    ">=" => bounds.narrow(Some((v, true)), None),
                    "<" => bounds.narrow(None, Some((v, false))),
                    _ => continue,
                }
                any = true;
            }
            _ => {}
        }
    }
    Ok(any.then_some(bounds))
}

/// The rows of a catalog scan run once per outer row (a nested loop's parameterized inner
/// side, a correlated sub-select): None when the scan reads no outer value, or reads a
/// system view.
///
/// Postgres reads such a scan through the catalog's index (an index scan per outer row, or a
/// syscache lookup), never the whole catalog each time; the engine generates a catalog's rows
/// whole, which per outer row made a join over a full run's catalogs quadratic
/// (information_schema.column_domain_usage, oidjoins' checks: minutes). So a catalog's rows
/// are generated once per statement (for its catalog and role: the rows as of the statement's
/// start, which is what its snapshot gives Postgres's scans; a cacheable catalog's are its
/// database's shared ones, `system::rows_shared`), and an equality between a column and an
/// outer value (`pk.oid = fk.atttypid`) finds the rows it matches through a hash on that
/// column, as the index would; the whole filter is still checked on each.
fn sys_rescan(
    table: crate::catalog::system::SysTable,
    filter: Option<&Expr>,
    path: Option<&crate::sql::plan::SysPath>,
    need: Option<&[bool]>,
    ctx: &ExecCtx,
) -> Result<Option<Vec<Row>>> {
    // (A view's rows may change within a statement, as pg_settings after set_config:
    // Postgres runs its function again on a rescan with new parameters.)
    let Some(f) = filter else { return Ok(None) };
    if table.is_view() || !f.has_outer_refs() {
        return Ok(None);
    }
    let cat = ctx.catalog();
    let role = ctx.current_user();
    let cached = ctx
        .sys_rescans
        .borrow()
        .get(&table.oid())
        .filter(|e| Arc::ptr_eq(&e.cat, &cat) && e.role == role)
        .cloned();
    // (The first few rescans of a catalog not generated yet read one relation's rows alone;
    // past them, the whole catalog is generated, once.)
    let scans = ctx.sys_rel_scans.borrow().get(&table.oid()).copied().unwrap_or(0);
    let rel_rows = match &cached {
        None if table == crate::catalog::system::SysTable::PgDepend => match scans < depend_rescans(&cat) {
            true => sys_depend_rows(f, ctx)?,
            false => None,
        },
        None if crate::catalog::system::rows_cacheable(table) && scans < rel_rescans(&cat) => {
            sys_rel_rows(table, Some(f), path, ctx)?
        }
        None if crate::catalog::system::obj_column(table).is_some() => {
            sys_obj_rows(table, Some(f), path, ctx)?.map(|r| Arc::new(crate::catalog::system::SysRows::new(r)))
        }
        _ => None,
    };
    let all = match rel_rows {
        Some(r) => {
            *ctx.sys_rel_scans.borrow_mut().entry(table.oid()).or_default() += 1;
            r
        }
        None => {
            let entry = match cached {
                Some(e) => e,
                None => {
                    let rows = if crate::catalog::system::rows_cacheable(table) {
                        Some(crate::catalog::system::rows_shared(table, ctx)?)
                    } else {
                        let rows = crate::catalog::system::rows(table, ctx)?;
                        let deferred = crate::catalog::system::deferred_errors(table, ctx, &rows);
                        deferred
                            .is_empty()
                            .then(|| Arc::new(crate::catalog::system::SysRows::new(rows)))
                    };
                    let e = Rc::new(SysRescan { cat, role, rows });
                    ctx.sys_rescans.borrow_mut().insert(table.oid(), e.clone());
                    e
                }
            };
            let Some(all) = &entry.rows else { return Ok(None) };
            all.clone()
        }
    };
    let all = &all;
    let found = match sys_index_equality(path, all, ctx)? {
        Some(e) => Some(e),
        None => sys_equality(f, all, false, ctx)?,
    };
    let picked = match found {
        Some((_, None)) => return Ok(Some(Vec::new())),
        Some((_, Some(ix))) => Some(ix),
        None => class_name_bounds(table, Some(f), path, ctx)?.map(|b| sys_named(all, &b)),
    };
    // (Only the columns read above are copied, `RowChunk::project`; an index order a sort
    // relies on is found on whole rows first.)
    let ordered = path.filter(|sp| sp.ordered);
    let copy = if ordered.is_some() { None } else { need };
    let mut out = Vec::new();
    // (The filter is checked on a row holding the columns it reads.)
    let reads = filter_reads(f);
    let mut scratch: Row = Vec::new();
    let mut check = |c: &crate::catalog::system::RowChunk, i: usize| -> Result<()> {
        ctx.check()?;
        c.fill(i, reads.as_deref(), &mut scratch);
        if eval_bool(f, &scratch, ctx)? {
            out.push(c.project(i, copy));
        }
        Ok(())
    };
    match &picked {
        Some(ix) => ix.iter().try_for_each(|&i| {
            let (c, k) = all.locate(i as usize);
            check(c, k)
        })?,
        None => all.places().try_for_each(|(_, c, i)| check(c, i))?,
    }
    // An index path a sort relies on: the rows in that index's order.
    if let Some(sp) = ordered {
        out = crate::sql::paths::sys_index_order(out, &sp.scan, ctx)?.0;
    }
    Ok(Some(out))
}

/// The rows an index scan's equality conditions (`Access::Index` quals: the index's key
/// column `=` a value) select, as `sys_equality`'s: Postgres's index scan reads only those
/// (and checks the filter on them alone).
fn sys_index_equality(
    path: Option<&crate::sql::plan::SysPath>,
    rows: &crate::catalog::system::SysRows,
    ctx: &ExecCtx,
) -> Result<Option<(usize, Option<Vec<u32>>)>> {
    let Some(sp) = path else { return Ok(None) };
    let crate::sql::plan::Access::Index { quals, .. } = &sp.scan.access else {
        return Ok(None);
    };
    // (Each as the index applies it, and as the filter wrote it.)
    let conds: Vec<Expr> = (quals.iter())
        .flat_map(|q| [Some(q.expr.clone()), (!q.lossy).then(|| q.orig.clone())])
        .flatten()
        .collect();
    if conds.is_empty() {
        return Ok(None);
    }
    sys_equality(&Expr::And(conds), rows, false, ctx)
}

/// A scan of a cacheable catalog (`system::rows_cacheable`): its database's shared rows,
/// each copied only once it is a candidate, read a row at a time as the filter over the
/// whole rows was. An index scan's equality conditions (`sys_index_equality`) give the
/// candidates, as Postgres's index scan reads only those; otherwise, when the filter's first
/// conjunct is an equality a hash on the column serves, only the rows it is true or NULL for
/// are checked (for the others the conjunction is false before anything else in it is
/// evaluated, as it was). In an index's order when a sort relies on it.
fn sys_shared_scan(
    table: crate::catalog::system::SysTable,
    filter: Option<&Expr>,
    path: Option<&crate::sql::plan::SysPath>,
    need: Option<&[bool]>,
    ctx: &ExecCtx,
) -> Result<Option<BoxNode>> {
    if !crate::catalog::system::rows_cacheable(table) {
        return Ok(None);
    }
    // The index conditions first: an index scan checks the filter only on the rows they
    // select (a LIKE's exact prefix as `relname = 'a'`: the pattern `a\` isn't matched
    // against other names; pgjdbc's getTables).
    let quals: Vec<Expr> = match path.map(|sp| &sp.scan.access) {
        Some(crate::sql::plan::Access::Index { quals, .. }) => quals.iter().map(|q| q.expr.clone()).collect(),
        _ => Vec::new(),
    };
    // (A scan without a planned path as the index scan its EXPLAIN shows: its index
    // conditions first, `sys_derived`; a pattern's prefix bounds `relname`,
    // `class_name_bounds`.)
    let derived = match (path, filter) {
        (None, Some(f)) => sys_derived(table, f).map(|(d, _)| d),
        _ => None,
    };
    let checked = match (quals.is_empty(), filter) {
        _ if derived.is_some() => derived,
        (true, _) => filter.cloned(),
        (false, Some(f)) => Some(Expr::And(quals.into_iter().chain([f.clone()]).collect())),
        (false, None) => None,
    };
    let filter = checked.as_ref();
    // A whole catalog read in no order the scan gives: `count(*)` of it counts what the
    // relation maps keep (`system::row_count`) without generating any row, and the rows are
    // made only if something reads them (a session's first `count(*)` of pg_class after
    // connecting generated the whole catalog).
    let plain = path.is_none_or(|p| {
        matches!(p.scan.access, crate::sql::plan::Access::Seq | crate::sql::plan::Access::Unplanned) && !p.ordered
    });
    if filter.is_none() && plain && {
        use crate::catalog::system::SysTable::*;
        matches!(table, PgClass | PgAttribute | PgAttrdef | PgIndex)
    } {
        return Ok(Some(Box::new(LazyRowsNode {
            table,
            catalog: ctx.catalog(),
            filter: None,
            need: need.map(Rc::from),
            rows: None,
            peeked: None,
        })));
    }
    let rows = match sys_rel_rows(table, filter, path, ctx)? {
        Some(r) => r,
        // pg_class's first read in this catalog version: of the relations its filter fixes
        // alone, or (a filter that can't raise anything) made once a hash join above has
        // said which relations or schemas it can match (`LazyRowsNode`).
        None if table == crate::catalog::system::SysTable::PgClass
            && plain
            && crate::catalog::system::rows_cached(table, ctx).is_none() =>
        {
            let w = match filter {
                Some(f) => class_where(f, ctx)?,
                None => Default::default(),
            };
            match crate::catalog::system::class_rows_where(ctx, &w)? {
                Some(r) => Arc::new(crate::catalog::system::SysRows::new(r)),
                None if filter.is_none_or(quiet_filter) => {
                    return Ok(Some(Box::new(LazyRowsNode {
                        table,
                        catalog: ctx.catalog(),
                        filter: filter.cloned(),
                        need: need.map(Rc::from),
                        rows: None,
                        peeked: None,
                    })));
                }
                None => crate::catalog::system::rows_shared(table, ctx)?,
            }
        }
        // (pg_attribute's: of the relations a hash join above can match.)
        None if table == crate::catalog::system::SysTable::PgAttribute
            && plain
            && filter.is_none_or(quiet_filter)
            && crate::catalog::system::rows_cached(table, ctx).is_none() =>
        {
            return Ok(Some(Box::new(LazyRowsNode {
                table,
                catalog: ctx.catalog(),
                filter: filter.cloned(),
                need: need.map(Rc::from),
                rows: None,
                peeked: None,
            })));
        }
        None => crate::catalog::system::rows_shared(table, ctx)?,
    };
    // (The names' bounds only when no index equality picks the rows: they are checked
    // against every row.)
    let equal = sys_index_equality(path, &rows, ctx)?;
    let named = match equal {
        None => class_name_bounds(table, filter, path, ctx)?.map(|b| sys_named(&rows, &b)),
        Some(_) => None,
    };
    let picked = match equal {
        Some((_, ix)) => Some(ix.unwrap_or_default()),
        None if named.is_some() => named,
        None => match filter {
            Some(f) => equality_picked(f, &rows, ctx)?,
            None => None,
        },
    };
    // An index path a sort relies on: the candidates in that index's order.
    if let Some(sp) = path.filter(|sp| sp.ordered) {
        let cand: Vec<Row> = match &picked {
            Some(ix) => ix.iter().map(|&i| rows.row(i as usize)).collect(),
            None => rows.iter().collect(),
        };
        let sorted = crate::sql::paths::sys_index_order(cand, &sp.scan, ctx)?.0;
        let node: BoxNode = Box::new(VecNode::new(sorted));
        return Ok(Some(match filter {
            Some(f) => Box::new(FilterNode {
                input: node,
                pred: f.clone(),
            }),
            None => node,
        }));
    }
    Ok(Some(Box::new(SharedRowsNode::new(rows, picked, filter, need.map(Rc::from)))))
}

/// The rows an index path's conditions select (all of them for another path).
#[inline(never)]
fn sys_index_prefilter(rows: Vec<Row>, sp: &crate::sql::plan::SysPath, ctx: &ExecCtx) -> Result<Vec<Row>> {
    let crate::sql::plan::Access::Index { quals, .. } = &sp.scan.access else { return Ok(rows) };
    if quals.is_empty() {
        return Ok(rows);
    }
    let mut kept = Vec::with_capacity(rows.len());
    'rows: for r in rows {
        for q in quals {
            if !eval_bool(&q.expr, &r, ctx)? {
                continue 'rows;
            }
        }
        kept.push(r);
    }
    Ok(kept)
}

/// The rows of pg_class's `rows` whose `relname` `bounds` admits, in row order.
fn sys_named(rows: &crate::catalog::system::SysRows, bounds: &crate::catalog::system::NameBounds) -> Vec<u32> {
    if let Some(n) = bounds.exact()
        && let Some(ix) = rows.lookup(1, &Value::Text(n.into()), &|x| matches!(x, Value::Text(_)))
    {
        return ix;
    }
    (rows.places())
        .filter(|&(_, c, i)| c.with_value(i, 1, |v| v.as_str().is_some_and(|n| bounds.admits(n))))
        .map(|(n, ..)| n as u32)
        .collect()
}

/// The columns of statistics view `table` (`stat_views::generated_here`) a scan's parent reads
/// (`need`) and its filter reads: the ones `stat_views::rows_of` makes. None: all of them, or
/// not such a view.
fn stat_reads(table: crate::catalog::system::SysTable, filter: Option<&Expr>, need: Option<&[bool]>) -> Option<Vec<bool>> {
    if !crate::catalog::stat_views::generated_here(table) {
        return None;
    }
    let mut reads = need?.to_vec();
    if let Some(f) = filter {
        // (A mask is as long as its last column read: `exec::need`.)
        let fr = filter_reads(f)?;
        if reads.len() < fr.len() {
            reads.resize(fr.len(), false);
        }
        for (i, r) in fr.iter().enumerate() {
            reads[i] |= *r;
        }
    }
    Some(reads)
}

/// The rows of an information_schema view generated per relation
/// (`system::is_rel_columns`) whose filter starts with equalities fixing `table_schema`
/// and/or `table_name` (`WHERE table_schema = 's' AND table_name = 't'`): those relations'
/// alone (`system::is_rows_named`). Only leading conjuncts are read, so the rows left out
/// are those for which the filter stops at one of them, false, as it did over every row.
/// `reads`: a statistics view's columns read (`stat_reads`).
fn is_named_rows(
    table: crate::catalog::system::SysTable,
    filter: Option<&Expr>,
    reads: Option<&[bool]>,
    ctx: &ExecCtx,
) -> Result<Option<Vec<Row>>> {
    let Some((sk, nk)) = crate::catalog::system::is_rel_columns(table) else {
        return Ok(None);
    };
    let Some(f) = filter else { return Ok(None) };
    fn split<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
        match e {
            Expr::And(items) => items.iter().for_each(|i| split(i, out)),
            e => out.push(e),
        }
    }
    let mut conj = Vec::new();
    split(f, &mut conj);
    // (A statistics view's `relid` / `indexrelid`, pinned to an oid as `relname` to a name.)
    let (rk, xk) = match crate::catalog::stat_views::oid_columns(table) {
        Some((r, x)) => (Some(r), x),
        None => (None, None),
    };
    let is_key = |k: usize| k == sk || k == nk || Some(k) == rk || Some(k) == xk;
    let mut sel = crate::catalog::stat_views::StatSel { reads: reads.map(<[bool]>::to_vec), ..Default::default() };
    for c in conj {
        // (`col = v`, or `col = ANY (array of one v)`: Prisma's `table_schema = ANY ($1)`.)
        let (d, k, other, one) = match c {
            Expr::Call(d, args, _) if args.len() == 2 => match (&args[0], &args[1]) {
                (Expr::Col(k, _), o) | (o, Expr::Col(k, _)) if is_key(*k) => (d, *k, o, false),
                _ => break,
            },
            Expr::ArrayOp { left, right, op, all: false } => match &**left {
                Expr::Col(k, _) if is_key(*k) => (op, *k, &**right, true),
                _ => break,
            },
            _ => break,
        };
        if d.name != "=" || d.oid >= crate::catalog::FIRST_USER_OID {
            break;
        }
        if d.coll.as_ref().is_some_and(|c| !c.deterministic) {
            break;
        }
        let mut sub = false;
        other.walk(&mut |e| sub |= matches!(e, Expr::Subquery(_)));
        if sub || !other.columns().is_empty() || other.is_volatile() {
            break;
        }
        let v = crate::sql::expr::eval(other, &[], ctx)?;
        let v = match (one, &v) {
            (false, _) => v,
            (true, Value::Array(a)) if a.items.len() == 1 => a.items[0].clone(),
            _ => break,
        };
        if Some(k) == rk || Some(k) == xk {
            let Value::Oid(o) = v else { break };
            let slot = if Some(k) == rk { &mut sel.relid } else { &mut sel.indexrelid };
            if slot.is_some_and(|x| x != o) {
                return Ok(Some(Vec::new()));
            }
            *slot = Some(o);
            continue;
        }
        let Some(s) = v.as_str() else { break };
        let slot = if k == sk { &mut sel.schema } else { &mut sel.name };
        if slot.as_deref().is_some_and(|x| x != s) {
            // (Two different values: no row has both.)
            return Ok(Some(Vec::new()));
        }
        *slot = Some(s.to_string());
    }
    if sel.schema.is_none() && sel.name.is_none() && sel.relid.is_none() && sel.indexrelid.is_none() {
        return Ok(None);
    }
    crate::catalog::system::is_rows_named(table, ctx, &sel)
}

/// `sys_shared_scan`'s node.
struct SharedRowsNode {
    rows: Arc<crate::catalog::system::SysRows>,
    /// The rows to check, in order (None: all).
    picked: Option<Vec<u32>>,
    i: usize,
    /// Reading all of them: the chunk and the row in it next.
    chunk: (usize, usize),
    filter: Option<Rc<Expr>>,
    /// The filter compiled (`exec::kernel`): what most catalog filters are, evaluated without
    /// `eval`'s calls (`relkind IN (...)` over every pg_class row was most of psql's `\dt`).
    kernel: Option<SysKernel>,
    /// The columns read above (`exec::need`): only those are copied out of the shared rows.
    need: Option<Rc<[bool]>>,
    /// The columns the filter reads (None: all), and the row they are set in to check it.
    reads: Option<Box<[bool]>>,
    scratch: Row,
}

/// The columns filter `f` reads (None: all of them), which a catalog scan sets in the row
/// it checks `f` on (the shared rows are kept by column, `catalog::sysrows`).
fn filter_reads(f: &Expr) -> Option<Box<[bool]>> {
    let mut sub = false;
    f.walk(&mut |e| sub |= matches!(e, Expr::Subquery(_)));
    if sub { None } else { super::need::of([f]).map(Vec::into_boxed_slice) }
}

/// A catalog scan's filter compiled (`exec::kernel`): all of it, or its leading conjuncts
/// that compile and the rest (`relkind IN (...) AND pg_table_is_visible(oid)`, Django's
/// table list, evaluated `relkind`'s test through `eval` on every pg_class row).
struct SysKernel {
    kernel: super::kernel::K,
    rest: Option<Expr>,
}

fn sys_kernel(f: &Expr) -> Option<SysKernel> {
    if let Some(kernel) = super::kernel::compile(f) {
        return Some(SysKernel { kernel, rest: None });
    }
    let Expr::And(items) = f else { return None };
    (1..items.len()).rev().find_map(|n| {
        let kernel = super::kernel::compile(&Expr::And(items[..n].to_vec()))?;
        let rest = match &items[n..] {
            [one] => one.clone(),
            more => Expr::And(more.to_vec()),
        };
        Some(SysKernel { kernel, rest: Some(rest) })
    })
}

/// Whether row `r` passes `f`, the filter (through `kernel`, its compiled form, as far as
/// it tells: the rest is evaluated after a compiled part that is true, `eval_bool`).
fn sys_passes(kernel: Option<&SysKernel>, f: &Expr, r: &Row, ctx: &ExecCtx) -> Result<bool> {
    let Some(k) = kernel else { return eval_bool(f, r, ctx) };
    match (k.kernel.truth(r), &k.rest) {
        (None, _) => eval_bool(f, r, ctx),
        (Some(Some(true)), Some(rest)) => eval_bool(rest, r, ctx),
        (Some(t), _) => Ok(t == Some(true)),
    }
}

impl SharedRowsNode {
    fn new(
        rows: Arc<crate::catalog::system::SysRows>,
        picked: Option<Vec<u32>>,
        filter: Option<&Expr>,
        need: Option<Rc<[bool]>>,
    ) -> SharedRowsNode {
        SharedRowsNode {
            rows,
            picked,
            i: 0,
            chunk: (0, 0),
            kernel: filter.and_then(sys_kernel),
            reads: filter.and_then(filter_reads),
            filter: filter.cloned().map(Rc::new),
            need,
            scratch: Vec::new(),
        }
    }

    /// Whether the row at (`c`, `k`) (`advance`'s) passes the filter `f`.
    fn passes(&mut self, f: &Expr, c: usize, k: usize, ctx: &ExecCtx) -> Result<bool> {
        let (chunk, i) = shared_place(&self.rows, c, k);
        chunk.fill(i, self.reads.as_deref(), &mut self.scratch);
        sys_passes(self.kernel.as_ref(), f, &self.scratch, ctx)
    }

    /// The next row to check, if any.
    fn advance(&mut self) -> Option<(usize, usize)> {
        match &self.picked {
            Some(ix) => {
                let r = *ix.get(self.i)? as usize;
                self.i += 1;
                Some((usize::MAX, r))
            }
            None => {
                let chunks = self.rows.chunks();
                while self.chunk.0 < chunks.len() && self.chunk.1 >= chunks[self.chunk.0].len() {
                    self.chunk = (self.chunk.0 + 1, 0);
                }
                let (c, k) = self.chunk;
                if c >= chunks.len() {
                    return None;
                }
                self.chunk.1 += 1;
                Some((c, k))
            }
        }
    }
}

/// Row `k` of chunk `c` of `rows` (`c` usize::MAX: row `k` of all): its chunk, and its place there.
fn shared_place(rows: &crate::catalog::system::SysRows, c: usize, k: usize) -> (&crate::catalog::system::RowChunk, usize) {
    if c == usize::MAX { rows.locate(k) } else { (&rows.chunks()[c], k) }
}

impl Node for SharedRowsNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let filter = self.filter.clone();
        while let Some((c, k)) = self.advance() {
            if let Some(f) = &filter {
                ctx.check()?;
                if !self.passes(f, c, k, ctx)? {
                    continue;
                }
            }
            let (chunk, i) = shared_place(&self.rows, c, k);
            return Ok(Some(chunk.project(i, self.need.as_deref())));
        }
        Ok(None)
    }

    fn count_rest(&mut self, ctx: &ExecCtx) -> Result<Option<u64>> {
        let mut n = 0;
        let Some(f) = self.filter.clone() else {
            // (Nothing to evaluate: what is left.)
            n = match &self.picked {
                Some(ix) => ix.len().saturating_sub(self.i),
                None => {
                    let chunks = self.rows.chunks();
                    (chunks.iter().skip(self.chunk.0).map(|c| c.len()).sum::<usize>()).saturating_sub(self.chunk.1)
                }
            } as u64;
            self.picked = Some(Vec::new());
            self.i = 0;
            return Ok(Some(n));
        };
        while let Some((c, k)) = self.advance() {
            ctx.check()?;
            if self.passes(&f, c, k, ctx)? {
                n += 1;
            }
        }
        Ok(Some(n))
    }

    fn restrict_keys(&mut self, col: usize, keys: &[u32], _ctx: &ExecCtx) -> Result<()> {
        // (Only when the filter can't raise anything or call anything for the rows left out:
        // a Seq Scan's filter runs on every row. The rows already read stay read: a hash join
        // that read its first outer row before building, as ExecHashJoin does when the outer
        // side starts cheaper, restricts the rest.)
        if !self.filter.as_ref().is_none_or(|f| quiet_filter(f)) {
            return Ok(());
        }
        // The rows not read yet, by their number in row order.
        let rest: Option<&[u32]> = self.picked.as_ref().map(|p| &p[self.i.min(p.len())..]);
        let next = match rest {
            Some(_) => 0,
            None => {
                let chunks = self.rows.chunks();
                chunks.iter().take(self.chunk.0).map(|c| c.len()).sum::<usize>() + self.chunk.1
            }
        };
        let left = rest.map_or_else(|| self.rows.len().saturating_sub(next), |r| r.len());
        // (Past a quarter of the rows, reading them all costs about as much.)
        if keys.len().saturating_mul(4) > left {
            return Ok(());
        }
        let same = |x: &Value| matches!(x, Value::Oid(_));
        let mut all: Vec<u32> = Vec::new();
        for k in keys {
            match self.rows.lookup(col, &Value::Oid(*k), &same) {
                Some(ix) => all.extend(ix),
                None => return Ok(()),
            }
        }
        all.sort_unstable();
        all.dedup();
        match rest {
            Some(r) => {
                let had: std::collections::HashSet<u32> = r.iter().copied().collect();
                all.retain(|i| had.contains(i));
            }
            None => all.retain(|&i| i as usize >= next),
        }
        self.picked = Some(all);
        self.i = 0;
        Ok(())
    }
}

/// `sys_shared_scan`'s node for a catalog whose rows no statement has made yet: its shared
/// rows are taken (generated if no statement has yet) only when a row is asked for. Without a
/// filter, `count(*)` counts the relation maps' rows (`system::row_count`); a hash join above
/// that restricts pg_class to some relations or schemas first (`restrict_keys`: psql's `\dt`
/// joins pg_namespace) gets only those relations' rows made (`system::class_rows_where`).
struct LazyRowsNode {
    table: crate::catalog::system::SysTable,
    catalog: Arc<crate::catalog::Catalog>,
    /// A filter proven quiet before generation was deferred (`quiet_filter`).
    filter: Option<Expr>,
    need: Option<Rc<[bool]>>,
    rows: Option<SharedRowsNode>,
    /// pg_class's first row, made alone before its rows were (`peek`): its oid, read already.
    peeked: Option<u32>,
}

impl LazyRowsNode {
    fn rows(&mut self, ctx: &ExecCtx) -> Result<&mut SharedRowsNode> {
        if self.rows.is_none() {
            let held = (!Arc::ptr_eq(&self.catalog, &ctx.catalog()))
                .then(|| ctx.reading_catalog(self.catalog.clone()));
            let generation = held.as_ref().unwrap_or(ctx);
            let rows = crate::catalog::system::rows_shared(self.table, generation)?;
            let mut picked = match &self.filter {
                Some(f) => equality_picked(f, &rows, generation)?,
                None => None,
            };
            // (Past the row `peek` read: the rows up to it were checked then.)
            let mut start = (0, 0);
            if let Some(o) = self.peeked
                && let Some(ix) = rows.lookup(0, &Value::Oid(o), &|x| matches!(x, Value::Oid(_)))
                && let Some(&n) = ix.first()
            {
                match &mut picked {
                    Some(p) => p.retain(|&i| i > n),
                    None => {
                        let mut at = n as usize + 1;
                        let chunks = rows.chunks();
                        while start.0 < chunks.len() && at >= chunks[start.0].len() {
                            at -= chunks[start.0].len();
                            start.0 += 1;
                        }
                        start.1 = at;
                    }
                }
            }
            let mut node = SharedRowsNode::new(rows, picked, self.filter.as_ref(), self.need.clone());
            node.chunk = start;
            self.rows = Some(node);
        }
        Ok(self.rows.as_mut().unwrap())
    }

    /// pg_class's first row that passes the filter among Postgres's own relations' (which
    /// lead its rows), made alone: a hash join reads its outer side's first row before it
    /// builds (ExecHashJoin, when the outer side starts cheaper), and making every row for it
    /// came before the join's keys could restrict them (`restrict_keys`: psql's `\dt`, whose
    /// first run after a start made pg_class's 40,000 rows at 10,000 tables for 1,000).
    fn peek(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        use crate::catalog::system::SysTable;
        if self.table != SysTable::PgClass || self.peeked.is_some() || !self.catalog.rel_oid_edits.is_empty() {
            return Ok(None);
        }
        let held = (!Arc::ptr_eq(&self.catalog, &ctx.catalog()))
            .then(|| ctx.reading_catalog(self.catalog.clone()));
        let generation = held.as_ref().unwrap_or(ctx);
        let mut at = 0;
        while let Some(row) = crate::catalog::system::class_builtin_row(generation, at)? {
            at += 1;
            let Some(row) = row else { continue };
            if self.filter.as_ref().map_or(Ok(true), |f| eval_bool(f, &row, generation))? {
                let Value::Oid(o) = row[0] else { return Ok(None) };
                self.peeked = Some(o);
                return Ok(Some(row));
            }
        }
        Ok(None)
    }
}

impl Node for LazyRowsNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.rows.is_none()
            && self.peeked.is_none()
            && let Some(r) = self.peek(ctx)?
        {
            return Ok(Some(r));
        }
        self.rows(ctx)?.next(ctx)
    }

    fn count_rest(&mut self, ctx: &ExecCtx) -> Result<Option<u64>> {
        match &mut self.rows {
            Some(r) => r.count_rest(ctx),
            None if self.filter.is_none() && self.peeked.is_none() => {
                let held = (!Arc::ptr_eq(&self.catalog, &ctx.catalog()))
                    .then(|| ctx.reading_catalog(self.catalog.clone()));
                let n = crate::catalog::system::row_count(self.table, held.as_ref().unwrap_or(ctx));
                // (Nothing is left once counted.)
                let none = Arc::new(crate::catalog::system::SysRows::new(Vec::new()));
                self.rows = Some(SharedRowsNode::new(none, None, None, None));
                Ok(n.map(|n| n as u64))
            }
            None => self.rows(ctx)?.count_rest(ctx),
        }
    }

    fn restrict_keys(&mut self, col: usize, keys: &[u32], ctx: &ExecCtx) -> Result<()> {
        use crate::catalog::system::SysTable;
        let held = (!Arc::ptr_eq(&self.catalog, &ctx.catalog()))
            .then(|| ctx.reading_catalog(self.catalog.clone()));
        let generation = held.as_ref().unwrap_or(ctx);
        let quiet = self.filter.as_ref().is_none_or(quiet_filter);
        let subset = match (self.table, col) {
            _ if self.rows.is_some() || !quiet => None,
            (SysTable::PgClass, 0 | 2) => {
                let mut w = match &self.filter {
                    Some(f) => class_where(f, generation)?,
                    None => Default::default(),
                };
                let slot = if col == 0 { &mut w.oids } else { &mut w.schemas };
                let mut keys = keys.to_vec();
                if let Some(had) = slot.take() {
                    keys.retain(|k| had.contains(k));
                }
                *slot = Some(keys);
                crate::catalog::system::class_rows_where(generation, &w)?
            }
            (SysTable::PgAttribute, 0) => crate::catalog::system::attribute_rows_of(generation, keys)?,
            _ => None,
        };
        if let Some(mut rows) = subset {
            // (`peek`'s row was read already.)
            if let Some(o) = self.peeked {
                rows.retain(|r| r[0] != Value::Oid(o));
            }
            let rows = Arc::new(crate::catalog::system::SysRows::new(rows));
            self.rows = Some(SharedRowsNode::new(rows, None, self.filter.as_ref(), self.need.clone()));
            return Ok(());
        }
        self.rows(ctx)?.restrict_keys(col, keys, ctx)
    }
}

/// The rows of `rows` a filter's first conjunct's equality picks through a hash on its column
/// (`sys_equality`), with the rows NULL there, in order (None: all of them): for the others the
/// conjunction is false before anything else in it is evaluated.
fn equality_picked(f: &Expr, rows: &crate::catalog::system::SysRows, ctx: &ExecCtx) -> Result<Option<Vec<u32>>> {
    Ok(match sys_equality(f, rows, true, ctx)? {
        Some((k, ix)) => {
            let nulls = rows.nulls(k);
            let mut all: Vec<u32> = ix.unwrap_or_default();
            if !nulls.is_empty() {
                all.extend(nulls.iter().copied());
                all.sort_unstable();
            }
            Some(all)
        }
        None => None,
    })
}

/// What a pg_class filter's conjuncts fix of `oid`, `relnamespace` and `relkind` (`= v`, `=
/// ANY (v)`, `IN (...)` with values that read no column; `system::class_rows_where`): only
/// conjuncts after conjuncts that can't raise or show anything (`quiet_filter`), so the rows
/// left out are rows the filter is false for, with nothing else having shown.
fn class_where(f: &Expr, ctx: &ExecCtx) -> Result<crate::catalog::system::ClassWhere> {
    fn split<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
        match e {
            Expr::And(items) => items.iter().for_each(|i| split(i, out)),
            e => out.push(e),
        }
    }
    let mut conj = Vec::new();
    split(f, &mut conj);
    let mut w = crate::catalog::system::ClassWhere::default();
    for c in conj {
        let Some((col, vals)) = class_conjunct(c, ctx)? else {
            if quiet_filter(c) {
                continue;
            }
            break;
        };
        let oids = || vals.iter().filter_map(|v| if let Value::Oid(o) = v { Some(*o) } else { None }).collect::<Vec<u32>>();
        let both = |had: Option<Vec<u32>>, new: Vec<u32>| match had {
            Some(h) => new.into_iter().filter(|x| h.contains(x)).collect(),
            None => new,
        };
        match col {
            0 => w.oids = Some(both(w.oids.take(), oids())),
            2 => w.schemas = Some(both(w.schemas.take(), oids())),
            _ => {
                let kinds: Vec<u8> = vals.iter().filter_map(|v| if let Value::Char(k) = v { Some(*k) } else { None }).collect();
                w.kinds = Some(match w.kinds.take() {
                    Some(h) => kinds.into_iter().filter(|x| h.contains(x)).collect(),
                    None => kinds,
                });
            }
        }
    }
    Ok(w)
}

/// A conjunct comparing pg_class's `oid` (0), `relnamespace` (2) or `relkind` (17) with
/// values (`class_where`): the column and the values (oids, "char"s). None: not one, or a
/// value that can't be computed here.
fn class_conjunct(c: &Expr, ctx: &ExecCtx) -> Result<Option<(usize, Vec<Value>)>> {
    let col = |e: &Expr| match e {
        Expr::Col(k, _) if matches!(*k, 0 | 2 | 17) => Some(*k),
        _ => None,
    };
    let fixed = |e: &Expr| {
        let mut sub = false;
        e.walk(&mut |x| sub |= matches!(x, Expr::Subquery(_)));
        !sub && e.columns().is_empty() && !e.is_volatile()
    };
    let eq = |d: &crate::sql::func::FuncDef| d.name == "=" && d.oid < crate::catalog::FIRST_USER_OID;
    // (A value that fails to compute is left to the filter: it raises the error only for the
    // rows it reaches.)
    let value = |e: &Expr| crate::sql::expr::eval(e, &[], ctx).ok();
    let typed = |k: usize, v: &Value| match v {
        Value::Oid(_) => k != 17,
        Value::Char(_) => k == 17,
        _ => v.is_null(),
    };
    let (k, vals) = match c {
        Expr::Call(d, args, _) if args.len() == 2 && eq(d) => {
            let (k, v) = match (col(&args[0]), col(&args[1])) {
                (Some(k), _) if fixed(&args[1]) => (k, &args[1]),
                (_, Some(k)) if fixed(&args[0]) => (k, &args[0]),
                _ => return Ok(None),
            };
            let Some(v) = value(v) else { return Ok(None) };
            (k, vec![v])
        }
        Expr::ArrayOp { left, right, op, all: false } if eq(op) && fixed(right) => {
            let Some(k) = col(left) else { return Ok(None) };
            match value(right) {
                Some(Value::Array(a)) => (k, a.items.to_vec()),
                Some(Value::Null) => (k, Vec::new()),
                _ => return Ok(None),
            }
        }
        Expr::InList(x, items, false) if items.iter().all(|(e, d)| eq(d) && fixed(e)) => {
            let Some(k) = col(x) else { return Ok(None) };
            let mut vals = Vec::with_capacity(items.len());
            for (e, _) in items {
                let Some(v) = value(e) else { return Ok(None) };
                vals.push(v);
            }
            (k, vals)
        }
        _ => return Ok(None),
    };
    Ok(vals.iter().all(|v| typed(k, v)).then_some((k, vals)))
}

/// Whether evaluating `e` on a row can't raise an error, a notice or any other effect:
/// columns and constants compared by built-in operators, with AND / OR / NOT and IS [NOT]
/// NULL.
fn quiet_filter(e: &Expr) -> bool {
    match e {
        Expr::Col(..) | Expr::Const(..) => true,
        Expr::And(v) | Expr::Or(v) => v.iter().all(quiet_filter),
        Expr::Not(x) | Expr::IsNull(x, _) => quiet_filter(x),
        Expr::Call(d, args, _) => {
            d.oid < crate::catalog::FIRST_USER_OID
                && matches!(d.name, "=" | "<>" | "<" | "<=" | ">" | ">=")
                && args.iter().all(|a| matches!(a, Expr::Col(..) | Expr::Const(..)))
        }
        // (`relkind IN ('r', 'p')`, `contype = ANY ('{p,u}')`.)
        Expr::ArrayOp { left, right, op, .. } => {
            op.oid < crate::catalog::FIRST_USER_OID
                && matches!(op.name, "=" | "<>")
                && matches!(**left, Expr::Col(..) | Expr::Const(..))
                && matches!(**right, Expr::Const(..))
        }
        Expr::InList(x, items, _) => {
            matches!(**x, Expr::Col(..) | Expr::Const(..))
                && (items.iter()).all(|(e, d)| {
                    d.oid < crate::catalog::FIRST_USER_OID && matches!(d.name, "=" | "<>") && matches!(e, Expr::Const(..))
                })
        }
        _ => false,
    }
}

/// A system view scan where some rows' columns are errors (`system::deferred_errors`): as
/// Postgres computes a view column only for the rows it returns and when the query reads it,
/// an error is raised when its row passes the filter and the column is read (or when the
/// filter reads it).
struct SysScanNode {
    rows: std::iter::Enumerate<std::vec::IntoIter<Row>>,
    /// (row, column, error).
    deferred: Vec<(usize, usize, Error)>,
    /// The columns the statement reads (attnums).
    read: std::collections::BTreeSet<i16>,
    in_filter: std::collections::BTreeSet<usize>,
    filter: Option<Expr>,
}

impl Node for SysScanNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        for (i, r) in self.rows.by_ref() {
            ctx.check()?;
            let errs = self.deferred.iter().filter(|d| d.0 == i);
            if let Some(d) = errs.clone().find(|d| self.in_filter.contains(&d.1)) {
                return Err(d.2.clone());
            }
            if let Some(f) = &self.filter
                && !eval_bool(f, &r, ctx)?
            {
                continue;
            }
            if let Some(d) = errs
                .clone()
                .find(|d| self.read.contains(&(d.1 as i16 + 1)))
            {
                return Err(d.2.clone());
            }
            return Ok(Some(r));
        }
        Ok(None)
    }
}

pub struct FilterNode {
    pub input: BoxNode,
    pub pred: Expr,
}

impl Node for FilterNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        while let Some(r) = self.input.next(ctx)? {
            ctx.check()?;
            if eval_bool(&self.pred, &r, ctx)? {
                return Ok(Some(r));
            }
        }
        Ok(None)
    }

    fn read_whole_for(&mut self, _agg: Option<&super::agg::AggNode>, ctx: &ExecCtx) {
        self.input.read_whole(ctx);
    }
}

struct ProjectNode {
    input: BoxNode,
    exprs: Vec<Expr>,
    /// The expressions a parallel scan below computes in its workers (`compute_in_workers`,
    /// tried at the first row): the scan row's length without them, and each expression's
    /// place among them. None: all evaluated here.
    computed: Option<(usize, Vec<Option<usize>>)>,
    tried: bool,
    /// A bounded sort above's wish (`topk_below`), for the scan when the key is computed there.
    topk: Option<super::TopWish>,
    /// Per expression, the input column it is when no other expression reads that column:
    /// moved out of the input row rather than copied (`NOT_MOVED`: evaluated). None: every
    /// expression is evaluated and no cast can run in place (decided at the first row).
    moves: Option<Box<[u32]>>,
    /// Columns and NULLs, or casts of columns in their original positions.
    inplace: Option<Box<InPlace>>,
    /// The input runs a pipeline for an aggregation above (`pipeline_projected`): its
    /// parts pass through, its rows are projected.
    piped: bool,
    /// The input makes its rows of the columns moved, as projected (`Node::project_columns`):
    /// they pass through.
    passed: bool,
    /// Its plan's expressions, when the input makes its rows of the columns they read alone
    /// (`Node::project_columns`) and `exprs` are those over such rows (`compute_below`).
    plain: Option<Vec<Expr>>,
    /// Every row is read (`Node::whole_in_order`): a sequential scan below is asked for its
    /// rows made of the columns read, from its chunks (`compute_below`).
    whole: bool,
    /// The scan's rows a batch at a call (`Node::next_run`) once it reads its chunks so, in
    /// reverse: taken from the end.
    run: Option<Vec<Row>>,
    /// The arithmetic among `exprs` as kernels (`arith_kernels`), made at the first row.
    kernels: Option<Box<[Option<super::kernel::K>]>>,
    /// Its rows go up as they are stored (`Node::stored_rows`): the input's stored rows'
    /// columns picked, no row made here.
    stored: Option<Box<StoredPick>>,
}

/// A projection that only moves columns, over an input that hands its rows on as they are
/// stored: the input column each output is (`storedrow::PICK_NULL`: a NULL), the highest of
/// them, and `storedrow::pick`'s scratch.
struct StoredPick {
    cols: Box<[u32]>,
    last: usize,
    starts: Vec<u32>,
}

impl StoredPick {
    /// Of a projection's expressions: each a column of the input or a NULL constant (an
    /// output nothing above reads), one column at least. None: anything else.
    fn of(exprs: &[Expr]) -> Option<StoredPick> {
        let cols = exprs
            .iter()
            .map(|e| match e {
                Expr::Col(c, _) => u32::try_from(*c).ok().filter(|&c| c != super::storedrow::PICK_NULL),
                Expr::Const(Value::Null, _) => Some(super::storedrow::PICK_NULL),
                _ => None,
            })
            .collect::<Option<Box<[u32]>>>()?;
        let last = cols.iter().filter(|&&c| c != super::storedrow::PICK_NULL).max().copied()? as usize;
        Some(StoredPick { cols, last, starts: Vec::new() })
    }
}

/// Before `input`'s first row, for a reader of all its rows in their order (a sort, an
/// aggregation that reads its input whole): a sequential scan reads its chunks on this
/// thread (`Computed::whole`), and a projection over one asks it for the columns it reads.
pub(super) fn read_in_chunks(input: &mut BoxNode, ctx: &ExecCtx) -> Result<()> {
    input.whole_in_order(ctx);
    input.compute_in_workers(super::Computed { whole: true, ..Default::default() }, ctx)?;
    Ok(())
}

const NOT_MOVED: u32 = u32::MAX;

/// A projection over projections that only move columns (plain columns and constants: the
/// joins' reorderings of their columns), as one projection of the lowest one's input: the
/// same values, one row made where each level made one, and an aggregation above reads the
/// rows below through it (`pipeline_projected`: aggregated in a parallel scan's workers).
/// Not under EXPLAIN ANALYZE, which runs the plan as planned.
fn merge_moves<'p>(mut input: &'p Arc<Plan>, exprs: &[Expr], ctx: &ExecCtx) -> (&'p Arc<Plan>, Vec<Expr>) {
    let mut exprs = exprs.to_vec();
    if ctx.instrumented() {
        return (input, exprs);
    }
    // (Expressions reading the row other than through its columns aren't put through.)
    let plain = |e: &Expr| {
        let mut ok = true;
        e.walk(&mut |x| {
            if matches!(
                x,
                Expr::Subquery(..)
                    | Expr::Agg(..)
                    | Expr::Window(..)
                    | Expr::Grouping(..)
                    | Expr::Srf(..)
                    | Expr::Assign { .. }
                    | Expr::Xml(..)
                    | Expr::RowCompare(..)
                    | Expr::CaseTest(..)
            ) {
                ok = false;
            }
        });
        ok
    };
    if !exprs.iter().all(plain) {
        return (input, exprs);
    }
    // INSERT SELECT can add a projection just to give unknown literals
    // their target types. Apply those replacements to the generated row
    // itself. Every other expression must still run once, in its position.
    let assigns_literals = |outputs: &[Expr], generated: &[Expr]| {
        generated.len() == outputs.len()
            && outputs.iter().zip(generated).enumerate().all(|(i, (out, src))| match out {
                Expr::Col(j, _) => *j == i && plain(src),
                Expr::Const(..) => matches!(src, Expr::Const(..)),
                _ => false,
            })
    };
    while let Plan::Project { input: below, exprs: moves } = &**input
        && (moves.iter().all(|e| matches!(e, Expr::Col(..) | Expr::Const(..)))
            || matches!(&**below, Plan::FunctionScan { .. }) && assigns_literals(&exprs, moves))
        && let Some(merged) = exprs.iter().map(|e| super::agg::through_projection(e, moves)).collect::<Option<Vec<_>>>()
    {
        exprs = merged;
        input = below;
    }
    (input, exprs)
}

/// A piped projection's next item: a part as it comes, a row projected.
#[inline(never)]
fn projected_item(p: &mut ProjectNode, ctx: &ExecCtx) -> Result<Option<super::pipe::Item>> {
    use super::pipe::Item;
    Ok(match p.input.next_item(ctx)? {
        None => None,
        Some(Item::Part(x)) => Some(Item::Part(x)),
        Some(Item::Row(r, l)) => Some(Item::Row(
            match (&p.moves, &p.inplace) {
                (Some(m), None) => project_moving(&p.exprs, m, p.kernels.as_deref(), r, ctx)?,
                (Some(m), Some(ip)) => project_inplace(&p.exprs, m, ip, p.kernels.as_deref(), r, ctx)?,
                (None, _) => eval_all(&p.exprs, &r, ctx)?,
            },
            l,
        )),
    })
}

/// The arithmetic among `exprs` as kernels (`kernel::K::Int`, `K::Num`: integer + − × / % and
/// numeric + − × computed as numbers, numeric division by its pure call or
/// as a scaled integer for a constant power of ten, date offsets and text
/// concatenated with integers),
/// for a node that evaluates its expressions a row at a
/// time (a projection's outputs, a grouping's keys, a sort's keys that aren't columns);
/// None: there is none. `eval` of `a % 1000` made a value of each operand, checked the
/// call's strictness and called the function through its definition, about 600
/// instructions; the kernel reads the column's number and makes the result.
pub(super) fn arith_kernels<'a>(exprs: impl Iterator<Item = &'a Expr>) -> Option<Box<[Option<super::kernel::K>]>> {
    use super::kernel::K;
    let arithmetic = |k: &K| matches!(k, K::Int { .. } | K::Num { .. } | K::Call { ret: crate::types::DataType::Numeric(_), .. });
    let ks: Box<[Option<K>]> = exprs
        .map(|e| match e {
            Expr::Call(def, args, ret @ (crate::types::DataType::Date | crate::types::DataType::Text))
                if def.strict && !def.spread && def.coll.is_none() && let [x, y] = args.as_slice() =>
            {
                let f = crate::sql::func::ops::projection_op(def.imp, &x.ty(), &y.ty(), ret)?;
                Some(K::Call {
                    f, args: Box::new([super::kernel::compile(x)?, super::kernel::compile(y)?]),
                    strict: true, ret: ret.clone(),
                })
            }
            Expr::Call(..) => super::kernel::scaled_integer(e).or_else(|| super::kernel::compile(e).filter(arithmetic)),
            // An assignment cast around an arithmetic result, e.g. INSERT ... SELECT.
            Expr::Cast(a, ..) if matches!(a.as_ref(), Expr::Call(..)) => super::kernel::compile(e)
                .filter(|k| matches!(k, K::Cast(a, ..) if arithmetic(a))),
            _ => None,
        })
        .collect();
    ks.iter().any(Option::is_some).then_some(ks)
}

/// `eval` of `e` over `row`: by its kernel `k` (`arith_kernels`) where it has one and the
/// kernel computes the value (it leaves a zero divisor, an overflow and whatever else isn't
/// plain numbers to `eval`, which reports it).
#[inline]
pub(super) fn eval_with(k: Option<&super::kernel::K>, e: &Expr, row: &[Value], ctx: &ExecCtx) -> Result<Value> {
    if let Some(k) = k
        && let Some(v) = k.run(row)
    {
        return Ok(v);
    }
    eval(e, row, ctx)
}

/// `ProjectNode::moves` of `exprs`: None when no column can move.
#[inline(never)]
fn project_moves(exprs: &[Expr]) -> Option<Box<[u32]>> {
    let mut reads: Vec<u32> = Vec::new();
    for e in exprs {
        for (i, r) in super::need::of([e])?.into_iter().enumerate() {
            if r {
                if reads.len() <= i {
                    reads.resize(i + 1, 0);
                }
                reads[i] += 1;
            }
        }
    }
    let moves: Box<[u32]> = exprs
        .iter()
        .map(|e| match e {
            Expr::Col(i, _) if reads.get(*i) == Some(&1) => *i as u32,
            _ => NOT_MOVED,
        })
        .collect();
    moves.iter().any(|&m| m != NOT_MOVED).then_some(moves)
}

/// The projection of `r` with `moves`: the evaluated expressions first, in order (they read
/// the row whole), then the moved columns taken out of it. `moves` are `project_moves`':
/// a column moves only when one output reads it, so no two outputs move the same one.
#[inline(never)]
fn project_moving(exprs: &[Expr], moves: &[u32], kernels: Option<&[Option<super::kernel::K>]>, mut r: Row, ctx: &ExecCtx) -> Result<Row> {
    debug_assert!(moves.iter().enumerate().all(|(i, &m)| m == NOT_MOVED || !moves[..i].contains(&m)), "a column moved twice");
    // Bound retained slot storage when a narrow result comes from a wide input.
    if r.capacity() <= moves.len().saturating_mul(3) && moves.iter().all(|&m| m != NOT_MOVED && (m as usize) < r.len()) {
        // Every output a column of the row, in any order (a window function's result between
        // two columns: `id, r, k` over `id, k, …, r`, a new row each time before, 400 to 480
        // instructions): each put in its place by a swap (`permute`), the unselected values
        // dropped.
        permute(&mut r, moves);
        return Ok(r);
    }
    let mut out = Vec::with_capacity(exprs.len());
    for (i, (e, &m)) in exprs.iter().zip(moves).enumerate() {
        out.push(match e {
            // (An output nothing reads, `open_node`'s NULL: no call to `eval`.)
            Expr::Const(Value::Null, _) => Value::Null,
            _ if m == NOT_MOVED || m as usize >= r.len() => eval_with(kernels.and_then(|k| k[i].as_ref()), e, &r, ctx)?,
            _ => Value::Null,
        });
    }
    for (o, &m) in out.iter_mut().zip(moves) {
        if m != NOT_MOVED && (m as usize) < r.len() {
            *o = std::mem::replace(&mut r[m as usize], Value::Null);
        }
    }
    Ok(out)
}

/// `r`'s columns at `from` put in its first places, in order, by swaps, the rest dropped: a
/// permutation applied cycle by cycle. An output's column already swapped away by an earlier
/// output (`k < i`) went to where that output's column was: followed until it is at or after
/// `i`, which it is after as many steps as outputs before it at most (`from` are distinct
/// columns of `r`). Truncation drops every unselected value.
#[inline(always)]
fn permute(r: &mut Row, from: &[u32]) {
    for i in 0..from.len() {
        let mut k = from[i] as usize;
        while k < i {
            k = from[k] as usize;
        }
        r.swap(i, k);
    }
    r.truncate(from.len());
}

enum InPlace {
    /// `moves` with a spare column for each NULL, set to NULL after the permutation.
    Nulls { perm: Box<[u32]>, nulls: Box<[u32]> },
    /// INSERT SELECT's assignment projection, for example. Each output reads
    /// only its own slot. Store the positions to cast in evaluation order.
    Casts(Box<[usize]>),
}

impl InPlace {
    fn of(exprs: &[Expr], moves: Option<&[u32]>) -> Option<Box<InPlace>> {
        if exprs.iter().any(|e| matches!(e, Expr::Cast(..))) {
            let mut casts = Vec::new();
            for (i, e) in exprs.iter().enumerate() {
                match e {
                    Expr::Col(c, _) if *c == i => {}
                    Expr::Cast(a, ..) if matches!(**a, Expr::Col(c, _) if c == i) => casts.push(i),
                    _ => return None,
                }
            }
            return Some(Box::new(InPlace::Casts(casts.into_boxed_slice())));
        }
        let moves = moves?;
        let nulls: Box<[u32]> = (0..moves.len() as u32).filter(|&i| moves[i as usize] == NOT_MOVED).collect();
        if nulls.is_empty() || !nulls.iter().all(|&i| matches!(exprs[i as usize], Expr::Const(Value::Null, _))) {
            return None;
        }
        let mut spare = (0u32..).filter(|c| !moves.contains(c));
        let perm = moves.iter().map(|&m| if m == NOT_MOVED { spare.next().unwrap() } else { m }).collect();
        Some(Box::new(InPlace::Nulls { perm, nulls }))
    }
}

/// Reuse the input when it has every required column and its storage isn't
/// much wider than the result. Otherwise evaluate against the original row.
#[inline(never)]
fn project_inplace(exprs: &[Expr], moves: &[u32], ip: &InPlace, kernels: Option<&[Option<super::kernel::K>]>, mut r: Row, ctx: &ExecCtx) -> Result<Row> {
    if r.capacity() <= exprs.len().saturating_mul(3) {
        match ip {
            InPlace::Casts(casts) if r.len() >= exprs.len() => {
                for &i in casts {
                    let Expr::Cast(_, from, to, explicit) = &exprs[i] else { unreachable!() };
                    let v = std::mem::replace(&mut r[i], Value::Null);
                    if !v.is_null() {
                        r[i] = crate::stack::guard(|| crate::types::cast::cast_value(v, from, to, ctx.fmt(), *explicit))
                            .map_err(|e| ctx.cast_error(e, from, to))?;
                    }
                }
                r.truncate(exprs.len());
                return Ok(r);
            }
            InPlace::Nulls { perm, nulls } if perm.iter().all(|&m| (m as usize) < r.len()) => {
                permute(&mut r, perm);
                for &i in nulls {
                    r[i as usize] = Value::Null;
                }
                return Ok(r);
            }
            _ => {}
        }
    }
    project_moving(exprs, moves, kernels, r, ctx)
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use crate::session::state::{SessionState, SingleCluster};
    use crate::storage::{Store, StoreOptions};
    use crate::txn::{Database, Isolation};
    use crate::types::DataType;

    fn with_ctx(f: impl FnOnce(&ExecCtx)) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions {
            sync: false,
            memtable_bytes: 2 << 20,
            cache: crate::storage::cache::BlockCache::new(4 << 20),
            ..StoreOptions::default()
        }).unwrap();
        let db = Database::open("projection", 16384, store, "postgres").unwrap();
        let cluster = Arc::new(SingleCluster {
            name: "projection".into(), started: 0, locale: Default::default(), conf: Default::default(),
        });
        let sess = SessionState::new(db.clone(), cluster, "postgres", 4242);
        let txn = RefCell::new(db.begin(Isolation::ReadCommitted, false, Arc::default()));
        f(&ExecCtx::new(&txn, &sess, &[], 0, 0));
    }

    fn col(i: usize) -> Expr { Expr::Col(i, DataType::Text) }

    #[test]
    fn integer_projections_match_expression_evaluation() {
        use DataType as T;
        with_ctx(|ctx| {
            let call = |op, l, r| {
                let f = crate::sql::func::resolve_binop(op, &l, &r).unwrap();
                Expr::Call(f.def, vec![Expr::Col(0, l), Expr::Col(1, r)], f.ret)
            };
            let check = |e: Expr, row: Row| {
                let ks = arith_kernels([&e].into_iter()).unwrap();
                let k = ks[0].as_ref().unwrap();
                match eval(&e, &row, ctx) {
                    Ok(v) => assert_eq!(k.run(&row), Some(v)),
                    Err(err) => {
                        assert!(k.run(&row).is_none());
                        let got = eval_with(Some(k), &e, &row, ctx).unwrap_err();
                        assert_eq!((got.code, &got.message), (err.code, &err.message));
                    }
                }
            };
            for (ty, v) in [(T::Int2, Value::Int2(-7)), (T::Int4, Value::Int4(0)), (T::Int8, Value::Int8(i64::MIN)), (T::Int8, Value::Null)] {
                check(call("||", T::Text, ty.clone()), vec![Value::text("é "), v.clone()]);
                check(call("||", ty, T::Text), vec![v, Value::text(" 日")]);
            }
            for d in [Value::Null, Value::Date(0), Value::Date(i32::MIN), Value::Date(i32::MAX)] {
                for n in [Value::Null, Value::Int4(12), Value::Int4(i32::MIN), Value::Int4(i32::MAX)] {
                    check(call("+", T::Date, T::Int4), vec![d.clone(), n.clone()]);
                    check(call("-", T::Date, T::Int4), vec![d.clone(), n.clone()]);
                    check(call("+", T::Int4, T::Date), vec![n, d.clone()]);
                }
            }
            // A date's text depends on DateStyle.
            assert!(arith_kernels([&call("||", T::Text, T::Date)].into_iter()).is_none());
        });
    }

    #[test]
    fn cast_projection_reuses_slots_and_keeps_error_order() {
        with_ctx(|ctx| {
            let cast = |i, ty, explicit| Expr::Cast(Box::new(col(i)), DataType::Text, ty, explicit);
            let check = |exprs: Vec<Expr>, row: Row, reuse| {
                let want = eval_all(&exprs, &row, ctx);
                let ptr = row.as_ptr();
                let mut p = ProjectNode {
                    input: Box::new(VecNode::new(vec![row])), exprs, moves: None, inplace: None,
                    computed: None, tried: false, topk: None, piped: false, passed: false,
                    plain: None, whole: false, run: None, kernels: None, stored: None,
                };
                match (p.next(ctx), want) {
                    (Ok(Some(got)), Ok(values)) => {
                        assert_eq!(got, values);
                        assert_eq!(got.as_ptr() == ptr, reuse);
                    }
                    (Err(got), Err(e)) => assert_eq!((got.code, &got.message), (e.code, &e.message)),
                    _ => panic!("cast projection differs from evaluation"),
                }
            };
            let row = || vec![Value::text("123"), Value::Null, Value::text("keep"), Value::text("discard")];
            let int = cast(0, DataType::Int4, true);
            let short = cast(1, DataType::Varchar(5), false);
            check(vec![int.clone(), short.clone(), col(2)], row(), true);
            check(vec![cast(0, DataType::Varchar(5), true), short.clone()], row(), true);
            check(vec![int.clone(), col(0)], row(), false);
            check(vec![short.clone(), int.clone()], row(), false);
            let mut wide = row();
            wide.resize(32, Value::Null);
            check(vec![int.clone(), short.clone()], wide, false);
            check(vec![int.clone(), short.clone()], vec![Value::text("123")], false);
            // Both casts fail. The integer input error comes before the length error.
            check(vec![int, short], vec![Value::text("bad"), Value::text("long")], false);
        });
    }

    #[test]
    fn ordered_subsets_reuse_input_and_drop_unselected_values() {
        with_ctx(|ctx| {
            // Every ordered subset, including empty/identity/non-prefix subsets.
            for mask in 0..16 {
                let values = [Value::Null, Value::text("one"), Value::text("two"), Value::Int4(3)];
                let moves: Vec<u32> = (0..4).filter(|i| mask & (1 << i) != 0).collect();
                let exprs: Vec<_> = moves.iter().map(|&i| col(i as usize)).collect();
                let want: Vec<_> = moves.iter().map(|&i| values[i as usize].clone()).collect();
                let row = Vec::from(values);
                let (ptr, cap) = (row.as_ptr(), row.capacity());
                let out = project_moving(&exprs, &moves, None, row, ctx).unwrap();
                assert_eq!(out, want);
                if cap <= moves.len().saturating_mul(3) {
                    assert_eq!((out.as_ptr(), out.capacity()), (ptr, cap));
                } else {
                    assert_eq!(out.capacity(), moves.len());
                }
            }
            let keep: Arc<str> = "keep".into();
            let discard: Arc<str> = "discard".into();
            let (kept, discarded) = (Arc::downgrade(&keep), Arc::downgrade(&discard));
            let mut row = vec![Value::Text(discard), Value::Null, Value::Text(keep)];
            row.resize(128, Value::Null);
            let out = project_moving(&[col(1), col(2)], &[1, 2], None, row, ctx).unwrap();
            assert_eq!(out, vec![Value::Null, Value::text("keep")]);
            assert_eq!(out.capacity(), 2, "wide input storage is not retained");
            assert!(discarded.upgrade().is_none(), "unselected values dropped before returning");
            assert_eq!(kept.strong_count(), 1, "selected value moved without cloning");
            drop(out);
            assert!(kept.upgrade().is_none());
        });
    }

    /// Distinct columns in any order (every choice of up to 4 of a row's up to 6 values, in
    /// every order) move in place: each output is its column, and the row's storage is reused
    /// whenever it is not over three times the output's.
    #[test]
    fn distinct_columns_in_any_order_move_in_place() {
        fn orders(len: u32, n: usize, cur: &mut Vec<u32>, out: &mut Vec<Vec<u32>>) {
            if cur.len() == n {
                out.push(cur.clone());
                return;
            }
            for m in 0..len {
                if !cur.contains(&m) {
                    cur.push(m);
                    orders(len, n, cur, out);
                    cur.pop();
                }
            }
        }
        with_ctx(|ctx| {
            let mut tried = 0;
            for len in 1..=6u32 {
                for n in 1..=4.min(len as usize) {
                    let mut all = Vec::new();
                    orders(len, n, &mut Vec::new(), &mut all);
                    for moves in all {
                        let values: Vec<Value> = (0..len).map(|i| Value::text(format!("c{i}").as_str())).collect();
                        let exprs: Vec<_> = moves.iter().map(|&i| col(i as usize)).collect();
                        let want: Vec<_> = moves.iter().map(|&i| values[i as usize].clone()).collect();
                        let (ptr, cap) = (values.as_ptr(), values.capacity());
                        let out = project_moving(&exprs, &moves, None, values, ctx).unwrap();
                        assert_eq!(out, want, "moves {moves:?} of {len}");
                        if cap <= n * 3 {
                            assert_eq!((out.as_ptr(), out.len()), (ptr, n), "moves {moves:?} of {len} in place");
                            tried += 1;
                        }
                    }
                }
            }
            // (Choices of n columns of len values in order with len <= 3n: 6 + 70 + 210 + 504.)
            assert_eq!(tried, 790);
        });
    }

    /// A projected lookup run and ordinary inserts must make the same
    /// in-memory table and batch files, including skew and NULL keys.
    #[test]
    fn projected_run_matches_hash_inserts() {
        use super::super::{hashjoin::HashTable, pghash::combine, workmem};
        struct Runs {
            pending: std::vec::IntoIter<(Row, Row)>,
            inner: Row,
        }
        impl Node for Runs {
            fn next(&mut self, _: &ExecCtx) -> Result<Option<Row>> {
                Ok(self.pending.next().map(|(r, inner)| {
                    self.inner = inner;
                    r
                }))
            }
            fn projected_tail(&mut self) -> Option<ProjectedTail<'_>> {
                if self.inner.is_empty() {
                    return None;
                }
                Some(ProjectedTail { rows: self.inner.chunks_exact_mut(4), cols: &[6, 8], nleft: 5 })
            }
        }
        with_ctx(|ctx| {
            let cat = ctx.catalog();
            let types = [DataType::Int4, DataType::Text, DataType::Int8, DataType::Int4, DataType::Text];
            // The outer int8 comes after the changing inner text in tuple order.
            let order = [1, 0, 4, 2, 3];
            let keys = [3, 0];
            let ktypes = [DataType::Int4, DataType::Int4];
            let hash = |r: &Row| combine(&[r[3].clone(), r[0].clone()], &ktypes, Some(&cat));
            let rows: Vec<Row> = (0..101).map(|i| vec![
                Value::Int4(i / 50), if i < 50 { Value::text("outer") } else { Value::Null }, Value::Int8(91),
                if i % 11 == 0 { Value::Null } else { Value::Int4(i) },
                Value::text("v".repeat(i as usize * 3)),
            ]).collect();
            for keep_nulls in [false, true] {
                let mut want = HashTable::new(200_000.0, 128, true, ctx);
                let mut got = HashTable::new(200_000.0, 128, true, ctx);
                assert!(want.batched() && want.wants_skew());
                let skew = rows.iter().skip(1).map(hash).find(|&h| want.batch_of(h) != 0).unwrap();
                for table in [&mut want, &mut got] {
                    table.build_skew(&[(skew, 0.1)]);
                }
                // Two distinct runs and a singleton. The projection picks three
                // of the five outer columns and two of each inner row's four.
                let mut pending = Vec::new();
                for run in rows.chunks(50) {
                    let size = workmem::OrderPrefix::new(&run[0], 3, &types, &order, ctx);
                    for r in run {
                        let len = workmem::minimal_tuple_len_order(r, &types, &order, ctx);
                        assert_eq!(size.of(r, &types, &order, ctx), len);
                        if keep_nulls || !r[3].is_null() {
                            want.build_insert(r.clone(), hash(r), len, ctx).unwrap();
                        }
                    }
                    let inner = run[1..].iter().flat_map(|r| [Value::Null, r[3].clone(), Value::Int4(-1), r[4].clone()]).collect();
                    pending.push((run[0].clone(), inner));
                }
                let mut node = Runs { pending: pending.into_iter(), inner: Vec::new() };
                got.build_projected(&mut node, &keys, &ktypes, keep_nulls, &types, &order, &cat, ctx).unwrap();
                want.finish_build();
                got.finish_build();
                assert_eq!(want.stats().tuples, got.stats().tuples);
                assert_eq!(want.stats().space_peak, got.stats().space_peak);
                let mut batches = 0;
                loop {
                    let (a, ta, _) = want.take_batch();
                    let (b, tb, _) = got.take_batch();
                    assert_eq!(a, b);
                    assert!(ta.scan().eq(tb.scan()));
                    batches += 1;
                    let more = want.new_batch(false, true, ctx).unwrap().is_some();
                    assert_eq!(more, got.new_batch(false, true, ctx).unwrap().is_some());
                    if !more {
                        break;
                    }
                }
                assert!(batches > 1);
            }
        });
    }

    /// `OrderLen::of` is `minimal_tuple_len_order` of each row: runs of rows with the same
    /// leading values in the tuple's order (a numeric, a char(n), a text of 127 bytes and more:
    /// a long header, aligned), a run's values changing, a NULL among them (the bitmap), a
    /// place that differs row after row, rows sharing nothing.
    #[test]
    fn order_len_is_each_rows_minimal_tuple_len() {
        with_ctx(|ctx| {
            use super::super::workmem::{OrderLen, minimal_tuple_len_order};
            let text = |s: &str| Value::Text(Arc::from(s));
            let num = |i: i64| Value::Numeric(Arc::new(crate::types::numeric::Numeric::from_i64(i)));
            let types = vec![DataType::Bpchar(25), DataType::NUMERIC, DataType::Text, DataType::Int4, DataType::NUMERIC, DataType::Int8];
            let order = [2usize, 0, 1, 5, 3, 4];
            let mut rows: Vec<Row> = Vec::new();
            for outer in 0..7i64 {
                let name = text(&format!("Supplier#{outer:09}"));
                let comment = text(&"c".repeat(40 + 30 * outer as usize));
                let bal = num(outer * 100_000_000_000 + 12);
                for inner in 0..4i64 {
                    let comment = if outer == 2 { Value::Null } else { comment.clone() };
                    let cost = if inner == 3 && outer == 5 { Value::Null } else { num(inner * 31) };
                    rows.push(vec![name.clone(), bal.clone(), comment, Value::Int4(inner as i32), cost, Value::Int8(outer)]);
                }
            }
            for i in 0..4i64 {
                rows.push(vec![text("x"), num(i), text("y"), Value::Int4(1), num(2), Value::Int8(3)]);
            }
            for start in [0, 3, 28] {
                let mut lens = OrderLen::default();
                for (i, r) in rows[start..].iter().enumerate() {
                    assert_eq!(lens.of(r, &types, &order, ctx), minimal_tuple_len_order(r, &types, &order, ctx), "row {} from {start}", start + i);
                }
            }
            // (Past 8 columns a NULL's bitmap lengthens the header: a tracked leading column's
            // NULL, outer row 2's comment, counts there too.)
            let wide_types: Vec<DataType> = types.iter().cloned().chain(std::iter::repeat_n(DataType::Int4, 4)).collect();
            let wide_order: Vec<usize> = order.iter().copied().chain(6..10).collect();
            let wide: Vec<Row> = rows.iter().map(|r| r.iter().cloned().chain((0..4).map(Value::Int4)).collect()).collect();
            for start in [0, 3, 28] {
                let mut lens = OrderLen::default();
                for (i, r) in wide[start..].iter().enumerate() {
                    assert_eq!(lens.of(r, &wide_types, &wide_order, ctx), minimal_tuple_len_order(r, &wide_types, &wide_order, ctx), "wide row {} from {start}", start + i);
                }
            }
        });
    }

    #[test]
    fn fallback_preserves_duplicates_reordering_expressions_and_missing_columns() {
        with_ctx(|ctx| {
            for exprs in [
                vec![col(0), col(0), col(2)],
                vec![col(2), col(0)],
                vec![col(0), Expr::Coalesce(vec![col(0), col(1)], DataType::Text), col(2)],
                vec![col(0), Expr::Const(Value::text("constant"), DataType::Text), col(2)],
                vec![col(0), col(5)],
            ] {
                let row = vec![Value::text("zero"), Value::Null, Value::text("two")];
                let moves = project_moves(&exprs).unwrap();
                let want = eval_all(&exprs, &row, ctx);
                let got = project_moving(&exprs, &moves, None, row, ctx);
                match (got, want) {
                    (Ok(g), Ok(w)) => assert_eq!(g, w),
                    (Err(g), Err(w)) => assert_eq!((g.code, &g.message), (w.code, &w.message)),
                    _ => panic!("projection disagrees with evaluation"),
                }
            }
        });
    }

    #[test]
    fn piped_projection_keeps_row_levels_and_parts() {
        use super::super::pipe::Item;
        struct Items(std::collections::VecDeque<Item>);
        impl Node for Items {
            fn next(&mut self, _: &ExecCtx) -> Result<Option<Row>> { panic!("use next_item") }
            fn next_item(&mut self, _: &ExecCtx) -> Result<Option<Item>> { Ok(self.0.pop_front()) }
        }
        with_ctx(|ctx| {
            let row = vec![Value::Int4(7), Value::text("discard"), Value::Null];
            let ptr = row.as_ptr();
            let part = super::super::partial::Part {
                groups: super::super::partial::Groups::Values(vec![(vec![Value::Int4(9)], vec![super::super::partial::Partial::Count(3)])]),
                seq: vec![0], read: 5, rows: 3,
            };
            let mut p = ProjectNode {
                input: Box::new(Items([Item::Part(part), Item::Row(row, 2)].into())),
                exprs: vec![col(0), col(2)], moves: Some(vec![0, 2].into_boxed_slice()), inplace: None,
                computed: None, tried: true, topk: None, piped: true, passed: false, plain: None, whole: false, run: None, kernels: None, stored: None,
            };
            match projected_item(&mut p, ctx).unwrap().unwrap() {
                Item::Part(part) => {
                    assert_eq!((part.read, part.rows, part.seq), (5, 3, vec![0]));
                    let super::super::partial::Groups::Values(g) = &part.groups else { panic!("groups changed") };
                    assert_eq!(g[0].0, vec![Value::Int4(9)]);
                    assert!(matches!(g[0].1.as_slice(), [super::super::partial::Partial::Count(3)]));
                }
                _ => panic!("part was changed to a row"),
            }
            match projected_item(&mut p, ctx).unwrap().unwrap() {
                Item::Row(row, level) => {
                    assert_eq!(level, 2);
                    assert_eq!(row, vec![Value::Int4(7), Value::Null]);
                    assert_eq!(row.as_ptr(), ptr);
                }
                _ => panic!("row was changed to a part"),
            }
            assert!(projected_item(&mut p, ctx).unwrap().is_none());
        });
    }
}

/// A direct column whose built-in ordering can be used by a worker's first-key heap.
fn direct_numeric_col(e: &Expr) -> bool {
    use crate::types::DataType::{Float4, Float8, Int2, Int4, Int8, Numeric};
    matches!(e, Expr::Col(_, Int2 | Int4 | Int8 | Float4 | Float8 | Numeric(_)))
}

impl ProjectNode {
    /// `moves` and `inplace` of `exprs`.
    fn set_moves(&mut self) {
        self.moves = project_moves(&self.exprs);
        self.inplace = InPlace::of(&self.exprs, self.moves.as_deref());
        // A projection consisting entirely of casts has no plain column to move.
        if self.inplace.is_some() && self.moves.is_none() {
            self.moves = Some(vec![NOT_MOVED; self.exprs.len()].into_boxed_slice());
        }
    }

    /// The input's rows are this projection's already (`compute_below`'s first arm), so its columns are numbered as
    /// this node's, not as `exprs` reads them.
    fn made_below(&self) -> bool {
        self.passed && self.plain.is_none()
    }

    /// Hand pgvector distances, or a bounded sort's whole numeric column projection, to
    /// a parallel scan below, when there is one.
    fn compute_below(&mut self, ctx: &ExecCtx) -> Result<()> {
        self.tried = true;
        self.set_moves();
        // (Every row read, over a sequential scan: its chunks give the columns, below, not
        // rows made of them one at a time.)
        let by_chunks = self.whole && self.input.chunks_for_whole();
        // (Every expression a column of the input's, each read once, in their order: the
        // input's rows made of just those.)
        if self.topk.is_none()
            && !ctx.instrumented()
            && !by_chunks
            && let Some(m) = &self.moves
            && m.len() == self.exprs.len()
            && m.iter().enumerate().all(|(i, &c)| c != NOT_MOVED && (i == 0 || m[i - 1] < c))
            && self.input.project_columns(m, ctx)
        {
            (self.moves, self.inplace) = (None, None);
            self.passed = true;
            return Ok(());
        }
        // (Else the input's rows made of the columns the expressions read, the expressions
        // over those: a join's row of every column of both sides isn't made, moved from and
        // dropped for the two or three read. TPC-H q11's `ps_supplycost * ps_availqty` over a
        // nested loop of nation, supplier and partsupp: 16 values a row, 3 read.)
        if self.topk.is_none()
            && self.plain.is_none()
            && !ctx.instrumented()
            && let Some(need) = super::need::of(self.exprs.iter())
        {
            let cols: Box<[u32]> = (0..need.len()).filter(|&i| need[i]).map(|i| i as u32).collect();
            let n = Narrow { cols, width: need.len() };
            let mapped = self.exprs.iter().map(|e| n.expr(e)).collect::<Option<Vec<_>>>();
            // (Not when they read every column of the input's rows: nothing to leave out. Where
            // the input doesn't say how many it has, every column up to their last. An input that
            // says no goes on to the arms below, as one never asked.)
            if (n.cols.len() < need.len() || self.input.row_width().is_some_and(|w| n.cols.len() < w))
                && !by_chunks
                && let Some(mapped) = &mapped
                && self.input.project_columns(&n.cols, ctx)
            {
                self.plain = Some(std::mem::replace(&mut self.exprs, mapped.clone()));
                self.set_moves();
            } else if self.whole
                && !n.cols.is_empty()
                && let Some(mapped) = mapped
                // (Not when the scan's workers may compute one of them, below.)
                && !self.exprs.iter().any(|e| matches!(super::kernel::compile(e), Some(super::kernel::K::Dist(..))))
            {
                // (Every row read: a sequential scan's chunks read on this thread, each row
                // made of those columns where the scan can (it says so by the rows' length).
                // As projected already where the expressions are those columns in their order.)
                let c = super::Computed { proj: Some(n.cols.clone()), whole: true, ..Default::default() };
                match self.input.compute_in_workers(c, ctx)? {
                    // (That many columns: those, or every column of the table when they are.)
                    Some(w) if w == n.cols.len() => {
                        self.passed = mapped.len() == w && mapped.iter().enumerate().all(|(i, e)| matches!(e, Expr::Col(c, _) if *c == i));
                        self.plain = Some(std::mem::replace(&mut self.exprs, mapped));
                        if self.passed {
                            (self.moves, self.inplace) = (None, None);
                        } else {
                            self.set_moves();
                        }
                        self.run = Some(Vec::new());
                        return Ok(());
                    }
                    Some(_) => {
                        self.run = Some(Vec::new());
                        return Ok(());
                    }
                    None => {}
                }
            }
        }
        // Large bounds build worker heaps without discarding rows. Their shallow slots
        // alone must fit work_mem before enabling numeric column computation.
        let numeric = self.topk.as_ref().is_some_and(|w| super::parscan::topk_slots_fit(w.t.k, super::workmem::work_mem(ctx) as usize))
            && self.exprs.iter().all(direct_numeric_col);
        let mut kernels = Vec::new();
        let places: Vec<Option<usize>> = self
            .exprs
            .iter()
            .map(|e| match super::kernel::compile(e) {
                Some(k @ super::kernel::K::Dist(..)) => {
                    kernels.push(k);
                    Some(kernels.len() - 1)
                }
                Some(k @ super::kernel::K::Col(_)) if numeric => {
                    kernels.push(k);
                    Some(kernels.len() - 1)
                }
                _ => None,
            })
            .collect();
        if kernels.is_empty() {
            return Ok(());
        }
        // The columns only the computed expressions read: the workers drop them from the
        // rows they computed them for (rows a kernel left to `eval` keep them).
        let reads = |computed: bool| super::need::of(self.exprs.iter().zip(&places).filter(|(_, p)| p.is_some() == computed).map(|(e, _)| e));
        let drop: Vec<usize> = match (reads(true), reads(false)) {
            (Some(c), Some(o)) => (0..c.len()).filter(|&i| c[i] && !o.get(i).copied().unwrap_or(false)).collect(),
            _ => Vec::new(),
        };
        // Of those, the ones read only as a distance's column argument: not decoded.
        let raw = drop
            .iter()
            .copied()
            .filter(|&c| {
                self.exprs.iter().zip(&places).filter(|(_, p)| p.is_some()).all(|(e, p)| {
                    let k = &kernels[p.unwrap()];
                    k.dist_col().is_some_and(|d| d.0 == c) || super::need::of([e]).is_some_and(|n| !n.get(c).copied().unwrap_or(false))
                })
            })
            .collect();
        // (The sort's key among the computed values.)
        let topk = self.topk.as_ref().and_then(|w| Some(super::TopWish { t: super::TopK { col: (*places.get(w.t.col)?)?, ..w.t }, heap: w.heap.clone() }));
        if let Some(base) = self.input.compute_in_workers(super::Computed { extra: kernels, drop, raw, topk, any_order: false, proj: None, whole: false }, ctx)? {
            self.computed = Some((base, places));
        }
        Ok(())
    }
}
/// Whether a filter or an inner join's condition has quals that gate it (`GateNode`).
pub(super) fn gating(pred: &Expr) -> bool {
    let gate = crate::sql::binder::optimize::pseudo_constant;
    match pred {
        Expr::And(list) => list.iter().any(gate),
        e => gate(e),
    }
}

/// The gating quals of `pred` (`gating`).
pub(super) fn gates_of(pred: &Expr) -> Vec<Expr> {
    match pred {
        Expr::And(list) => list.iter().filter(|e| gating(e)).cloned().collect(),
        e => vec![e.clone()],
    }
}

/// The quals of `pred` that don't gate it (`gating`), which still run per row.
fn rest_of(pred: &Expr) -> Option<Expr> {
    let mut rest: Vec<Expr> = match pred {
        Expr::And(list) => list.iter().filter(|e| !gating(e)).cloned().collect(),
        _ => Vec::new(),
    };
    match rest.len() {
        0 => None,
        1 => rest.pop(),
        _ => Some(Expr::And(rest)),
    }
}

/// A node gated by pseudoconstant quals (a Result's One-Time Filter): they are evaluated at
/// the first row asked for, and the input is opened (and run) only when they all hold.
/// A filter's other quals (`filter`) then filter the input's rows.
struct GateNode {
    plan: Arc<Plan>,
    need: Option<Vec<bool>>,
    gates: Vec<Expr>,
    filter: Option<Expr>,
    input: Option<BoxNode>,
}

impl Node for GateNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.input.is_none() {
            for g in &self.gates {
                if !eval_bool(g, &[], ctx)? {
                    self.input = Some(Box::new(VecNode::new(Vec::new())));
                    return Ok(None);
                }
            }
            self.input = Some(open_need(&self.plan, self.need.take(), ctx)?);
        }
        let input = self.input.as_mut().unwrap();
        while let Some(r) = input.next(ctx)? {
            match &self.filter {
                Some(p) => {
                    ctx.check()?;
                    if eval_bool(p, &r, ctx)? {
                        return Ok(Some(r));
                    }
                }
                None => return Ok(Some(r)),
            }
        }
        Ok(None)
    }
}


impl Node for ProjectNode {
    /// count(*) over a projection of plain columns (or of none, a360-17's narrowed count): its
    /// input's count, none of its rows made (`AggNode::run`). An expression that isn't a column
    /// is evaluated for each row (an unread `nextval`), so a projection with one counts nothing
    /// here. Not under EXPLAIN ANALYZE (each node's rows counted there), nor once it has started.
    fn count_rest(&mut self, ctx: &ExecCtx) -> Result<Option<u64>> {
        if ctx.instrumented()
            || self.tried
            || self.computed.is_some()
            || self.piped
            || self.run.is_some()
            || !self.exprs.iter().all(|e| matches!(e, Expr::Col(..)))
        {
            return Ok(None);
        }
        self.input.count_rest(ctx)
    }

    /// (What the first row decided stays: the input rescanned is the same node, making the
    /// same columns; not when a parallel scan below computes its expressions.)
    fn rescan(&mut self, ctx: &ExecCtx) -> Result<bool> {
        // (Nor when the scan's chunks are read for it, `run`, or its rows go up as stored.)
        if self.computed.is_some() || self.piped || self.run.is_some() || self.stored.is_some() {
            return Ok(false);
        }
        self.input.rescan(ctx)
    }

    fn can_rescan(&self) -> bool {
        self.computed.is_none() && !self.piped && self.run.is_none() && self.stored.is_none() && self.input.can_rescan()
    }

    /// (A projection that only moves columns, before its first row, over an input that
    /// hands its rows on as they are stored: they go up so, each one's columns picked out of
    /// its bytes (`next_stored_batch`), and a Sort above holds them without a value made of
    /// them: a numeric the scan made for the sort to hold, 1M of them, was made again where
    /// the sort was read. The input is asked as for a reader that picks
    /// (`stored_rows_picked`): of the columns it reads this node takes those and no other.
    /// Not under EXPLAIN ANALYZE, which counts each node's rows as they are made.)
    fn stored_rows(&mut self, ctx: &ExecCtx) -> Result<bool> {
        if self.tried || self.topk.is_some() || self.piped || self.computed.is_some() || self.run.is_some() || ctx.instrumented() {
            return Ok(false);
        }
        let Some(pick) = StoredPick::of(&self.exprs) else {
            return Ok(false);
        };
        if !self.input.stored_rows_picked(ctx)? {
            return Ok(false);
        }
        self.tried = true;
        self.stored = Some(Box::new(pick));
        Ok(true)
    }

    /// (The input's batch, each row's columns picked: `storedrow::pick`. The input's rows
    /// are of its columns, every one: a scan makes a row written before a column was added
    /// whole before it hands it on, `parscan::run_rows_stored`.)
    fn next_stored_batch(&mut self, ctx: &ExecCtx) -> Result<Option<super::StoredBatch>> {
        let Some(p) = self.stored.as_deref_mut() else {
            return Err(crate::error::internal("a projection without stored rows was asked for them"));
        };
        let Some(b) = self.input.next_stored_batch(ctx)? else {
            return Ok(None);
        };
        let mut out = super::StoredBatch { bytes: Vec::with_capacity(b.bytes.len()), ends: Vec::with_capacity(b.ends.len()) };
        for data in b.rows() {
            if super::storedrow::pick(data, &p.cols, p.last, &mut p.starts, &mut out.bytes).is_none() {
                return Err(crate::error::internal("a stored row short of the columns a projection reads"));
            }
            out.ends.push(out.bytes.len() as u32);
        }
        STORED_PICKED.fetch_add(out.ends.len() as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(Some(out))
    }

    /// (Its expressions are its plan's, merged as `merge_moves` merges them again; what the
    /// first row decided, and a node above asked for, start over.)
    fn restartable(&self, ctx: &ExecCtx) -> bool {
        self.input.restartable(ctx)
    }

    /// Its outputs that are one input column passed through twice, or two that are equal in
    /// every row of the input (a join's output that reads either side's equated column).
    fn equal_cols(&self) -> Vec<(usize, usize)> {
        if self.made_below() {
            return self.input.equal_cols();
        }
        let cols: Vec<(usize, usize)> = self
            .exprs
            .iter()
            .enumerate()
            .filter_map(|(p, e)| match e {
                Expr::Col(c, _) => Some((p, *c)),
                _ => None,
            })
            .collect();
        if cols.len() > 64 {
            return Vec::new();
        }
        let below = self.input.equal_cols();
        let same = |a: usize, b: usize| a == b || below.contains(&(a, b)) || below.contains(&(b, a));
        let mut out = Vec::new();
        for (i, &(p, c)) in cols.iter().enumerate() {
            for &(q, d) in &cols[i + 1..] {
                if same(c, d) {
                    out.push((p, q));
                }
            }
        }
        out
    }

    /// Its input's order, as far as its leading columns (or columns equal to them in every
    /// row, `equal_cols`) are passed through as they are.
    fn key_order(&self) -> Option<Vec<(usize, bool, bool)>> {
        let below = self.input.key_order()?;
        if self.made_below() {
            return Some(below);
        }
        let equal = self.input.equal_cols();
        let passed = |c: usize| self.exprs.iter().position(|e| matches!(e, Expr::Col(i, _) if *i == c));
        let mut out = Vec::new();
        for (c, desc, nf) in below {
            let at = passed(c).or_else(|| {
                equal.iter().find_map(|&(a, b)| if a == c { passed(b) } else if b == c { passed(a) } else { None })
            });
            match at {
                Some(p) => out.push((p, desc, nf)),
                None => break,
            }
        }
        (!out.is_empty()).then_some(out)
    }

    fn park(&mut self) {
        self.input.park();
    }

    /// (A rechosen plan's nodes above its scan are the kept plan's: its expressions too.)
    fn adopt(&mut self, plan: &Arc<Plan>) -> bool {
        match &**plan {
            Plan::Project { input, .. } => self.input.adopt(input),
            _ => false,
        }
    }

    fn restart(&mut self, ctx: &ExecCtx) -> Result<()> {
        let ProjectNode { input, exprs, computed, tried, topk, moves, inplace, piped, passed, plain, whole, run, kernels, stored } = self;
        if let Some(p) = plain.take() {
            *exprs = p;
        }
        *stored = None;
        *kernels = None;
        *whole = false;
        *run = None;
        *computed = None;
        *passed = false;
        *tried = false;
        *topk = None;
        *moves = None;
        *inplace = None;
        *piped = false;
        input.restart(ctx)
    }

    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if !self.tried {
            self.compute_below(ctx)?;
            // (Of the expressions as they are evaluated from here: over the rows the input
            // makes for them.)
            self.kernels = arith_kernels(self.exprs.iter());
        }
        let r = match &mut self.run {
            None => self.input.next(ctx)?,
            Some(run) => match run.pop() {
                Some(r) => Some(r),
                None => {
                    self.input.next_run(run, ctx)?;
                    run.reverse();
                    run.pop()
                }
            },
        };
        let Some(mut r) = r else {
            return Ok(None);
        };
        if self.passed {
            return Ok(Some(r));
        }
        // A row with the values computed has them after its columns (none of them where a
        // kernel left one to `eval`: all evaluated here, as without the workers).
        if let Some((base, places)) = &self.computed
            && r.len() > *base
        {
            let extra = r.split_off(*base);
            let mut out = Vec::with_capacity(self.exprs.len());
            for (e, p) in self.exprs.iter().zip(places) {
                out.push(match p {
                    Some(j) => extra[*j].clone(),
                    None => eval(e, &r, ctx)?,
                });
            }
            return Ok(Some(out));
        }
        if let Some(m) = &self.moves {
            return match &self.inplace {
                None => project_moving(&self.exprs, m, self.kernels.as_deref(), r, ctx),
                Some(ip) => project_inplace(&self.exprs, m, ip, self.kernels.as_deref(), r, ctx),
            }
            .map(Some);
        }
        let Some(ks) = &self.kernels else {
            return Ok(Some(eval_all(&self.exprs, &r, ctx)?));
        };
        let mut out = Vec::with_capacity(self.exprs.len());
        for (e, k) in self.exprs.iter().zip(ks.iter()) {
            out.push(eval_with(k.as_ref(), e, &r, ctx)?);
        }
        Ok(Some(out))
    }

    /// (Only when the projection is the input's columns as they are.)
    fn each_stored(&mut self, f: &mut dyn FnMut(super::Stored<'_>) -> Result<bool>, ctx: &ExecCtx) -> Result<Option<()>> {
        let identity = self.exprs.iter().enumerate().all(|(i, e)| matches!(e, Expr::Col(c, _) if *c == i));
        if self.tried || !identity {
            return Ok(None);
        }
        // (A decoded row as projected: the input's may have more columns after these. A stored
        // row's values are counted by whoever reads them.)
        let n = self.exprs.len();
        self.input.each_stored(
            &mut |s| match s {
                super::Stored::Row(mut r) => {
                    r.truncate(n);
                    f(super::Stored::Row(r))
                }
                bytes => f(bytes),
            },
            ctx,
        )
    }

    /// (Only when the input makes the projection's rows itself, `passed`: decided as `next`
    /// decides it first.)
    fn each_picked(&mut self, f: &mut dyn FnMut(super::Stored<'_>) -> Result<bool>, ctx: &ExecCtx) -> Result<Option<()>> {
        if !self.tried {
            self.compute_below(ctx)?;
        }
        // (Not a sort's rows, `whole`: read by `next`.)
        if !self.passed || self.whole {
            return Ok(None);
        }
        self.input.each_picked(f, ctx)
    }

    fn projection(&self) -> Option<&[Expr]> {
        (!self.tried).then_some(&self.exprs[..])
    }

    fn pipeline_projected(&mut self, spec: Arc<super::partial::Spec>, ctx: &ExecCtx) -> Result<Option<u8>> {
        if self.tried {
            return Ok(None);
        }
        let r = self.input.pipeline(Vec::new(), Some(spec), ctx)?;
        if r.is_some() {
            self.tried = true;
            self.piped = true;
            self.set_moves();
        }
        Ok(r)
    }

    /// (A projection reads a row of its input for each of its own.)
    fn read_whole_for(&mut self, agg: Option<&super::agg::AggNode>, ctx: &ExecCtx) {
        let agg = agg.filter(|_| self.exprs.iter().all(super::agg::AggNode::batch_projection));
        self.input.read_whole_for(agg, ctx);
    }

    fn whole_in_order(&mut self, _ctx: &ExecCtx) {
        self.whole = !self.tried;
    }

    /// (Rows the input makes as projected, `passed`, read one at a time: no expression is
    /// evaluated over them, so the input may pass them over. Any other projection's rows are
    /// made and evaluated, as PostgreSQL's are: a volatile function is called, an error
    /// raised.)
    fn skip_rows(&mut self, n: u64, ctx: &ExecCtx) -> Result<u64> {
        if !self.tried {
            self.compute_below(ctx)?;
            self.kernels = arith_kernels(self.exprs.iter());
        }
        if self.passed && self.run.is_none() && !self.piped {
            return self.input.skip_rows(n, ctx);
        }
        let mut k = 0;
        while k < n && self.next(ctx)?.is_some() {
            k += 1;
        }
        Ok(k)
    }

    fn next_item(&mut self, ctx: &ExecCtx) -> Result<Option<super::pipe::Item>> {
        if !self.piped {
            return Ok(self.next(ctx)?.map(|r| super::pipe::Item::Row(r, super::pipe::ALL)));
        }
        projected_item(self, ctx)
    }

    fn topk_below(&mut self, t: super::TopWish) -> bool {
        if self.tried || (t.t.keep_ties && !self.exprs.iter().all(direct_numeric_col)) {
            return false;
        }
        self.topk = Some(t);
        true
    }

    fn take_skipped(&mut self) -> usize {
        self.input.take_skipped()
    }
}

/// Start a set-returning call (or a plain function, as one row): in FROM (`scan`, a function
/// scan) or in a select list (ProjectSet).
pub fn start_srf(call: &SrfCall, row: &[Value], scan: bool, ctx: &ExecCtx) -> Result<SrfIter> {
    // XMLTABLE evaluates its arguments itself, as its scan reaches them.
    let args = if crate::sql::func::xmltable::is_xmltable(&call.func) {
        Vec::new()
    } else {
        eval_all(&call.args, row, ctx)?
    };
    if call.func.strict && args.iter().any(Value::is_null) {
        // A strict function's NULL: no rows from a set-returning one, one row of NULLs from
        // any other (a built-in returning a record isn't SETOF unless pg_proc says so).
        let sigs = crate::catalog::system::builtin_proc_sigs();
        let retset = match call.func.srf {
            None => false,
            Some(_) => match sigs.binary_search_by_key(&call.func.oid, |s| s.oid) {
                Ok(i) => sigs[i].retset,
                Err(_) => true,
            },
        };
        // (A CREATE FUNCTION one that isn't SETOF: `user_from_function` joined its row to one.)
        if let Some(Plan::Join { kind: JoinKind::Left, left, .. }) = call.body.as_deref()
            && matches!(**left, Plan::One)
        {
            return Ok(Box::new(std::iter::once(Ok(vec![Value::Null; call.ncols]))));
        }
        if retset || call.body.is_some() {
            return Ok(Box::new(std::iter::empty()));
        }
        // (One NULL: the whole result, a NULL record where it has several columns.)
        return Ok(Box::new(std::iter::once(Ok(vec![Value::Null]))));
    }
    if let Some(body) = &call.body {
        // (Postgres's frames between a function's call and its body's: a function scan's or
        // ProjectSet's executor, ExecMakeTableFunctionResult / ExecMakeFunctionResultSet.)
        let _frame = crate::stack::FnFrame::hold(if scan {
            crate::stack::PG_FUNCSCAN_FRAME
        } else {
            crate::stack::PG_PROJECTSET_FRAME
        });
        let rows = ctx.with_outer(Rc::new(args), || super::collect(body, ctx, None))?;
        return Ok(Box::new(rows.into_iter().map(Ok)));
    }
    let fc = FnCtx {
        exec: ctx,
        ret: &call.ty,
        args: &call.args,
        coll: call.func.coll.as_deref(),
    };
    crate::sql::expr::asked(&call.func, ctx)?;
    match call.func.srf {
        Some(f) => f(&args, &fc),
        None => {
            let v = (call.func.imp)(&args, &fc)?;
            let row = match (&v, call.ncols) {
                (Value::Record(fields), n) if n > 1 => fields.as_ref().clone(),
                // (A void result is a non-null empty value: `eval` too.)
                (Value::Null, _) if call.ty == crate::types::DataType::Void => vec![Value::Text(Arc::from(""))],
                _ => vec![v],
            };
            Ok(Box::new(std::iter::once(Ok(row))))
        }
    }
}

struct ProjectSetNode {
    input: BoxNode,
    exprs: Vec<Expr>,
    srfs: Vec<SrfCall>,
    /// The current input row and its running SRFs.
    cur: Option<(Row, Vec<Set>)>,
}

/// A set-returning call of a select list over one input row.
enum Set {
    /// Not called yet: each is as its first row is computed (ExecMakeFunctionResultSet), after the ones before it gave
    /// theirs.
    New,
    Iter(SrfIter),
    /// A SQL function's last statement, a SELECT: run as far as its rows are asked for (fmgr_sql's lazyEval). With its
    /// arguments.
    Lazy(BoxNode, Rc<Row>),
    Done,
}

impl Set {
    fn next(&mut self, call: &SrfCall, row: &[Value], ctx: &ExecCtx) -> Result<Option<Row>> {
        if matches!(self, Set::New) {
            *self = match lazy_body(call) {
                Some(body) => {
                    let args = eval_all(&call.args, row, ctx)?;
                    if call.func.strict && args.iter().any(Value::is_null) {
                        Set::Done
                    } else {
                        let args = Rc::new(args);
                        let _frame = crate::stack::FnFrame::hold(crate::stack::PG_PROJECTSET_FRAME);
                        Set::Lazy(ctx.with_outer(args.clone(), || open(body, ctx))?, args)
                    }
                }
                None => Set::Iter(start_srf(call, row, false, ctx)?),
            };
        }
        let r = match self {
            Set::Iter(i) => i.next().transpose()?,
            Set::Lazy(node, args) => {
                let _frame = crate::stack::FnFrame::hold(crate::stack::PG_PROJECTSET_FRAME);
                ctx.with_outer(args.clone(), || node.next(ctx))?
            }
            Set::New | Set::Done => None,
        };
        if r.is_none() {
            *self = Set::Done;
        }
        Ok(r)
    }
}

/// Whether it runs a CREATE FUNCTION function (not one whose body is in its place): it may raise a notice.
fn calls_user(e: &Expr) -> bool {
    let mut calls = false;
    e.walk(&mut |x| calls |= matches!(x, Expr::Subquery(s) if s.func.is_some() && s.call.as_ref().is_none_or(|c| !c.inline)));
    calls
}

/// The body of a set-returning call that is one statement run row by row.
fn lazy_body(call: &SrfCall) -> Option<&Arc<Plan>> {
    fn statement(p: &Plan) -> bool {
        match p {
            Plan::Context { .. } => true,
            Plan::Project { input, .. } => statement(input),
            _ => false,
        }
    }
    call.body.as_ref().filter(|b| statement(b))
}

impl Node for ProjectSetNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        loop {
            if self.cur.is_none() {
                let Some(row) = self.input.next(ctx)? else {
                    return Ok(None);
                };
                let sets = self.srfs.iter().map(|_| Set::New).collect();
                self.cur = Some((row, sets));
            }
            let (row, sets) = self.cur.as_mut().unwrap();
            let mut any = false;
            let mut vals = Vec::with_capacity(sets.len());
            for (set, call) in sets.iter_mut().zip(&self.srfs) {
                vals.push(match set.next(call, row, ctx)? {
                    Some(r) => {
                        any = true;
                        if call.ncols > 1 && r.len() > 1 { Value::Record(Arc::new(r)) } else { r.into_iter().next().unwrap_or(Value::Null) }
                    }
                    None => Value::Null,
                });
            }
            if !any {
                // (ExecProjectSRF finds the sets at their end while it computes a row: the columns
                // beside them are computed once more.)
                // (Seen where one is volatile, or calls a function of the user's.)
                let beside = |e: &&Expr| (crate::sql::paths::expr_volatile_deep(e) || calls_user(e)) && e.columns().iter().all(|&c| c < row.len());
                for e in self.exprs.iter().filter(beside) {
                    eval(e, row, ctx)?;
                }
                self.cur = None;
                continue;
            }
            let mut full = row.clone();
            full.extend(vals);
            return Ok(Some(eval_all(&self.exprs, &full, ctx)?));
        }
    }
}

struct FunctionScanNode {
    iters: Vec<Option<SrfIter>>,
    ncols: Vec<usize>,
    /// A call returning a one-field composite whose field isn't composite: a row value it
    /// returns is unwrapped to the field (unnest of an array of it; Hibernate).
    one_field: Vec<bool>,
    ordinality: bool,
    n: i64,
    /// Per call, its column definition list's domains (`SrfCall::domains`), checked on
    /// every row it returns.
    domains: Vec<Vec<Option<Arc<crate::sql::expr::DomainCoerce>>>>,
    /// Per call, whether its rows are all made at the first fetch, as ExecMakeTableFunctionResult
    /// fills its tuplestore: a function failing on a later row fails before any row goes
    /// up (no row inserted, no row sent). Series and unnest, which can't fail midway, stream.
    materialize: Vec<bool>,
    started: bool,
}

impl FunctionScanNode {
    fn new(calls: &[SrfCall], ordinality: bool, ctx: &ExecCtx) -> Result<Self> {
        let iters = calls
            .iter()
            .map(|c| {
                // ROWS FROM: rescanned, a function whose arguments didn't change isn't run
                // again (ExecReScanFunctionScan rereads its tuplestore).
                let fixed = calls.len() > 1
                    && !c.args.iter().any(|a| {
                        let mut p = false;
                        a.walk(&mut |e| p |= matches!(e, Expr::Outer(..) | Expr::Param(..)));
                        p
                    });
                if !fixed {
                    return start_srf(c, &[], true, ctx).map(Some);
                }
                let key = {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    (c as *const SrfCall as usize).hash(&mut h);
                    format!("{c:?}").hash(&mut h);
                    (h.finish() as usize) | (1 << (usize::BITS - 1))
                };
                let rows = ctx.kept_rows(key, || start_srf(c, &[], true, ctx)?.collect::<Result<_>>())?;
                let it: SrfIter = Box::new((*rows).clone().into_iter().map(Ok));
                Ok(Some(it))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(FunctionScanNode {
            iters,
            ncols: calls.iter().map(|c| c.ncols).collect(),
            one_field: calls
                .iter()
                .map(|c| {
                    matches!(&c.ty, crate::types::DataType::Row(r) if r.fields.len() == 1
                        && !matches!(r.fields[0].1, crate::types::DataType::Row(_) | crate::types::DataType::Record))
                })
                .collect(),
            ordinality,
            n: 0,
            materialize: calls
                .iter()
                .map(|c| c.body.is_some() || !matches!(c.func.name, "generate_series" | "unnest" | "generate_subscripts"))
                .collect(),
            started: false,
            domains: calls
                .iter()
                .map(|c| {
                    let mut b = crate::sql::binder::Binder::new(ctx, Vec::new());
                    c.domains.iter().map(|d| d.map_or(Ok(None), |d| b.domain_coerce(d))).collect()
                })
                .collect::<Result<_>>()?,
        })
    }
}

impl Node for FunctionScanNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        ctx.check()?;
        if !self.started {
            self.started = true;
            for ((((it, m), n), one), doms) in
                self.iters.iter_mut().zip(&self.materialize).zip(&self.ncols).zip(&self.one_field).zip(&self.domains)
            {
                if *m && let Some(i) = it.take() {
                    // (Shaped and checked against the domains here: a later row's failure
                    // comes before the first row goes up.)
                    let rows = i
                        .map(|r| {
                            let r = srf_columns(r?, *n, *one);
                            check_domains(&r, doms, ctx)?;
                            Ok(r)
                        })
                        .collect::<Result<Vec<_>>>()?;
                    *it = Some(Box::new(rows.into_iter().map(Ok)));
                }
            }
        }
        let single = self.iters.len() == 1 && !self.ordinality;
        let mut any = false;
        let mut row = Vec::new();
        for (((it, n), one), doms) in self.iters.iter_mut().zip(&self.ncols).zip(&self.one_field).zip(&self.domains) {
            match it.as_mut().and_then(|i| i.next()) {
                Some(r) => {
                    any = true;
                    let r = srf_columns(r?, *n, *one);
                    check_domains(&r, doms, ctx)?;
                    if single && r.capacity() == r.len() {
                        return Ok(Some(r));
                    }
                    row.extend(r);
                }
                None => {
                    *it = None;
                    row.extend(std::iter::repeat_n(Value::Null, *n));
                }
            }
        }
        if !any {
            return Ok(None);
        }
        self.n += 1;
        if self.ordinality {
            row.push(Value::Int8(self.n));
        }
        Ok(Some(row))
    }
}

/// A function scan call's row as its `n` columns: a function returning a composite value
/// (unnest of a row array) has its fields as the columns.
fn srf_columns(mut r: Row, n: usize, one: bool) -> Row {
    if (n > 1 || one)
        && r.len() == 1
        && let Value::Record(f) = &r[0]
    {
        r = f.to_vec();
    }
    r.resize(n, Value::Null);
    r
}

/// A column definition list's domains checked over a call's row (`SrfCall::domains`).
fn check_domains(r: &[Value], doms: &[Option<Arc<crate::sql::expr::DomainCoerce>>], ctx: &ExecCtx) -> Result<()> {
    for (v, d) in r.iter().zip(doms) {
        if let Some(d) = d {
            d.check(v, ctx)?;
        }
    }
    Ok(())
}

/// Whether two grouping key values fall in one group (NULLs together).
pub fn same_group(a: &Value, b: &Value) -> bool {
    match (a.is_null(), b.is_null()) {
        (true, true) => true,
        (false, false) => a == b,
        _ => false,
    }
}

/// Compare two sort-key values with NULL placement, direction and an optional USING operator.
pub fn compare_values(a: &Value, b: &Value, k: &SortKey, ctx: &ExecCtx) -> Result<Ordering> {
    compare_as(a, b, k, k.expr.is_bpchar(), ctx)
}

/// Per sort key, whether its values are bpchar's (`compare_as`), found once for a sort.
pub fn bpchar_keys(keys: &[SortKey]) -> Vec<bool> {
    keys.iter().map(|k| k.expr.is_bpchar()).collect()
}

/// `compare_values`, told whether the key is of type bpchar (`bpchar_keys`): bpcharcmp, its
/// values without their trailing spaces (a char(n)'s are padded alike, an unbounded
/// bpchar's not: 'ab' and 'ab  ' are equal).
#[inline]
pub fn compare_as(a: &Value, b: &Value, k: &SortKey, bpchar: bool, ctx: &ExecCtx) -> Result<Ordering> {
    if bpchar
        && k.using.is_none()
        && let (Value::Text(x), Value::Text(y)) = (a, b)
    {
        let o = crate::types::text::bpchar_trim(x).as_bytes().cmp(crate::types::text::bpchar_trim(y).as_bytes());
        return Ok(if k.desc { o.reverse() } else { o });
    }
    compare_plain(a, b, k, ctx)
}

/// `compare_values` of a key that isn't a bpchar's: its values by the type's order, or USING.
pub fn compare_plain(a: &Value, b: &Value, k: &SortKey, ctx: &ExecCtx) -> Result<Ordering> {
    match (a.is_null(), b.is_null()) {
        (true, true) => return Ok(Ordering::Equal),
        (true, false) => {
            return Ok(if k.nulls_first {
                Ordering::Less
            } else {
                Ordering::Greater
            });
        }
        (false, true) => {
            return Ok(if k.nulls_first {
                Ordering::Greater
            } else {
                Ordering::Less
            });
        }
        _ => {}
    }
    let o = match &k.using {
        // A collation's own "<": compare under it directly.
        Some(lt)
            if lt.name == "<"
                && !matches!(k.expr.ty(), crate::types::DataType::Bpchar(_))
                && let Some(coll) = &lt.coll =>
        {
            crate::types::collation::cmp_values(coll, a, b)
        }
        Some(lt) => {
            let ty = k.expr.ty();
            if call2(lt, a.clone(), b.clone(), &ty, ctx)? == Value::Bool(true) {
                Ordering::Less
            } else if call2(lt, b.clone(), a.clone(), &ty, ctx)? == Value::Bool(true) {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
        None => a.cmp_total(b),
    };
    Ok(if k.desc { o.reverse() } else { o })
}

/// The values of `keys` over `row`, held beside it by a sort: exactly as many as there are
/// keys (a `Result` iterator collected into a Vec allocates room for at least four).
pub(super) fn key_values(keys: &[SortKey], row: &[Value], ctx: &ExecCtx) -> Result<Vec<Value>> {
    let mut k = Vec::with_capacity(keys.len());
    for key in keys {
        k.push(eval(&key.expr, row, ctx)?);
    }
    Ok(k)
}

pub fn sort_rows(rows: Vec<Row>, keys: &[SortKey], ctx: &ExecCtx) -> Result<Vec<Row>> {
    sort_rows_bounded(rows, keys, None, ctx)
}

/// Sort rows as Postgres's tuplesort does (rows with equal keys in its quicksort's
/// order); `bound`: only the first that many are wanted (a LIMIT above the sort).
pub fn sort_rows_bounded(
    rows: Vec<Row>,
    keys: &[SortKey],
    bound: Option<usize>,
    ctx: &ExecCtx,
) -> Result<Vec<Row>> {
    // Keys that are the rows' own columns: the rows compared in place (the same
    // comparisons, so the same order), without a key vector per row.
    let cols: Option<Vec<usize>> = keys
        .iter()
        .map(|k| match k.expr {
            Expr::Col(i, _) => Some(i),
            _ => None,
        })
        .collect();
    // (Keys of type bpchar compare without trailing spaces; without any, the comparison as
    // it ever was, chosen once for the sort.)
    let bp = bpchar_keys(keys);
    let any_bp = bp.iter().any(|&b| b);
    if let Some(cols) = cols
        && rows.iter().all(|r| cols.iter().all(|&c| c < r.len()))
    {
        let mut f = |a: &Row, b: &Row| -> Result<Ordering> {
            for (i, (k, &c)) in keys.iter().zip(&cols).enumerate() {
                let o = if any_bp { compare_as(&a[c], &b[c], k, bp[i], ctx)? } else { compare_plain(&a[c], &b[c], k, ctx)? };
                match o {
                    Ordering::Equal => {}
                    o => return Ok(o),
                }
            }
            Ok(Ordering::Equal)
        };
        if let Some(order) = super::fastsort::order(&|| ctx.check_now(), rows.len(), keys, |i, k| &rows[i][cols[k]], |i| &rows[i], bound)? {
            return Ok(super::fastsort::permute(rows, &order));
        }
        let mut cmp = super::pgsort::Cmp::new(&mut f);
        let sorted = super::pgsort::tuplesort(rows, bound, &mut cmp);
        if let Some(e) = cmp.err {
            return Err(e);
        }
        return Ok(sorted);
    }
    let mut keyed: Vec<(Vec<Value>, Row)> = Vec::with_capacity(rows.len());
    for r in rows {
        keyed.push((key_values(keys, &r, ctx)?, r));
    }
    if let Some(order) = super::fastsort::order(&|| ctx.check_now(), keyed.len(), keys, |i, k| &keyed[i].0[k], |i| &keyed[i].1, bound)? {
        let rows: Vec<Row> = keyed.into_iter().map(|(_, r)| r).collect();
        return Ok(super::fastsort::permute(rows, &order));
    }
    let mut f = |a: &(Vec<Value>, Row), b: &(Vec<Value>, Row)| -> Result<Ordering> {
        for (i, k) in keys.iter().enumerate() {
            let o = if any_bp { compare_as(&a.0[i], &b.0[i], k, bp[i], ctx)? } else { compare_plain(&a.0[i], &b.0[i], k, ctx)? };
            match o {
                Ordering::Equal => {}
                o => return Ok(o),
            }
        }
        Ok(Ordering::Equal)
    };
    let mut cmp = super::pgsort::Cmp::new(&mut f);
    let sorted = super::pgsort::tuplesort(keyed, bound, &mut cmp);
    if let Some(e) = cmp.err {
        return Err(e);
    }
    Ok(sorted.into_iter().map(|(_, r)| r).collect())
}

/// The most bytes (t_len) a sort's tuple of these columns can have, when every one is of a
/// fixed width (None: a varlena among them): the header with a null bitmap, each column
/// read above at its width with a full alignment's padding, and the keys that aren't
/// columns (the tuple's resjunk columns) the same way. Not the exact length: an upper bound.
fn bounded_tuple_max(types: &[crate::types::DataType], mask: Option<&[bool]>, keys: &[SortKey]) -> Option<i64> {
    let fixed = |t: &crate::types::DataType| {
        let l = crate::catalog::relsize::typlen(t) as i64;
        (l > 0).then_some(l + 7)
    };
    let mut data = 0i64;
    for (i, t) in types.iter().enumerate() {
        if mask.is_none_or(|m| m.get(i).copied().unwrap_or(false)) {
            data += fixed(t)?;
        }
    }
    let mut natts = types.len() as i64;
    for k in keys.iter().filter(|k| !matches!(k.expr, Expr::Col(..))) {
        data += fixed(&k.expr.ty())?;
        natts += 1;
    }
    Some(24 + (natts / 8 + 1 + 7) / 8 * 8 + 8 + data)
}

/// What a bounded sort of its input came to (`sort_input_bounded`).
enum BoundedSort {
    /// Sorted in memory (its first `bound` rows; a quicksort of them all or the bounded
    /// heap), with tuplesort_get_stats's method and kilobytes.
    Mem(Vec<Row>, (super::extsort::SortMethod, u64)),
    /// Its tuples went to tape before a bounded heap could be made: a sort of them all,
    /// every row put, to `finish`; and how its rows are held narrowed.
    Tape(Box<super::extsort::ExtSort>, Option<(Narrow, Vec<SortKey>)>),
}

/// A bounded tuplesort (`bound` > 0: a LIMIT above) of the input's rows, read a row at a
/// time, as tuplesort.c's puttuple_common runs it. While every tuple is in memory
/// (TSS_INITIAL) its memory is counted as PostgreSQL counts it (`SortMem::put_bounded`,
/// `ExtSort::bounded_sizes`), and that decides what the sort becomes:
/// - the bounded heap (`pgsort::Bounded`), once more than twice the bound came, or more than
///   the bound when memory ran out: only the rows that may still be among the first `bound`
///   are kept from there, and `heap` is set, which lets a parallel scan's workers below
///   drop rows that heap would discard (`TopWish`);
/// - a sort on tape of all the rows, when memory ran out (or the tuple array could grow no
///   more) at the bound's worth of tuples or fewer: the bound doesn't fit work_mem, and
///   PostgreSQL's rows of equal keys then come in its merge's order;
/// - a quicksort of all the rows, when the input ended first.
///
/// EXPLAIN ANALYZE's memory is tuplesort's count at the end: the tuple array as it had
/// grown, the tuples kept, and those make_bounded_heap replaced at the heap's top without
/// freeing them (`pgsort::Gone::Leaked`); a sort of one by-reference column's datums, which
/// counts nothing for a datum coming and its chunk for one freed, ends below nothing, and
/// PostgreSQL then shows "still in progress" and 0 kB.
#[allow(clippy::too_many_arguments)]
fn sort_input_bounded(
    input: &mut BoxNode,
    keys: &[SortKey],
    types: &[crate::types::DataType],
    mask: Option<&Vec<bool>>,
    need: Option<&[bool]>,
    bound: usize,
    heap: &std::sync::atomic::AtomicBool,
    ctx: &ExecCtx,
) -> Result<BoundedSort> {
    use super::extsort::SortMethod;
    use super::pgsort::Gone;
    // (A row's keys, the row, and what tuplesort gives back when it frees its tuple.)
    type Item = (Vec<Value>, Row, u32);
    let bp = bpchar_keys(keys);
    let any_bp = bp.iter().any(|&b| b);
    let mut f = |a: &Item, b: &Item| -> Result<Ordering> {
        for (i, k) in keys.iter().enumerate() {
            let o = if any_bp { compare_as(&a.0[i], &b.0[i], k, bp[i], ctx)? } else { compare_plain(&a.0[i], &b.0[i], k, ctx)? };
            match o {
                Ordering::Equal => {}
                o => return Ok(o),
            }
        }
        Ok(Ordering::Equal)
    };
    let mut cmp = super::pgsort::Cmp::new(&mut f);
    let mut sort = super::pgsort::Bounded::new(bound);
    // (The key vector of a row discarded at once serves the next.)
    let mut spare = Vec::with_capacity(keys.len());
    // The sort as it would go to tape, for its tuples' sizes; how it would hold its rows
    // narrowed; and TSS_INITIAL's count. Made at the first row.
    let mut probe: Option<(super::extsort::ExtSort, Option<(Narrow, Vec<SortKey>)>, super::workmem::SortMem)> = None;
    let mut initial = true;
    // (Tuples sized after the heap is made only for EXPLAIN ANALYZE's memory.)
    let counted = ctx.instr.borrow().is_some();
    let (mut array, mut leaked, mut freed) = (0i64, 0i64, 0i64);
    let mut tape = false;
    while let Some(mut r) = input.next(ctx)? {
        ctx.check()?;
        let mut key: Vec<Value> = std::mem::take(&mut spare);
        key.clear();
        let mut chunk = 0u32;
        let mut charge = 0i64;
        if initial || counted {
            let (sizer, ..) = probe.get_or_insert_with(|| {
                let narrow = narrow_sort(need, r.len(), keys);
                let s = super::extsort::ExtSort::new(keys, types.to_vec(), mask.cloned(), narrow.as_ref(), false, ctx).bounded();
                (s, narrow, super::workmem::SortMem::new(super::workmem::work_mem(ctx)))
            });
            // (The keys that aren't columns are evaluated once: after the row for its size,
            // and from there into its key.)
            let len = r.len();
            sizer.extend(&mut r, ctx)?;
            let mut at = len;
            for (i, k) in keys.iter().enumerate() {
                key.push(if sizer.is_appended(i) {
                    at += 1;
                    r[at - 1].clone()
                } else {
                    eval(&k.expr, &r, ctx)?
                });
            }
            let (c, free) = sizer.bounded_sizes(&r, ctx);
            r.truncate(len);
            charge = c;
            chunk = free.clamp(0, u32::MAX as i64) as u32;
        } else {
            for k in keys {
                key.push(eval(&k.expr, &r, ctx)?);
            }
        }
        if initial {
            let Some((.., mem)) = &mut probe else { unreachable!("the probe is made at the first row") };
            let put = mem.put_bounded(charge, bound);
            sort.push_initial((key, r, chunk));
            match put {
                Some(false) => {}
                Some(true) => {
                    tape = true;
                    break;
                }
                None => {
                    initial = false;
                    array = mem.array();
                    sort.heapify(&mut cmp, &mut |t, g| match g {
                        Gone::Leaked => leaked += t.2 as i64,
                        Gone::Freed => freed += t.2 as i64,
                    });
                    heap.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            continue;
        }
        let back = match counted {
            true => sort.put_seen((key, r, chunk), &mut cmp, &mut |t, _| freed += t.2 as i64),
            false => sort.put((key, r, chunk), &mut cmp),
        };
        if let Some((k, _, c)) = back {
            freed += c as i64;
            spare = k;
        }
    }
    if tape {
        let Some((mut s, narrow, _)) = probe else { unreachable!("the probe is made at the first row") };
        if let Some(e) = cmp.err {
            return Err(e);
        }
        // The rows so far, each with the keys evaluated for it, as the sort on tape takes
        // them: its own count reaches the same tuple and writes its first run there.
        let n = narrow.as_ref().map(|(n, _)| n);
        for (key, mut row, _) in sort.into_initial() {
            for (i, v) in key.into_iter().enumerate() {
                if s.is_appended(i) {
                    row.push(v);
                }
            }
            s.put_extended(row, n, ctx)?;
        }
        while let Some(r) = input.next(ctx)? {
            ctx.check()?;
            s.put(r, n, ctx)?;
        }
        return Ok(BoundedSort::Tape(Box::new(s), narrow));
    }
    // (Rows a parallel scan's workers dropped: the heap was in use, and would have
    // discarded them.)
    sort.skip(input.take_skipped());
    let heaped = sort.is_heap();
    let sorted = sort.finish(&mut cmp);
    if let Some(e) = cmp.err {
        return Err(e);
    }
    let stats = match (&probe, heaped) {
        // (No row: the tuple array as it starts.)
        (None, _) => (SortMethod::Quicksort, super::workmem::SortMem::new(super::workmem::work_mem(ctx)).used()),
        (Some((.., mem)), false) => (SortMethod::Quicksort, mem.used()),
        (Some((s, ..)), true) => {
            let used = match s.is_datum() {
                true => array - freed,
                false => array + leaked + sorted.iter().map(|t| t.2 as i64).sum::<i64>(),
            };
            // (tuplesort_updatemax records a count only when it is above the last one,
            // nothing at first: a count that ended at or below nothing leaves the sort
            // "still in progress", 0 kB.)
            match used > 0 {
                true => (SortMethod::TopN, used),
                false => (SortMethod::None, 0),
            }
        }
    };
    let stats = (stats.0, (stats.1.max(0) as u64).div_ceil(1024));
    Ok(BoundedSort::Mem(sorted.into_iter().map(|(_, r, _)| r).collect(), stats))
}

/// An Incremental Sort: a Sort whose input is sorted on its first `presorted` keys
/// already (`SortNode::boxed`). Its rows go up a sorted batch at a time as
/// ExecIncrementalSort gives them (`pgsort::IncrSort`: at least 32 rows to the end of a prefix
/// group, or one prefix group), the input read only as far as the next batch needs, so it
/// holds one batch, not its whole output. `key`: the node's, for EXPLAIN ANALYZE's counts of
/// its sorts.
struct IncrSortNode {
    input: BoxNode,
    keys: Vec<SortKey>,
    presorted: usize,
    key: usize,
    started: bool,
    sorter: super::pgsort::IncrSort<(Vec<Value>, Row), true>,
    batch: std::vec::IntoIter<(Vec<Value>, Row)>,
    /// A prefix group past work_mem sorted as tuplesort sorts it then (`IncrSpill`).
    spill: Option<Box<IncrSpill>>,
    /// Its tuples' column types and the columns they have (None: all), to count the sorts'
    /// memory under EXPLAIN ANALYZE (`pgsort::IncrMem`); None: a sort nothing shows.
    tup: Option<(Vec<crate::types::DataType>, Option<Vec<bool>>)>,
    /// A node with a bound: whether its sorts must be run by their memory as tuplesort runs
    /// them (`pgsort::Exact`). Not when no sort of it can go to tape or make its heap before
    /// twice its bound (`bounded_heap_sure` of its fixed-width tuples) and nothing shows
    /// their memory: the sorts by their counts alone are those then. Decided at the first
    /// batch.
    exact: Option<bool>,
    /// The most bytes one of its tuples can be where they are of fixed widths
    /// (`bounded_tuple_max`), found with `exact`: a sort of so few of them that they fit
    /// whatever they are runs by its count (`pgsort::Exact::sure`).
    tuple_max: Option<i64>,
    /// The most disk a full sort and a prefix group's sort of a node with a bound took so
    /// far (kB): tuplesort_get_stats of every later sort of that tuplesort is its.
    disk: [u64; 2],
}

/// The most rows a full sort of an Incremental Sort holds (DEFAULT_MAX_FULL_SORT_GROUP_SIZE
/// and the one that takes it past).
const MAX_FULL_SORT_ROWS: usize = 65;

/// An Incremental Sort's prefix groups past work_mem (not with a bound): a group is counted
/// as tuplesort counts its tuples once it has `FIRST` rows, then at checkpoints as it grows
/// (`IncrSort::check_at`); past work_mem, its rows and the rest of it go to an ExtSort (runs
/// on disk, read back merged: "external merge"), read as its batch.
struct IncrSpill {
    types: Vec<crate::types::DataType>,
    mask: Option<Vec<bool>>,
    /// The group counted (`IncrSort`'s number of it), its rows counted so far.
    group: u64,
    counted: usize,
    mem: super::workmem::SortMem,
    /// The prefix sorts' tuplesort_get_stats on disk so far (maxSpace, kB): every later
    /// prefix group shows it.
    disk_kb: u64,
    /// The spilled group's sorted rows.
    out: Option<super::extsort::Sorted>,
}

impl IncrSpill {
    const FIRST: usize = 1024;
}

impl IncrSortNode {
    /// The next batch, sorted (empty at the end).
    #[inline(never)]
    fn fill(&mut self, ctx: &ExecCtx) -> Result<()> {
        if !self.started {
            self.started = true;
            // (tuplesort_begin_heap's checks of its keys, as SortNode makes them.)
            if self.keys.iter().any(|k| k.using.as_ref().is_some_and(|u| crate::sql::binder::is_indeterminate(u))) {
                return Err(Error::new(
                    code::INDETERMINATE_COLLATION,
                    "could not determine which collation to use for string comparison",
                )
                .hint("Use the COLLATE clause to set the collation explicitly."));
            }
            if let Some(e) = self.keys.iter().find_map(|k| missing_sort_support(&k.expr.ty(), ctx)) {
                return Err(e);
            }
        }
        let (keys, input, presorted) = (&self.keys, &mut self.input, self.presorted);
        let mut read_err: Option<crate::error::Error> = None;
        let mut keyed = std::iter::from_fn(|| {
            if read_err.is_some() {
                return None;
            }
            let r = (|| -> Result<Option<(Vec<Value>, Row)>> {
                let Some(r) = input.next(ctx)? else { return Ok(None) };
                ctx.check()?;
                Ok(Some((key_values(keys, &r, ctx)?, r)))
            })();
            match r {
                Ok(x) => x,
                Err(e) => {
                    read_err = Some(e);
                    None
                }
            }
        });
        let cmp_range = |a: &(Vec<Value>, Row), b: &(Vec<Value>, Row), from: usize, to: usize| {
            for (i, k) in keys.iter().enumerate().take(to).skip(from) {
                match compare_values(&a.0[i], &b.0[i], k, ctx)? {
                    Ordering::Equal => {}
                    o => return Ok(o),
                }
            }
            Ok(Ordering::Equal)
        };
        let n = keys.len();
        let mut full = |a: &(Vec<Value>, Row), b: &(Vec<Value>, Row)| cmp_range(a, b, 0, n);
        let mut suffix = |a: &(Vec<Value>, Row), b: &(Vec<Value>, Row)| cmp_range(a, b, presorted, n);
        let mut err = None;
        let mut same = |a: &(Vec<Value>, Row), b: &(Vec<Value>, Row)| match cmp_range(a, b, 0, presorted) {
            Ok(o) => o == Ordering::Equal,
            Err(e) => {
                err.get_or_insert(e);
                true
            }
        };
        let mut cf = super::pgsort::Cmp::new(&mut full);
        let mut cs = super::pgsort::Cmp::new(&mut suffix);
        let mut stats = super::pgsort::IncrStats::default();
        // (Under EXPLAIN ANALYZE: each sort's memory, from its tuples' lengths.)
        let tup = self.tup.as_ref().filter(|_| ctx.instrumented());
        let len = tup.map(|(types, mask)| {
            move |t: &(Vec<Value>, Row)| super::workmem::minimal_tuple_len_of(&t.1, types, mask.as_deref(), ctx)
        });
        if len.is_some() {
            self.sorter.mem.allowed = super::workmem::work_mem(ctx);
        }
        let len = len.as_ref().map(|f| f as &dyn Fn(&(Vec<Value>, Row)) -> i64);
        // A node with a bound: its sorts as tuplesort runs them, by their tuples' memory.
        let bound = self.sorter.bound();
        let exact = match (self.exact, bound, &self.tup) {
            (Some(e), ..) => e,
            (None, Some(b), Some((types, mask))) => {
                self.tuple_max = bounded_tuple_max(types, mask.as_deref(), keys);
                let sure = self
                    .tuple_max
                    .is_some_and(|l| super::workmem::bounded_heap_sure(super::workmem::work_mem(ctx), b.max(MAX_FULL_SORT_ROWS), l));
                *self.exact.insert(ctx.instrumented() || !sure)
            }
            _ => *self.exact.insert(false),
        };
        let allowed = if exact { super::workmem::work_mem(ctx) } else { 0 };
        // (A sort of fixed-width tuples that fit whatever they are, when nothing shows its
        // memory: as many as `n` with their array in half of work_mem.)
        let tuple_max = self.tuple_max.filter(|_| exact && !ctx.instrumented());
        let fits = move |n: usize| tuple_max.is_some_and(|l| super::workmem::bounded_heap_sure(allowed, n / 2, l));
        // (Sized as the sort tuple a Sort of these keys holds, `ExtSort::bounded_sizes`: made
        // for the first sort that sizes its tuples.)
        let sizer = std::cell::OnceCell::new();
        let tup = &self.tup;
        let sizes = |t: &(Vec<Value>, Row)| -> (i64, i64) {
            let s = sizer.get_or_init(|| match (exact, tup) {
                (true, Some((types, mask))) => {
                    Some(super::extsort::ExtSort::new(keys, types.clone(), mask.clone(), None, false, ctx).bounded())
                }
                _ => None,
            });
            let Some(s) = s else { return (0, 0) };
            if !(0..keys.len()).any(|i| s.is_appended(i)) {
                return s.bounded_sizes(&t.1, ctx);
            }
            let mut row = t.1.clone();
            for (i, v) in t.0.iter().enumerate() {
                if s.is_appended(i) {
                    row.push(v.clone());
                }
            }
            s.bounded_sizes(&row, ctx)
        };
        let mut tape_err: Option<crate::error::Error> = None;
        // A sort gone to tape: an ExtSort of its rows with the keys evaluated for them, read
        // back whole (a batch is what the node holds anyway).
        let mut tape = |rows: Vec<(Vec<Value>, Row)>, g: usize| -> Option<(Vec<(Vec<Value>, Row)>, u64)> {
            let (types, mask) = self.tup.as_ref()?;
            let r = (|| -> Result<(Vec<(Vec<Value>, Row)>, u64)> {
                let mut es = super::extsort::ExtSort::new(keys, types.clone(), mask.clone(), None, false, ctx).bounded();
                for (k, mut r) in rows {
                    for (i, v) in k.into_iter().enumerate() {
                        if es.is_appended(i) {
                            r.push(v);
                        }
                    }
                    es.put_extended(r, None, ctx)?;
                }
                let (mut out, method, kb) = es.finish(ctx)?;
                let mut sorted = Vec::new();
                while let Some(r) = out.next(ctx)? {
                    ctx.check()?;
                    // (A full sort's rows may be moved to a prefix group's sort, which
                    // compares their keys; a prefix group's are only given out.)
                    let k = if g == 0 { key_values(keys, &r, ctx)? } else { Vec::new() };
                    sorted.push((k, r));
                }
                Ok((sorted, if method.on_disk() { kb } else { 0 }))
            })();
            match r {
                Ok(x) => Some(x),
                Err(e) => {
                    tape_err = Some(e);
                    None
                }
            }
        };
        if exact {
            self.sorter.mem.allowed = allowed;
        }
        let mut ex = super::pgsort::Exact { sizes: &sizes, tape: &mut tape, sure: tuple_max.is_some().then_some(&fits) };
        let batch = self.sorter.next_batch(&mut keyed, &mut cf, &mut cs, &mut same, &mut stats, len, exact.then_some(&mut ex));
        if let Some(e) = read_err.or(err).or(cf.err).or(cs.err).or(tape_err) {
            return Err(e);
        }
        for g in 0..2 {
            self.disk[g] = self.disk[g].max(stats.disk_max[g]);
        }
        // (After a sort on disk, tuplesort_get_stats of every later one of that tuplesort
        // is its.)
        let disk = [self.disk[0], self.disk[1].max(self.spill.as_ref().map_or(0, |s| s.disk_kb))];
        ctx.count(self.key, |st| {
            for (g, &disk_kb) in disk.iter().enumerate() {
                st.incr.groups[g] += stats.groups[g];
                if disk_kb > 0 {
                    st.incr.methods[g] |= 8;
                    st.incr.disk_groups[g] += stats.groups[g];
                    st.incr.disk_total[g] += disk_kb * stats.groups[g];
                    st.incr.disk_max[g] = st.incr.disk_max[g].max(disk_kb);
                    continue;
                }
                st.incr.methods[g] |= stats.methods[g];
                st.incr.kept_total[g] += stats.kept_total[g];
                st.incr.kept_max[g] = st.incr.kept_max[g].max(stats.kept_max[g]);
                st.incr.mem_total[g] += stats.mem_total[g];
                st.incr.mem_max[g] = st.incr.mem_max[g].max(stats.mem_max[g]);
            }
        });
        if batch.is_none()
            && let Some(sp) = &mut self.spill
            && let Some((rows, group)) = self.sorter.paused()
        {
            // A prefix group at a checkpoint: counted on from where the last count stopped.
            if sp.group != group {
                sp.group = group;
                sp.counted = 0;
                sp.mem = super::workmem::SortMem::new(super::workmem::work_mem(ctx));
            }
            let mut past = false;
            for (_, r) in &rows[sp.counted..] {
                let len = super::workmem::minimal_tuple_len_of(r, &sp.types, sp.mask.as_deref(), ctx);
                if sp.mem.put(super::workmem::maxalign(len)) {
                    past = true;
                    break;
                }
            }
            let n = rows.len();
            sp.counted = n;
            if past {
                return self.spill_group(ctx);
            }
            // (The next checkpoint: half the room left at the rows' average size.)
            let used = sp.mem.used().max(1) as usize;
            let room = (sp.mem.allowed as usize).saturating_sub(used);
            self.sorter.check_at = n + (room / (2 * used.div_ceil(n.max(1)))).max(32);
            return self.fill(ctx);
        }
        self.batch = batch.unwrap_or_default().into_iter();
        Ok(())
    }

    /// A prefix group past work_mem: its rows so far and the rest of it (to the next group's
    /// first row) sorted by an ExtSort, as the prefix tuplesort sorts it past work_mem; the
    /// sorter goes on at the next group.
    #[inline(never)]
    fn spill_group(&mut self, ctx: &ExecCtx) -> Result<()> {
        let sp = self.spill.as_mut().expect("spilling");
        let rows = self.sorter.take_prefix();
        let mut es = super::extsort::ExtSort::new(&self.keys, sp.types.clone(), sp.mask.clone(), None, false, ctx);
        let first: Vec<Value> = rows.first().map(|r| r.0[..self.presorted].to_vec()).unwrap_or_default();
        let mut n = rows.len() as u64;
        for (_, r) in rows {
            es.put(r, None, ctx)?;
        }
        let next = loop {
            let Some(r) = self.input.next(ctx)? else { break None };
            ctx.check()?;
            let k = key_values(&self.keys, &r, ctx)?;
            let mut same = true;
            for (i, key) in self.keys.iter().enumerate().take(self.presorted) {
                if compare_values(&first[i], &k[i], key, ctx)? != Ordering::Equal {
                    same = false;
                    break;
                }
            }
            if !same {
                break Some((k, r));
            }
            n += 1;
            es.put(r, None, ctx)?;
        };
        let (out, method, kb) = es.finish(ctx)?;
        self.sorter.resume(next);
        if method.on_disk() {
            sp.disk_kb = sp.disk_kb.max(kb);
        }
        let disk_kb = sp.disk_kb;
        ctx.count(self.key, |st| {
            st.incr.groups[1] += 1;
            if disk_kb > 0 {
                st.incr.methods[1] |= 8;
                st.incr.disk_groups[1] += 1;
                st.incr.disk_total[1] += disk_kb;
                st.incr.disk_max[1] = st.incr.disk_max[1].max(disk_kb);
            } else {
                st.incr.methods[1] |= 2;
                st.incr.kept_total[1] += n;
                st.incr.kept_max[1] = st.incr.kept_max[1].max(n);
            }
        });
        sp.out = Some(out);
        self.batch = Vec::new().into_iter();
        Ok(())
    }
}

impl Node for IncrSortNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some((_, r)) = self.batch.next() {
            return Ok(Some(r));
        }
        if let Some(out) = self.spill.as_mut().and_then(|s| s.out.as_mut()) {
            if let Some(r) = out.next(ctx)? {
                return Ok(Some(r));
            }
            self.spill.as_mut().unwrap().out = None;
        }
        self.fill(ctx)?;
        if let Some(out) = self.spill.as_mut().and_then(|s| s.out.as_mut()) {
            return out.next(ctx);
        }
        Ok(self.batch.next().map(|(_, r)| r))
    }
}

/// FinishSortSupportFunction's error for a sort key of made type `ty` whose ordering
/// operator's btree family has no comparison function (FUNCTION 1) for it.
fn missing_sort_support(ty: &crate::types::DataType, ctx: &ExecCtx) -> Option<Error> {
    let crate::types::DataType::Base(b) = ty else {
        return None;
    };
    let fam = ctx.catalog().sort_support_missing(b.oid)?;
    Some(crate::error::internal(format!(
        "missing support function 1({},{}) in opfamily {fam}",
        b.oid, b.oid
    )))
}

struct SortNode {
    input: Option<BoxNode>,
    keys: Vec<SortKey>,
    out: super::extsort::Sorted,
    /// The input's column types (what tuplesort counts its tuples by), and the columns
    /// read above (PostgreSQL's plan has the others as NULLs).
    types: Vec<crate::types::DataType>,
    mask: Option<Vec<bool>>,
    /// tuplesort_set_bound: the rows a LIMIT above wants.
    bound: Option<usize>,
    /// An Incremental Sort: the leading keys the input is sorted on already.
    presorted: usize,
    /// The plan node's address (EXPLAIN ANALYZE's key).
    key: usize,
    /// The input columns read above the sort and by its keys (None: all).
    need: Option<Box<[bool]>>,
    /// The full sort held its rows narrowed to `need` (`Narrow`; its keys over them): they
    /// come out widened.
    narrow: Option<(Narrow, Vec<SortKey>)>,
    /// The tuple PostgreSQL's Sort holds, where the node above said (`ExecCtx::sort_target`).
    target: Option<Rc<[Expr]>>,
    /// Its input's plan (a plan's Sort): read when its tuple is one column, for whether that
    /// column's values are an expression's (`column_made`).
    below: Option<Arc<Plan>>,
}

/// Whether column `col` of `plan`'s rows is an expression's result computed since a tuple was
/// last formed: through projections that move it and nodes that pass rows on it is what it
/// was below; a scan's column, and anything a node holds in tuples it forms (a join's, an
/// aggregation's, a materialized set's, a sort of two columns or more), is not. A sort of
/// one such column counts its varlena with a four-byte header (`ExtSort::made_datum`):
/// PostgreSQL 18.6, by its Sort's Disk.
pub(super) fn column_made(plan: &Plan, col: usize) -> bool {
    match plan {
        Plan::Project { input, exprs } => match exprs.get(col) {
            Some(Expr::Col(i, _)) => column_made(input, *i),
            Some(_) => true,
            None => false,
        },
        Plan::Filter { input, .. } | Plan::Limit { input, .. } | Plan::Barrier { input, .. } => column_made(input, col),
        // (A sort of one column below is a sort of datums too: they go on as they came.)
        Plan::Sort { input, .. } => crate::sql::paths::analyzejoins::col_types(input).len() == 1 && column_made(input, col),
        // (An aggregate's results after its group keys, which come from tuples it holds; a
        // window's function columns after its input's, which come from its tuplestore; a
        // set-returning function's rows; a VALUES list's expressions: all computed.)
        Plan::Agg { groups, .. } => col >= groups.len(),
        Plan::Window { input, .. } => col >= crate::sql::paths::analyzejoins::col_types(input).len(),
        Plan::ProjectSet { .. } | Plan::Values { .. } => true,
        // (An Append gives its children's rows as they are: made when every child's is.)
        Plan::Append { inputs, .. } => !inputs.is_empty() && inputs.iter().all(|p| column_made(p, col)),
        _ => false,
    }
}

/// Rows held with only the columns read of them: a full sort's (the columns read above it
/// and its keys) and a hash join's inner rows (its output's, condition's and keys'). The
/// others are NULL in what the node gives out anyway (`need`); a row of a wide join (q10's
/// sort holds 37 columns, 9 of them read) took 32 bytes a column.
pub(super) struct Narrow {
    /// The columns kept, in order.
    cols: Box<[u32]>,
    width: usize,
}

impl Narrow {
    /// For rows of `width` columns: None when too few columns would go (the copies cost
    /// more than they save).
    pub(super) fn of(need: &[bool], width: usize) -> Option<Narrow> {
        Narrow::dropping(need, width, 4)
    }

    /// `of` when at least `min` columns would go.
    pub(super) fn dropping(need: &[bool], width: usize, min: usize) -> Option<Narrow> {
        let cols: Box<[u32]> = (0..width).filter(|&i| need.get(i).copied().unwrap_or(false)).map(|i| i as u32).collect();
        (width - cols.len() >= min.max(1)).then_some(Narrow { cols, width })
    }

    /// For rows of the columns `need` marks alone, however few it leaves out.
    pub(super) fn keeping(need: &[bool]) -> Narrow {
        let cols: Box<[u32]> = (0..need.len()).filter(|&i| need[i]).map(|i| i as u32).collect();
        Narrow { cols, width: need.len() }
    }

    /// The columns a narrowed row keeps.
    pub(super) fn kept(&self) -> usize {
        self.cols.len()
    }

    /// Column `i`'s place in a narrowed row.
    pub(super) fn place(&self, i: usize) -> Option<usize> {
        self.cols.binary_search(&(i as u32)).ok()
    }

    /// Each column's place in a narrowed row (`u32::MAX`: not kept).
    pub(super) fn places(&self) -> Box<[u32]> {
        let mut m = vec![u32::MAX; self.width];
        for (p, &c) in self.cols.iter().enumerate() {
            m[c as usize] = p as u32;
        }
        m.into()
    }

    /// `e` over the narrowed rows, when every column it reads is kept.
    pub(super) fn expr(&self, e: &Expr) -> Option<Expr> {
        if let Expr::Col(i, t) = e {
            return Some(Expr::Col(self.place(*i)?, t.clone()));
        }
        let mut read = Vec::new();
        if !super::need::mark(e, &mut read) || read.iter().enumerate().any(|(i, &r)| r && self.place(i).is_none()) {
            return None;
        }
        Some(e.clone().remap_cols(&|i| self.place(i).unwrap_or(usize::MAX)))
    }

    pub(super) fn shrink(&self, mut r: Row) -> Row {
        debug_assert_eq!(r.len(), self.width);
        self.cols.iter().map(|&c| std::mem::replace(&mut r[c as usize], Value::Null)).collect()
    }

    fn widen(&self, r: Row) -> Row {
        let mut out = vec![Value::Null; self.width];
        for (v, &c) in r.into_iter().zip(&*self.cols) {
            out[c as usize] = v;
        }
        out
    }
}

/// How a full sort holds rows of `width` columns: narrowed (`Narrow`, its keys over the
/// narrowed rows) when `need` leaves enough columns out.
fn narrow_sort(need: Option<&[bool]>, width: usize, keys: &[SortKey]) -> Option<(Narrow, Vec<SortKey>)> {
    need.and_then(|n| Narrow::of(n, width)).and_then(|n| {
        let keys = keys
            .iter()
            .map(|k| Some(SortKey { expr: n.expr(&k.expr)?, ..k.clone() }))
            .collect::<Option<Vec<_>>>()?;
        Some((n, keys))
    })
}

/// The rows of a sort run to its end (`sort_all`), put back in their columns' places when
/// held in another order.
struct SortedNode {
    out: super::extsort::Sorted,
    /// The input's column of each held column, and the input's width.
    held: Option<(Vec<usize>, usize)>,
}

impl Node for SortedNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        Ok(match (self.out.next(ctx)?, &self.held) {
            (Some(r), Some((cols, width))) => {
                let mut out = vec![Value::Null; *width];
                for (v, &c) in r.into_iter().zip(cols) {
                    out[c] = v;
                }
                Some(out)
            }
            (r, _) => r,
        })
    }
}

/// `input`'s rows (of columns `types`) sorted by `keys` as the Sort PostgreSQL's plan has below
/// a grouping runs (tuplesort: in memory within work_mem, else runs on disk merged as they are
/// read), for the grouping's DISTINCT / ORDER BY aggregates. `held`: the input columns the
/// grouping reads, in the order its input's target list has them (what PostgreSQL's sort tuple
/// holds, which its memory and runs count): the rows are held with those alone. None: whole.
pub(super) fn sort_all(
    input: BoxNode,
    keys: &[SortKey],
    types: Vec<crate::types::DataType>,
    held: Option<Vec<usize>>,
    counted: Option<usize>,
    ctx: &ExecCtx,
) -> Result<BoxNode> {
    sort_counted(input, keys, types, held, None, counted, ctx)
}

/// `sort_all` of a sort whose tuple PostgreSQL's plan lists as `target` (expressions, each a
/// column or one of `keys`: `ExtSort::layout`; over the input's row, and the same over a row
/// of the `held` columns): what its tuplesort counts of a tuple, and so when it leaves
/// work_mem, follow that list.
pub(super) fn sort_all_as(
    input: BoxNode,
    keys: &[SortKey],
    types: Vec<crate::types::DataType>,
    held: Option<Vec<usize>>,
    target: Option<&(Vec<Expr>, Vec<Expr>)>,
    counted: Option<usize>,
    ctx: &ExecCtx,
) -> Result<BoxNode> {
    sort_counted(input, keys, types, held, target, counted, ctx)
}

/// `sort_all`, its tuplesort's figures EXPLAIN ANALYZE's for instrumentation key `counted`.
fn sort_counted(
    mut input: BoxNode,
    keys: &[SortKey],
    types: Vec<crate::types::DataType>,
    held: Option<Vec<usize>>,
    target: Option<&(Vec<Expr>, Vec<Expr>)>,
    counted: Option<usize>,
    ctx: &ExecCtx,
) -> Result<BoxNode> {
    let width = types.len();
    let mut place = vec![usize::MAX; width];
    let held = held.filter(|cols| {
        cols.iter().enumerate().all(|(p, &c)| c < width && std::mem::replace(&mut place[c], p) == usize::MAX)
    });
    // (The keys over the held rows, when every column they read is held.)
    let held_keys: Option<Vec<SortKey>> = held.as_ref().and_then(|_| {
        keys.iter()
            .map(|k| {
                let mut read = Vec::new();
                (super::need::mark(&k.expr, &mut read)
                    && read.iter().enumerate().all(|(i, &r)| !r || place.get(i).is_some_and(|&p| p != usize::MAX)))
                .then(|| SortKey { expr: k.expr.clone().remap_cols(&|i| place[i]), ..k.clone() })
            })
            .collect()
    });
    let held = held.filter(|_| held_keys.is_some());
    // Every row is read, in order: a sequential scan's from its chunks (`read_in_chunks`),
    // made of the held columns alone where those are in the table's order (`picked`: the
    // scan says so by the rows' length).
    let mut picked = false;
    match &held {
        Some(cols) if !cols.is_empty() && cols.len() < width && cols.windows(2).all(|w| w[0] < w[1]) => {
            let c = super::Computed { proj: Some(cols.iter().map(|&c| c as u32).collect()), whole: true, ..Default::default() };
            match input.compute_in_workers(c, ctx)? {
                Some(w) => picked = w == cols.len(),
                None => read_in_chunks(&mut input, ctx)?,
            }
        }
        _ => read_in_chunks(&mut input, ctx)?,
    }
    let mut sort: Option<super::extsort::ExtSort> = None;
    let mut fits = false;
    while let Some(mut r) = input.next(ctx)? {
        ctx.check()?;
        let s = match &mut sort {
            Some(s) => s,
            None => {
                // (Rows of another width than the plan's types: held whole.)
                fits = held.is_some() && (picked || r.len() == width);
                let s = sort.insert(match (fits, &held, &held_keys) {
                    (true, Some(cols), Some(k)) => {
                        let t = cols.iter().map(|&c| types[c].clone()).collect();
                        super::extsort::ExtSort::new(k, t, None, None, false, ctx)
                    }
                    _ => super::extsort::ExtSort::new(keys, types.clone(), None, None, false, ctx),
                });
                // (The tuple as the plan's target list has it, over the rows as they are held.)
                if let Some((whole, over_held)) = target {
                    s.layout(if fits { over_held } else { whole });
                }
                s
            }
        };
        if fits && !picked && let Some(cols) = &held {
            r = cols.iter().map(|&c| std::mem::replace(&mut r[c], Value::Null)).collect();
        }
        s.put(r, None, ctx)?;
    }
    let Some(sort) = sort else { return Ok(Box::new(VecNode::new(Vec::new()))) };
    let (out, method, kb) = sort.finish(ctx)?;
    if let Some(key) = counted
        && let Some(instr) = ctx.instr.borrow().as_ref()
    {
        instr.update(key, |s| s.sort = Some((method, kb)));
    }
    Ok(Box::new(SortedNode { out, held: if fits { held.map(|c| (c, width)) } else { None } }))
}

/// Sort a single integer column for aggregates that read just this
/// column. A scan returning stored batches supplies missing attributes
/// (rows written before ADD COLUMN) before we pick the column.
#[inline(never)]
pub(super) fn sort_stored_column(
    input: &mut BoxNode,
    col: usize,
    key: &SortKey,
    ctx: &ExecCtx,
) -> Result<Option<BoxNode>> {
    let ty = key.expr.ty();
    let key = SortKey { expr: Expr::Col(0, ty.clone()), ..key.clone() };
    let mut sort = super::extsort::ExtSort::new(&[key], vec![ty], None, None, false, ctx);
    if !sort.begin_stored_datums() || !input.stored_rows_picked(ctx)? {
        return Ok(None);
    }
    while let Some(b) = input.next_stored_batch(ctx)? {
        for data in b.rows() {
            sort.put_integer_column(data, col, ctx)?;
        }
    }
    Ok(Some(Box::new(SortedNode { out: sort.finish(ctx)?.0, held: None })))
}

/// The rows read before, then the rest of `input`'s.
pub(super) struct PrefixNode {
    pub(super) rows: std::vec::IntoIter<Row>,
    pub(super) input: Option<BoxNode>,
}

impl Node for PrefixNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(r) = self.rows.next() {
            return Ok(Some(r));
        }
        let Some(input) = self.input.as_mut() else { return Ok(None) };
        let r = input.next(ctx)?;
        if r.is_none() {
            self.input = None;
        }
        Ok(r)
    }
}

/// `input`'s rows, sorted on its first `presorted` keys already, sorted on `keys` as an
/// Incremental Sort sorts them (`IncrSortNode`), not counted for EXPLAIN ANALYZE: a window's
/// past work_mem (`window::Chain`).
pub(super) fn incremental_sort(input: BoxNode, keys: Vec<SortKey>, presorted: usize) -> BoxNode {
    Box::new(IncrSortNode {
        input: super::widths::in_order(input, "an Incremental Sort's input", &keys[..presorted]),
        keys,
        presorted,
        key: 0,
        started: false,
        sorter: super::pgsort::IncrSort::new(None),
        batch: Vec::new().into_iter(),
        spill: None,
        tup: None,
        exact: None,
        tuple_max: None,
        disk: [0; 2],
    })
}

/// `input`'s rows (of columns `types`), sorted on its first `presorted` keys already, sorted on
/// `keys` by the Incremental Sort PostgreSQL's plan has below a grouping (`IncrSortNode`: a
/// batch at a time, as the grouping reads them; a prefix group past work_mem on disk).
/// `held`: the columns the grouping reads (what PostgreSQL's sort tuple holds, which its
/// memory counts; None: all). `counted`: EXPLAIN ANALYZE's key for its sorts' figures; the
/// rows it returns are counted at the key after it (EXPLAIN shows the sort with its input's
/// key, `ExNode::counted_at`).
pub(super) fn sort_presorted(
    input: BoxNode,
    keys: &[SortKey],
    types: Vec<crate::types::DataType>,
    held: Option<Vec<usize>>,
    presorted: usize,
    counted: Option<usize>,
    ctx: &ExecCtx,
) -> BoxNode {
    let mask = held.map(|cols| (0..types.len()).map(|i| cols.contains(&i)).collect());
    let sorted = sort_presorted_node(input, keys, types, mask, presorted, counted);
    match counted {
        Some(k) => {
            ctx.count(k + 1, |s| s.loops += 1);
            Box::new(CountedRows { input: sorted, key: k + 1 })
        }
        None => sorted,
    }
}

/// The key EXPLAIN gives the node it shows for `p`: a scan's own under the projections of its
/// columns, which it shows as the scan's target list.
pub(super) fn shown_key(p: &Arc<Plan>) -> usize {
    let mut q = p;
    while let Plan::Project { input, .. } = &**q {
        q = input;
    }
    Arc::as_ptr(if matches!(**q, Plan::Scan(_)) { q } else { p }) as usize
}

/// A node's rows counted for EXPLAIN ANALYZE under `key` as they are read (`sort_presorted`).
struct CountedRows {
    input: BoxNode,
    key: usize,
}

impl Node for CountedRows {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let r = self.input.next(ctx)?;
        if r.is_some() {
            ctx.count(self.key, |s| s.rows += 1);
        }
        Ok(r)
    }
}

fn sort_presorted_node(
    input: BoxNode,
    keys: &[SortKey],
    types: Vec<crate::types::DataType>,
    mask: Option<Vec<bool>>,
    presorted: usize,
    counted: Option<usize>,
) -> BoxNode {
    SortNode::boxed(SortNode {
        presorted,
        key: counted.unwrap_or(0),
        input: Some(input),
        keys: keys.to_vec(),
        out: Default::default(),
        types,
        mask,
        bound: None,
        need: None,
        narrow: None,
        target: None,
        below: None,
    })
}

impl SortNode {
    /// The node: an Incremental Sort's own when its input is sorted on its leading keys
    /// already (`IncrSortNode`).
    fn boxed(self) -> BoxNode {
        if self.presorted == 0 {
            return Box::new(self);
        }
        let mut sorter = super::pgsort::IncrSort::new(self.bound);
        sorter.mem.aset = self.bound.is_some();
        let tup = Some((self.types.clone(), self.mask.clone()));
        let spill = self.bound.is_none().then(|| {
            sorter.check_first = IncrSpill::FIRST;
            Box::new(IncrSpill {
                types: self.types,
                mask: self.mask,
                group: 0,
                counted: 0,
                mem: super::workmem::SortMem::new(0),
                disk_kb: 0,
                out: None,
            })
        });
        Box::new(IncrSortNode {
            input: super::widths::in_order(self.input.expect("a sort not yet run"), "an Incremental Sort's input", &self.keys[..self.presorted]),
            keys: self.keys,
            presorted: self.presorted,
            key: self.key,
            started: false,
            sorter,
            batch: Vec::new().into_iter(),
            spill,
            tup,
            exact: None,
            tuple_max: None,
            disk: [0; 2],
        })
    }

    /// The next sorted row, widened back when held narrowed.
    fn next_out(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        Ok(match (self.out.next(ctx)?, &self.narrow) {
            (Some(r), Some((n, _))) => Some(n.widen(r)),
            (r, _) => r,
        })
    }
}

/// Rows a Sort passed over for an OFFSET above it (`SortNode::skip_rows`; tests).
#[doc(hidden)]
pub static SORT_SKIPPED: crate::counter::Counter = crate::counter::Counter::new();

/// UNIONs whose arms came in order and were merged as read (`setop_sorted::union_merged`; tests).
pub static UNIONS_MERGED: crate::counter::Counter = crate::counter::Counter::new();

/// Rows a projection handed up as stored bytes, its columns picked (`ProjectNode::next_stored_batch`; tests).
pub static STORED_PICKED: crate::counter::Counter = crate::counter::Counter::new();

/// Sorted UNIONs whose hash phase passed hash_mem and went on in their Sorts
/// (`setop_sorted::read`; tests).
pub static UNIONS_PAST_HASH_MEM: crate::counter::Counter = crate::counter::Counter::new();

/// `setop_sorted::left_as_distinct_here` (tests).
#[doc(hidden)]
pub fn unions_left_as_distinct_here() -> u64 {
    super::setop_sorted::left_as_distinct_here()
}

/// `setop_sorted::NUMBERS_SPILLED` (tests).
#[doc(hidden)]
pub fn union_numbers_spilled() -> u64 {
    super::setop_sorted::NUMBERS_SPILLED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Sorts that held their input's rows as they are stored (`SortNode::sort_stored`; tests).
pub static STORED_SORTS: crate::counter::Counter = crate::counter::Counter::new();

impl SortNode {
    /// A full sort of `input`'s rows held as they are stored (`ExtSort::put_stored`): a
    /// sequential scan's, each row's key packed and its tuple counted from its bytes, no
    /// value made of it until it is handed up; a row scanned row by row cost 1,100
    /// instructions before the sort saw it. Some: every row put, the sort to be finished.
    /// None, nothing read: the sort doesn't hold rows so (`ExtSort::begin_stored`; rows it
    /// would hold narrowed; a tuple laid out by the node above) or the input doesn't give
    /// them so (`Node::stored_rows`).
    /// (Out of line: inlined, `SortNode::next`, which every row handed up goes through,
    /// ran 75 instructions a call for 64, by an exact count: its frame held a sort more.)
    #[inline(never)]
    fn sort_stored(&mut self, input: &mut BoxNode, ctx: &ExecCtx) -> Result<Option<super::extsort::ExtSort>> {
        // (Asked before a sort is made: a tuple laid out by a target list, a sort of one
        // column, keys that don't pack and rows held narrowed keep the sort of values.)
        let held = (0..self.types.len()).filter(|&i| self.mask.as_ref().is_none_or(|m| m.get(i).copied().unwrap_or(false))).count();
        if self.target.is_some()
            || held < 2
            || super::fastsort::Packer::of(&self.keys).is_none()
            || narrow_sort(self.need.as_deref(), self.types.len(), &self.keys).is_some()
        {
            return Ok(None);
        }
        let mut s = super::extsort::ExtSort::new(&self.keys, self.types.clone(), self.mask.clone(), None, false, ctx);
        if !s.begin_stored() || !input.stored_rows(ctx)? {
            return Ok(None);
        }
        if self.bound.is_some_and(|b| b > 0) {
            s = s.bounded();
        }
        STORED_SORTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        while let Some(b) = input.next_stored_batch(ctx)? {
            for data in b.rows() {
                if !s.put_stored(data, ctx)? {
                    s.put_made(crate::storage::row::decode_row(data)?, ctx)?;
                }
            }
        }
        Ok(Some(s))
    }
}

impl SortNode {
    /// `sort_stored` of a sort of one column's datums whose input's rows are that column
    /// alone (`SELECT m FROM t ORDER BY 1`: a projection that hands its scan's stored rows
    /// up, the column picked): each datum's key packed and its tape bytes counted from its
    /// bytes (`ExtSort::put_stored_datum`), no value made until it is handed up. None,
    /// nothing read: any other sort, or an input that doesn't give its rows so.
    /// (A function of its own: `sort_stored`, whose loop every row of a wider sort goes
    /// through, is the code it was.)
    #[inline(never)]
    fn sort_stored_datums(&mut self, input: &mut BoxNode, ctx: &ExecCtx) -> Result<Option<super::extsort::ExtSort>> {
        if self.types.len() != 1
            || self.target.is_some()
            || self.mask.as_ref().is_some_and(|m| m.first() != Some(&true))
        {
            return Ok(None);
        }
        let mut s = super::extsort::ExtSort::new(&self.keys, self.types.clone(), self.mask.clone(), None, false, ctx);
        if !s.begin_stored_datums() || !input.stored_rows(ctx)? {
            return Ok(None);
        }
        STORED_SORTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let byval = s.datum_byval();
        while let Some(b) = input.next_stored_batch(ctx)? {
            for data in b.rows() {
                if !s.put_stored_datum(data, byval, ctx)? {
                    s.put_made_datum(crate::storage::row::decode_row(data)?, ctx)?;
                }
            }
        }
        Ok(Some(s))
    }
}

impl SortNode {
    /// If even the SortTuple array cannot fit the bound, the sort
    /// either finishes in memory or goes to tape before it can build a
    /// heap. Feed the full sort from the start for plain scan columns.
    /// Keep expressions, row locks and other access paths on their
    /// original input and evaluation schedule.
    fn full_sort_under_limit(&self, bound: usize, ctx: &ExecCtx) -> bool {
        use crate::sql::plan::Access;
        if !super::workmem::bound_cannot_fit(super::workmem::work_mem(ctx), bound)
            || self.target.is_some()
            || !self.keys.iter().all(|k| matches!(k.expr, Expr::Col(..)) && k.using.is_none())
        {
            return false;
        }
        let Some(input) = self.below.as_deref() else { return false };
        let scan = match input {
            Plan::Project { input, exprs } if exprs.iter().all(|e| matches!(e, Expr::Col(..))) => &**input,
            _ => input,
        };
        matches!(scan, Plan::Scan(s) if s.index.is_none()
            && matches!(s.access, Access::Seq | Access::Unplanned)
            && s.mark.is_none() && !s.with_key && s.sample.is_none()
            && s.filter.is_none() && s.limit.is_none()
            // A whole scan above the parallel threshold can stream by
            // key. A serial bounded sort sees placed updates in heap
            // order, which can decide ties between different rows.
            && !matches!(super::sizing::estimated_order(&s.table, ctx), Some((super::sizing::EstOrder::Placed, _))))
    }

    /// `next` of a Sort that hasn't read its input: the input read and sorted, then the
    /// first row.
    /// (Out of `next`, which every row handed up goes through: with the whole sort in it
    /// a call was 25 instructions before it reached `next_out`, and 28 once the sort had
    /// one more way to read its input; it is 9 now. An exact count, Intel PT.)
    #[inline(never)]
    fn first(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(mut input) = self.input.take() {
            // tuplesort_begin_heap sets up each key's comparison before any row is read: a
            // key with no collation fails right away.
            if self.keys.iter().any(|k| {
                k.using
                    .as_ref()
                    .is_some_and(|u| crate::sql::binder::is_indeterminate(u))
            }) {
                return Err(Error::new(
                    code::INDETERMINATE_COLLATION,
                    "could not determine which collation to use for string comparison",
                )
                .hint("Use the COLLATE clause to set the collation explicitly."));
            }
            // PrepareSortSupportFromOrderingOp: a made type's key needs its family's
            // comparison function, looked up as the sort starts.
            if let Some(e) = self.keys.iter().find_map(|k| missing_sort_support(&k.expr.ty(), ctx)) {
                return Err(e);
            }
            let full = self.bound.is_some_and(|b| b > 0 && self.full_sort_under_limit(b, ctx));
            self.out = super::extsort::Sorted::Mem({
                match self.bound.filter(|&b| b > 0 && !full) {
                    Some(b) => {
                        // A numeric multikey sort can prune by its first key only when
                        // ties still reach the full sort for the remaining comparisons.
                        let keep_ties = self.keys.len() > 1;
                        // (Set once this sort's bounded heap is in use, or from the start
                        // when it is sure to be for any input of more than twice the bound,
                        // its tuples being of fixed widths: otherwise the sort may go to
                        // tape, which takes every row.)
                        let sure = bounded_tuple_max(&self.types, self.mask.as_deref(), &self.keys)
                            .is_some_and(|len| super::workmem::bounded_heap_sure(super::workmem::work_mem(ctx), b, len));
                        let heap = Arc::new(std::sync::atomic::AtomicBool::new(sure));
                        if let Some(k) = self.keys.first()
                            && k.using.is_none()
                            && let Expr::Col(col, _) = k.expr
                            && !k.expr.is_bpchar()
                            && (!keep_ties || self.keys.iter().all(|k| k.using.is_none() && direct_numeric_col(&k.expr)))
                        {
                            let t = super::TopK { col, desc: k.desc, nulls_first: k.nulls_first, k: b, keep_ties };
                            input.topk_below(super::TopWish { t, heap: heap.clone() });
                        }
                        match sort_input_bounded(&mut input, &self.keys, &self.types, self.mask.as_ref(), self.need.as_deref(), b, &heap, ctx)? {
                            BoundedSort::Mem(rows, st) => {
                                if let Some(instr) = ctx.instr.borrow().as_ref() {
                                    instr.update(self.key, |s| s.sort = Some(st));
                                }
                                rows
                            }
                            // (The bound didn't fit work_mem: the full sort's runs and merge.)
                            BoundedSort::Tape(sort, narrow) => {
                                self.narrow = narrow;
                                let (out, method, kb) = sort.finish(ctx)?;
                                if let Some(instr) = ctx.instr.borrow().as_ref() {
                                    instr.update(self.key, |s| s.sort = Some((method, kb)));
                                }
                                self.out = out;
                                return self.next_out(ctx);
                            }
                        }
                    }
                    None => {
                        // tuplesort: in memory while work_mem holds the rows, else runs on
                        // disk merged as they're read; the rows held narrowed to the columns
                        // read (`Narrow`), decided at the first.
                        let mut sort: Option<super::extsort::ExtSort> = None;
                        // (A sequential scan's rows held as they are stored, where the sort
                        // can: `sort_stored`. Else its rows, the scan's chunks read on this
                        // thread: `read_in_chunks`' two steps.)
                        input.whole_in_order(ctx);
                        // (A sort of one column's datums first: `sort_stored` takes none.)
                        let stored = match self.sort_stored_datums(&mut input, ctx)? {
                            Some(s) => Some(s),
                            None => self.sort_stored(&mut input, ctx)?,
                        };
                        match stored {
                            Some(s) => sort = Some(s),
                            None => {
                                input.compute_in_workers(super::Computed { whole: true, ..Default::default() }, ctx)?;
                            }
                        }
                        if sort.is_none() {
                            while let Some(r) = input.next(ctx)? {
                                ctx.check()?;
                                let s = match &mut sort {
                                    Some(s) => s,
                                    None => {
                                        self.narrow = narrow_sort(self.need.as_deref(), r.len(), &self.keys);
                                        let s = super::extsort::ExtSort::new(
                                            &self.keys,
                                            self.types.clone(),
                                            self.mask.clone(),
                                            self.narrow.as_ref(),
                                            false,
                                            ctx,
                                        );
                                        let s = sort.insert(if full { s.bounded() } else { s });
                                        if let Some(t) = &self.target {
                                            s.layout(t);
                                        }
                                        // (A sort of one column that an expression made.)
                                        if let (Some(c), Some(p)) = (s.datum_col(), &self.below)
                                            && column_made(p, c)
                                        {
                                            s.made_datum();
                                        }
                                        s
                                    }
                                };
                                s.put(r, self.narrow.as_ref().map(|(n, _)| n), ctx)?;
                            }
                        }
                        let sort = sort.unwrap_or_else(|| {
                            super::extsort::ExtSort::new(&self.keys, self.types.clone(), None, None, false, ctx)
                        });
                        let (out, method, kb) = sort.finish(ctx)?;
                        if let Some(instr) = ctx.instr.borrow().as_ref() {
                            instr.update(self.key, |s| s.sort = Some((method, kb)));
                        }
                        self.out = out;
                        return self.next_out(ctx);
                    }
                }
            }
            .into_iter());
        }
        self.next_out(ctx)
    }
}

impl Node for SortNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.input.is_some() {
            return self.first(ctx);
        }
        self.next_out(ctx)
    }

    /// (An OFFSET's rows over a sort: sorted as `next` sorts them, its first row made, the
    /// rest passed over in what the sort holds, `Sorted::skip`. PostgreSQL's Limit fetches a
    /// skipped tuple of its Sort and deforms nothing.)
    fn skip_rows(&mut self, n: u64, ctx: &ExecCtx) -> Result<u64> {
        let mut k = 0;
        if n > 0 && self.input.is_some() {
            if self.first(ctx)?.is_none() {
                return Ok(0);
            }
            k = 1;
        }
        let passed = self.out.skip(n - k, ctx)?;
        SORT_SKIPPED.fetch_add(passed, std::sync::atomic::Ordering::Relaxed);
        Ok(k + passed)
    }
}

struct LimitNode {
    input: BoxNode,
    limit: Option<Expr>,
    offset: Option<Expr>,
    with_ties: Option<Vec<SortKey>>,
    /// (remaining to emit, remaining to skip)
    state: Option<(Option<u64>, u64)>,
    last: Option<Vec<Value>>,
    /// The input writes: it runs to completion past the limit (a data-modifying
    /// statement always does).
    drain: bool,
}

/// The bound a LIMIT passes down to a sort below it (through projections), when its
/// counts are known and valid.
fn tuple_bound(
    input: &Plan,
    limit: &Option<Expr>,
    offset: &Option<Expr>,
    with_ties: &Option<Vec<SortKey>>,
    ctx: &ExecCtx,
) -> Option<usize> {
    let mut p = input;
    loop {
        match p {
            // (And through a subquery's scan without quals: ExecSetTupleBound.)
            Plan::Project { input, .. } | Plan::Barrier { input, .. } => p = input,
            Plan::Sort { .. } => break,
            _ => return None,
        }
    }
    limit_rows(limit, offset, with_ties, ctx)
}

/// LIMIT + OFFSET, when their counts are known and valid (and no WITH TIES).
fn limit_rows(limit: &Option<Expr>, offset: &Option<Expr>, with_ties: &Option<Vec<SortKey>>, ctx: &ExecCtx) -> Option<usize> {
    if with_ties.is_some() {
        return None;
    }
    // (Asked for as the plan opens, before the LIMIT computes them: a volatile one must run once.)
    if limit.iter().chain(offset).any(crate::sql::paths::expr_volatile_deep) {
        return None;
    }
    let n = |e: &Expr| -> Option<u64> {
        match eval(e, &[], ctx).ok()? {
            Value::Null => None,
            Value::Int8(v) if v >= 0 => Some(v as u64),
            Value::Int4(v) if v >= 0 => Some(v as u64),
            _ => None,
        }
    };
    let l = n(limit.as_ref()?)?;
    let o = match offset {
        Some(e) => match eval(e, &[], ctx).ok()? {
            Value::Null => 0,
            _ => n(e)?,
        },
        None => 0,
    };
    usize::try_from(l.checked_add(o)?).ok()
}

fn count_arg(e: &Expr, ctx: &ExecCtx, what: &str) -> Result<Option<u64>> {
    match eval(e, &[], ctx)? {
        Value::Null => Ok(None),
        v => {
            let n = match &v {
                Value::Numeric(n) => n.to_i64_round().unwrap_or(i64::MAX),
                Value::Float8(f) => f.round() as i64,
                Value::Float4(f) => f.round() as i64,
                v => v.as_i64().unwrap_or(0),
            };
            if n < 0 {
                let (c, msg) = if what == "LIMIT" {
                    (
                        code::INVALID_ROW_COUNT_IN_LIMIT_CLAUSE,
                        "LIMIT must not be negative",
                    )
                } else {
                    (
                        code::INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE,
                        "OFFSET must not be negative",
                    )
                };
                return Err(Error::new(c, msg));
            }
            Ok(Some(n as u64))
        }
    }
}

impl Node for LimitNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.state.is_none() {
            // (recompute_limits: OFFSET first, seen where both draw from one sequence.)
            let offset = match &self.offset {
                Some(e) => count_arg(e, ctx, "OFFSET")?.unwrap_or(0),
                None => 0,
            };
            let limit = match &self.limit {
                Some(e) => count_arg(e, ctx, "LIMIT")?,
                None => None,
            };
            self.state = Some((limit, offset));
        }
        let (limit, skip) = self.state.as_mut().unwrap();
        if *skip > 0 {
            // (The input passes them over its own way, `Node::skip_rows`; at its end no row
            // is left to give.)
            let n = std::mem::take(skip);
            if self.input.skip_rows(n, ctx)? < n {
                return Ok(None);
            }
        }
        match limit {
            Some(0) => {
                // WITH TIES: keep emitting rows equal to the last one on the sort keys.
                let (Some(keys), Some(last)) = (&self.with_ties, &self.last) else {
                    if self.drain {
                        while self.input.next(ctx)?.is_some() {}
                        self.drain = false;
                    }
                    return Ok(None);
                };
                let Some(r) = self.input.next(ctx)? else {
                    return Ok(None);
                };
                let k = keys
                    .iter()
                    .map(|k| eval(&k.expr, &r, ctx))
                    .collect::<Result<Vec<_>>>()?;
                for (i, key) in keys.iter().enumerate() {
                    if compare_values(&k[i], &last[i], key, ctx)? != Ordering::Equal {
                        self.with_ties = None;
                        return Ok(None);
                    }
                }
                Ok(Some(r))
            }
            Some(n) => {
                let r = self.input.next(ctx)?;
                *n -= 1;
                if *n == 0
                    && let (Some(keys), Some(r)) = (&self.with_ties, &r)
                {
                    self.last = Some(
                        keys.iter()
                            .map(|k| eval(&k.expr, r, ctx))
                            .collect::<Result<Vec<_>>>()?,
                    );
                }
                Ok(r)
            }
            None => self.input.next(ctx),
        }
    }
}

/// FULL JOIN ON false (see where it is opened).
struct ConstFalseFullNode {
    left: Option<BoxNode>,
    right: Arc<Plan>,
    /// Values from an enclosing query the right side reads (none from the left row).
    params: Vec<Expr>,
    nleft: usize,
    nright: usize,
    pending: Option<std::vec::IntoIter<Row>>,
}

impl Node for ConstFalseFullNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.pending.is_none() {
            let rows = if self.params.is_empty() {
                collect(&self.right, ctx, None)?
            } else {
                let p = eval_all(&self.params, &[], ctx)?;
                ctx.with_outer(Rc::new(p), || collect(&self.right, ctx, None))?
            };
            self.pending = Some(rows.into_iter());
        }
        if let Some(r) = self.pending.as_mut().and_then(|p| p.next()) {
            let mut o = vec![Value::Null; self.nleft];
            o.extend(r);
            return Ok(Some(o));
        }
        let Some(left) = self.left.as_mut() else {
            return Ok(None);
        };
        match left.next(ctx)? {
            Some(mut r) => {
                r.extend(std::iter::repeat_n(Value::Null, self.nright));
                Ok(Some(r))
            }
            None => {
                self.left = None;
                Ok(None)
            }
        }
    }
}

/// A Sort over a plain DISTINCT that EXPLAIN shows as a Unique over a Sort (the ORDER BY's
/// keys, then the other output columns): when equal values may differ, the DISTINCT keeps
/// the first of each group in that sort's order, not the first it reads, so it sorts its
/// input so first. (The Sort above then finds its rows already in order.)
fn distinct_presort(plan: &Arc<Plan>, ctx: &ExecCtx) -> Option<BoxNode> {
    let Plan::Sort { input, keys } = &**plan else { return None };
    let Plan::Distinct { input: below, on: None, nondet, .. } = &**input else { return None };
    let types = crate::sql::paths::colls::run_types(below, ctx);
    // (Values a nondeterministic collation finds equal differ as much as `1.0` and `1.00`.)
    if (nondet.is_empty() && types.iter().all(equal_is_identical)) || !super::pghash::sort_is_unique(plan, ctx) {
        return None;
    }
    let mut all = keys.clone();
    for (i, t) in types.iter().enumerate() {
        if !keys.iter().any(|k| matches!(k.expr, Expr::Col(c, _) if c == i)) {
            let using = nondet.get(i).and_then(Option::as_deref).and_then(|n| lt_under(t, n, ctx));
            all.push(SortKey { expr: Expr::Col(i, t.clone()), desc: false, nulls_first: false, using });
        }
    }
    let mut d = match &**input {
        Plan::Distinct { input: below, on, hashed, .. } => DistinctNode {
            input: open(below, ctx).ok()?,
            on: on.clone(),
            seen: HashMap::default(),
            prev: None,
            hashed: (on.is_none() || *hashed).then(|| input.clone()),
            out: None,
            rows: None,
            presort: None,
            nondet: nondet.clone(),
        },
        _ => return None,
    };
    d.presort = Some(all);
    Some(Box::new(d))
}

/// "<" of type `ty` under collation `name` (a nondeterministic DISTINCT's column's order).
fn lt_under(ty: &crate::types::DataType, name: &str, ctx: &ExecCtx) -> Option<Arc<crate::sql::func::FuncDef>> {
    let c = crate::types::collation::for_strings(crate::types::collation::by_name(&ctx.catalog(), name)?, ty)?;
    let lt = crate::sql::func::family_op("<", ty).ok()?.def;
    Some(Arc::new(crate::sql::func::FuncDef { coll: Some(c), ..(*lt).clone() }))
}

/// Whether two values of a type that compare equal are always the same value (so which of
/// them a DISTINCT keeps can't be seen).
fn equal_is_identical(t: &crate::types::DataType) -> bool {
    use crate::types::DataType as T;
    match t {
        T::Bool | T::Int2 | T::Int4 | T::Int8 | T::Text | T::Varchar(_) | T::Name | T::Char | T::Bytea | T::Date
        | T::Time(_) | T::Timetz(_) | T::Timestamp(_) | T::Timestamptz(_) | T::Uuid | T::Oid => true,
        t => t.elem().is_some_and(|e| !matches!(e, T::Unknown) && e != t && equal_is_identical(e)),
    }
}

struct DistinctNode {
    input: BoxNode,
    on: Option<Vec<Expr>>,
    seen: HashMap<Row, ()>,
    prev: Option<Vec<Value>>,
    /// A HashAggregate: the plan node (its estimate sizes the table); its rows come out
    /// once the input is read, in the table's order.
    hashed: Option<Arc<Plan>>,
    out: Option<std::vec::IntoIter<Row>>,
    /// A hashed DISTINCT's rows, a batch at a time.
    rows: Option<Box<dyn HashedRows>>,
    /// Under a Sort EXPLAIN shows it as a Unique over (`distinct_presort`): all rows sorted
    /// on these keys first, the first of each group kept in that order.
    presort: Option<Vec<SortKey>>,
    /// `Plan::Distinct::nondet`: per column, the nondeterministic collation it compares under.
    nondet: Vec<Option<String>>,
}

/// How a hashed DISTINCT keys its groups: by the row itself (`WholeRow`), the row normalised
/// (bpchar, nondeterministic collations: `Normed`), DISTINCT ON's expressions (`OnKeys`).
trait DistinctKey {
    /// The row's key; None where the row is its own.
    fn key(&self, r: &Row, ctx: &ExecCtx) -> Result<Option<Row>>;
}

struct WholeRow;

impl DistinctKey for WholeRow {
    #[inline(always)]
    fn key(&self, _: &Row, _: &ExecCtx) -> Result<Option<Row>> {
        Ok(None)
    }
}

struct Normed(Vec<Option<super::agg::KeyNorm>>);

impl DistinctKey for Normed {
    #[inline(always)]
    fn key(&self, r: &Row, _: &ExecCtx) -> Result<Option<Row>> {
        Ok(Some(super::agg::group_key(r, &self.0)))
    }
}

struct OnKeys(Vec<Expr>, Vec<Option<super::agg::KeyNorm>>);

impl DistinctKey for OnKeys {
    #[inline(always)]
    fn key(&self, r: &Row, ctx: &ExecCtx) -> Result<Option<Row>> {
        Ok(Some(super::agg::group_key(&eval_all(&self.0, r, ctx)?, &self.1)))
    }
}

/// A hashed DISTINCT's or UNION's rows, given out a batch at a time.
pub(super) trait HashedRows {
    fn next_row(&mut self, ctx: &ExecCtx) -> Result<Option<Row>>;
}

impl HashedRows for super::setop_sorted::Rows {
    fn next_row(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        self.next(ctx)
    }
}

impl HashedRows for super::setop_sorted::MergedUnion {
    fn next_row(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        self.next(ctx)
    }
}

/// A HashAggregate without aggregates (a hashed DISTINCT or UNION): its rows deduplicated
/// through a TupleHashTable sized for the plan's estimate, as they come. Only each group's
/// first row is held, a row of a group already in the table dropped as it comes. With a
/// `spill` (a whole row its key), past hash_mem as nodeAgg spills (`hashspill`): the rows of
/// groups not in the table to partitions, read back as batches. The groups come out in the
/// table's iteration order, the table's first, then each batch's as it completes (every
/// batch's groups were collected before the first row went up).
struct HashedDistinct<K> {
    key: K,
    order: super::pghash::GroupOrder,
    nbuckets: u64,
    /// The table's MinimalTuple lengths (its memory counted as nodeAgg's).
    lens: super::workmem::TupleLen,
    spill: Option<super::hashspill::HashSpill>,
    /// Spill mode (hash_spill_mode): groups not in the table go to the partitions.
    spilling: bool,
    st: super::fasthash::FastState,
    table: hashbrown::HashTable<usize>,
    firsts: Vec<Row>,
    /// The groups' keys, when a row isn't its own; each group's hash taken at its first row
    /// (equal keys hash alike).
    keys: Vec<Row>,
    hashes: Vec<u32>,
    /// The table's groups being given out, in its order.
    emit: std::vec::IntoIter<usize>,
    plan: Arc<Plan>,
}

impl<K: DistinctKey> HashedDistinct<K> {
    /// The table for `plan` (its estimate sizes it first), its key columns of `types`.
    fn new(key: K, types: Vec<crate::types::DataType>, spills: bool, plan: &Arc<Plan>, ctx: &ExecCtx) -> Self {
        let mut order = super::pghash::GroupOrder::new(types.clone(), ctx);
        let e = super::pghash::agg_estimate(plan, ctx);
        let sizing = super::pghash::AggSizing {
            input_width: e.input_width,
            num_trans: 0,
            trans_space: 0.0,
            num_hashes: 1,
            total_groups: e.rows,
        };
        let nbuckets = sizing.nbuckets(e.rows, super::pghash::hash_mem(ctx));
        order.size(nbuckets);
        let spill = spills.then(|| {
            let mut mem = super::workmem::HashAggMem::new(super::workmem::work_mem(ctx), 0, Vec::new());
            mem.shape(types.len(), types.len());
            let need = vec![true; types.len()];
            super::hashspill::HashSpill::new(mem, sizing.entry_size(), e.rows, super::pghash::hash_mem(ctx), need, types.clone())
        });
        HashedDistinct {
            key,
            order,
            nbuckets,
            lens: super::workmem::TupleLen::new(types),
            spill,
            spilling: false,
            st: super::fasthash::FastState::default(),
            table: hashbrown::HashTable::new(),
            firsts: Vec::new(),
            keys: Vec::new(),
            hashes: Vec::new(),
            emit: Vec::new().into_iter(),
            plan: plan.clone(),
        }
    }

    /// Row `r` into the table: dropped where its group is there, else its group's first row.
    /// True when that new group took the table past its limits (spill mode from the next row).
    #[inline(always)]
    fn add(&mut self, r: Row, ctx: &ExecCtx) -> Result<bool> {
        let k = self.key.key(&r, ctx)?;
        let keyed = k.is_some();
        let kv: &[Value] = k.as_deref().unwrap_or(&r);
        let h = std::hash::BuildHasher::hash_one(&self.st, kv);
        let (keys, firsts) = (&self.keys, &self.firsts);
        if let Some(&g) = self.table.find(h, |&g| if keyed { keys[g][..] == *kv } else { firsts[g][..] == *kv }) {
            self.order.lookup(self.hashes[g], g);
            return Ok(false);
        }
        let g = self.firsts.len();
        let pg = self.order.hash(kv);
        self.hashes.push(pg);
        if let Some(k) = k {
            self.keys.push(k);
        }
        self.firsts.push(r);
        let (keys, firsts, st) = (&self.keys, &self.firsts, &self.st);
        self.table.insert_unique(h, g, |&x| std::hash::BuildHasher::hash_one(st, if keyed { &keys[x][..] } else { &firsts[x][..] }));
        self.order.lookup(pg, g);
        Ok(match &mut self.spill {
            Some(sp) => {
                self.spilling = sp.distinct_group(self.lens.of(&self.firsts[g], ctx), self.order.slots());
                self.spilling
            }
            None => false,
        })
    }

    /// Row `r` in spill mode: nodeAgg only looks a group up (SH_LOOKUP: the table doesn't
    /// grow); a row of a group not in it goes to its partition.
    #[inline(always)]
    fn add_spilling(&mut self, r: Row, ctx: &ExecCtx) -> Result<()> {
        let k = self.key.key(&r, ctx)?;
        let keyed = k.is_some();
        let kv: &[Value] = k.as_deref().unwrap_or(&r);
        let h = std::hash::BuildHasher::hash_one(&self.st, kv);
        let (keys, firsts) = (&self.keys, &self.firsts);
        if self.table.find(h, |&g| if keyed { keys[g][..] == *kv } else { firsts[g][..] == *kv }).is_none() {
            let pg = self.order.hash(kv);
            self.spill.as_mut().expect("spilling").spill(pg, &r, None, ctx)?;
        }
        Ok(())
    }

    /// The rows `src` gives (after `first`) until it ends. `src` is handed the spill (a
    /// batch reads its rows from it).
    fn absorb(
        &mut self,
        first: Option<Row>,
        mut src: impl FnMut(&mut Option<super::hashspill::HashSpill>) -> Result<Option<Row>>,
        ctx: &ExecCtx,
    ) -> Result<()> {
        if !self.spilling {
            if let Some(r) = first
                && self.add(r, ctx)?
            {
                return self.absorb_spilling(None, &mut src, ctx);
            }
            // (The spill decided when a new group passes the limits, not per row.)
            while let Some(r) = src(&mut self.spill)? {
                if self.add(r, ctx)? {
                    return self.absorb_spilling(None, &mut src, ctx);
                }
            }
            return Ok(());
        }
        self.absorb_spilling(first, &mut src, ctx)
    }

    /// `absorb` in spill mode, to the input's end. (`src` by reference: the fitting loop
    /// keeps its own reads inline.)
    #[inline(never)]
    fn absorb_spilling(
        &mut self,
        first: Option<Row>,
        src: &mut dyn FnMut(&mut Option<super::hashspill::HashSpill>) -> Result<Option<Row>>,
        ctx: &ExecCtx,
    ) -> Result<()> {
        if let Some(r) = first {
            self.add_spilling(r, ctx)?;
        }
        while let Some(r) = src(&mut self.spill)? {
            self.add_spilling(r, ctx)?;
        }
        Ok(())
    }

    /// The input (or a batch, `from_tape`) ended: the table's groups to give out in its
    /// order, its partitions batches (hashagg_spill_finish) and EXPLAIN ANALYZE's figures
    /// updated.
    fn finish(&mut self, from_tape: bool, ctx: &ExecCtx) -> Result<()> {
        self.emit = self.order.order(self.nbuckets).into_iter();
        match &mut self.spill {
            Some(sp) => {
                sp.end_input(from_tape, self.order.slots())?;
                self.spilling = false;
                self.table.clear();
                self.keys.clear();
                self.hashes.clear();
                if let Some(instr) = ctx.instr.borrow().as_ref() {
                    instr.update(Arc::as_ptr(&self.plan) as usize, |s| s.hashagg = Some(sp.stats()));
                }
            }
            None => {
                self.table = hashbrown::HashTable::new();
                self.keys = Vec::new();
                self.hashes = Vec::new();
            }
        }
        Ok(())
    }
}

impl<K: DistinctKey> HashedDistinct<K> {
    /// The next batch of spilled rows deduplicated in the emptied table (its size kept, as
    /// ResetTupleHashTable keeps it); false: none left.
    #[inline(never)]
    fn refill(&mut self, ctx: &ExecCtx) -> Result<bool> {
        let Some(mut b) = self.spill.as_mut().and_then(|sp| sp.next_batch()) else { return Ok(false) };
        self.firsts.clear();
        self.order.reset();
        self.absorb(
            None,
            |sp| {
                ctx.check()?;
                sp.as_mut().expect("spill").read(&mut b)
            },
            ctx,
        )?;
        self.finish(true, ctx)?;
        Ok(true)
    }
}

impl<K: DistinctKey> HashedRows for HashedDistinct<K> {
    fn next_row(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        loop {
            if let Some(g) = self.emit.next() {
                return Ok(Some(std::mem::take(&mut self.firsts[g])));
            }
            if !self.refill(ctx)? {
                return Ok(None);
            }
        }
    }
}

/// A hashed DISTINCT of `input`'s rows as they come, keyed by `key`, its key's types from
/// its first row (None: no rows).
fn hashed_input<K: DistinctKey + 'static>(
    input: &mut BoxNode,
    key: K,
    types: impl FnOnce(&Row) -> Vec<crate::types::DataType>,
    spills: bool,
    plan: &Arc<Plan>,
    ctx: &ExecCtx,
) -> Result<Option<Box<dyn HashedRows>>> {
    let Some(first) = input.next(ctx)? else { return Ok(None) };
    ctx.check()?;
    let mut d = HashedDistinct::new(key, types(&first), spills, plan, ctx);
    d.absorb(
        Some(first),
        |_| {
            let r = input.next(ctx)?;
            if r.is_some() {
                ctx.check()?;
            }
            Ok(r)
        },
        ctx,
    )?;
    d.finish(false, ctx)?;
    Ok(Some(Box::new(d)))
}

/// Rows sorted ascending on columns `cols` (a Unique's input order), the output columns of
/// `plan` (the DISTINCT or set operation whose rows they are): each under its column's
/// collation where that doesn't sort by bytes, an enum by its labels' places (`agg::coll_lt`,
/// asked once a column here), as the Sort PostgreSQL puts under the Unique or SetOp orders
/// them.
fn sort_rows_by(rows: &mut [Row], cols: &[usize], plan: &Plan, ctx: &ExecCtx) -> Result<()> {
    let types = crate::sql::paths::colls::run_types(plan, ctx);
    let keys: Vec<SortKey> = cols
        .iter()
        .map(|&c| {
            let expr = Expr::Col(c, types.get(c).cloned().unwrap_or(crate::types::DataType::Unknown));
            SortKey { using: super::agg::coll_lt(&expr, Some(plan), ctx), expr, desc: false, nulls_first: false }
        })
        .collect();
    // (No column with an order of its own, nor a bpchar's (without its trailing spaces),
    // the usual case: one key for every column, fixed in the comparison, as before the
    // columns had theirs.)
    let plain = SortKey {
        expr: Expr::Col(0, crate::types::DataType::Unknown),
        desc: false,
        nulls_first: false,
        using: None,
    };
    let mut by_value = |a: &Row, b: &Row| -> Result<Ordering> {
        for &c in cols {
            match compare_values(&a[c], &b[c], &plain, ctx)? {
                Ordering::Equal => {}
                o => return Ok(o),
            }
        }
        Ok(Ordering::Equal)
    };
    let mut by_key = |a: &Row, b: &Row| -> Result<Ordering> {
        for (&c, key) in cols.iter().zip(&keys) {
            match compare_values(&a[c], &b[c], key, ctx)? {
                Ordering::Equal => {}
                o => return Ok(o),
            }
        }
        Ok(Ordering::Equal)
    };
    // (Postgres's quicksort: rows with equal keys in the order its Sort leaves them.)
    let f: &mut dyn FnMut(&Row, &Row) -> Result<Ordering> =
        if keys.iter().all(|k| k.using.is_none() && !k.expr.is_bpchar()) { &mut by_value } else { &mut by_key };
    let mut cmp = super::pgsort::Cmp::new(f);
    super::pgsort::pg_qsort(rows, &mut cmp);
    match cmp.err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// The types of a plan's output columns, as far as known.
fn output_types(p: &Plan, row: Option<&Row>) -> Vec<crate::types::DataType> {
    let n = row.map_or(0, Vec::len);
    let known: Vec<crate::types::DataType> = match p {
        Plan::Project { exprs, .. } => exprs.iter().map(Expr::ty).collect(),
        _ => Vec::new(),
    };
    (0..n)
        .map(|i| {
            known
                .get(i)
                .cloned()
                .filter(|t| *t != crate::types::DataType::Unknown)
                .unwrap_or_else(|| value_type(&row.unwrap()[i]))
        })
        .collect()
}

impl Node for DistinctNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(plan) = self.hashed.take() {
            // (The input's rows as they come; all of them read first only where they're
            // sorted.)
            let source = &mut self.input;
            let mut next = || -> Result<Option<Row>> {
                let r = source.next(ctx)?;
                if r.is_some() {
                    ctx.check()?;
                }
                Ok(r)
            };
            let all = |next: &mut dyn FnMut() -> Result<Option<Row>>| -> Result<Vec<Row>> {
                let mut rows = Vec::new();
                while let Some(r) = next()? {
                    rows.push(r);
                }
                Ok(rows)
            };
            let input = match &*plan {
                Plan::Distinct { input, .. } => input.clone(),
                _ => plan.clone(),
            };
            // (Whole rows compare as their columns do: bpchar without trailing spaces, a
            // column under a nondeterministic collation by what it finds equal.)
            let types = crate::sql::paths::colls::run_types(&input, ctx);
            let colls: Vec<Option<Arc<crate::types::collation::Collation>>> = match self.nondet.is_empty() && !types.iter().any(|t| t.own_order()) {
                true => Vec::new(),
                false => {
                    let cat = ctx.catalog();
                    types
                        .iter()
                        .enumerate()
                        .map(|(i, t)| {
                            let n = self.nondet.get(i).and_then(|n| n.as_deref());
                            // (One named that is deterministic: by the bytes, whatever the input's column says.)
                            let bpchar = matches!(t, crate::types::DataType::Bpchar(_));
                            let loose = |c: &Arc<crate::types::collation::Collation>| if bpchar { !c.exact() } else { !c.deterministic };
                            match t.own_order() {
                                true if t.collatable() => super::agg::string_order(&cat, n, t).filter(|c| n.is_none() || loose(c)),
                                true => crate::types::collation::for_type(&cat, t).filter(|c| !c.deterministic),
                                false => n.and_then(|n| crate::types::collation::by_name(&cat, n)).filter(loose),
                            }
                        })
                        .collect()
                }
            };
            let norms: Vec<Option<super::agg::KeyNorm>> = types
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let c = colls.get(i).cloned().flatten();
                    match t {
                        crate::types::DataType::Bpchar(_) => Some(super::agg::KeyNorm::Bpchar(c)),
                        _ => c.map(super::agg::KeyNorm::Coll),
                    }
                })
                .collect();
            let whole = |r: &Row| super::agg::group_key(r, &norms);
            // (Grouped on keys, the rest passed through: each group's first row whole.)
            let out = if let Some(keys) = self.presort.take() {
                let mut seen: HashMap<Row, ()> = HashMap::default();
                let mut out: Vec<Row> = Vec::new();
                for r in sort_rows(all(&mut next)?, &keys, ctx)? {
                    if seen.insert(whole(&r), ()).is_none() {
                        out.push(r);
                    }
                }
                out
            } else if let Some(on) = &self.on {
                let key = OnKeys(on.clone(), super::agg::nondeterministic_keys(on, ctx));
                let types: Vec<crate::types::DataType> = on.iter().map(Expr::ty).collect();
                self.rows = hashed_input(&mut self.input, key, |_| types, false, &plan, ctx)?;
                Vec::new()
            // (Shown as a Unique over its input sorted: the rows in that order. With values
            // that compare equal but differ (`'1 mon'` / `'30 days'`, `1.0` / `1.00`), the
            // one kept is the first of its run in that order, so all rows are sorted first.)
            // (Over the ORDER BY's own Sort: in its order, whatever an estimate of the DISTINCT
            // alone makes of it.)
            } else if let Some(cols) = if matches!(&*input, Plan::Sort { .. }) { Some(Vec::new()) } else { super::pghash::distinct_order(&plan, ctx) } {
                let ties = !self.nondet.is_empty() || crate::sql::paths::colls::run_types(&input, ctx).iter().any(|t| !equal_is_identical(t));
                let mut seen: HashMap<Row, ()> = HashMap::default();
                let mut out: Vec<Row> = Vec::new();
                if ties {
                    let mut all = all(&mut next)?;
                    sort_rows_by(&mut all, &cols, &plan, ctx)?;
                    for r in all {
                        if seen.insert(whole(&r), ()).is_none() {
                            out.push(r);
                        }
                    }
                } else {
                    while let Some(r) = next()? {
                        if seen.insert(whole(&r), ()).is_none() {
                            out.push(r);
                        }
                    }
                    sort_rows_by(&mut out, &cols, &plan, ctx)?;
                }
                out
            } else {
                // (A row is its own key but for bpchar's trailing spaces.)
                let types = |first: &Row| output_types(&input, Some(first));
                self.rows = match norms.iter().all(Option::is_none) {
                    true => hashed_input(&mut self.input, WholeRow, types, true, &plan, ctx)?,
                    false => hashed_input(&mut self.input, Normed(norms.clone()), types, true, &plan, ctx)?,
                };
                Vec::new()
            };
            self.out = Some(out.into_iter());
        }
        if let Some(rows) = &mut self.rows {
            return rows.next_row(ctx);
        }
        if let Some(out) = &mut self.out {
            return Ok(out.next());
        }
        while let Some(r) = self.input.next(ctx)? {
            ctx.check()?;
            match &self.on {
                None => {
                    if self.seen.contains_key(&r) {
                        continue;
                    }
                    self.seen.insert(r.clone(), ());
                    return Ok(Some(r));
                }
                Some(on) => {
                    let k = eval_all(on, &r, ctx)?;
                    // Keys under a nondeterministic collation compare by what it finds equal.
                    let colls = super::agg::nondeterministic_keys(on, ctx);
                    let k = super::agg::group_key(&k, &colls);
                    if self
                        .prev
                        .as_ref()
                        .is_some_and(|p| super::agg::cmp_rows(p, &k) == Ordering::Equal)
                    {
                        continue;
                    }
                    self.prev = Some(k);
                    return Ok(Some(r));
                }
            }
        }
        Ok(None)
    }
}

/// A plain DISTINCT that EXPLAIN shows as a Unique over its input sorted on every column
/// (`distinct_order`), of values that compare equal only when identical: its input sorted
/// through extsort as that Sort is (within work_mem in memory, else runs on disk), the first
/// row of each run of equal rows given out as it comes. (`DistinctNode` held every row, a
/// hash set of them and the rows kept.)
struct UniqueNode {
    input: Option<BoxNode>,
    keys: Vec<SortKey>,
    types: Vec<crate::types::DataType>,
    norms: Vec<Option<super::agg::KeyNorm>>,
    sorted: Option<BoxNode>,
    prev: Option<Row>,
    /// The sort EXPLAIN shows below the Unique: None when it shows none (the input is in the
    /// keys' order), else the keys an Incremental Sort has presorted (0: a Sort); and EXPLAIN
    /// ANALYZE's key for an Incremental Sort's figures.
    below: Option<usize>,
    counted: Option<usize>,
    /// Right under a LIMIT: an Incremental Sort's runs are read as they are needed (else,
    /// read to its end, the input is sorted whole, which costs less a row).
    early: bool,
}

impl UniqueNode {
    /// The node for `plan`, a DISTINCT over `input` (`plain`: not DISTINCT ON), when it is
    /// one.
    #[inline(never)]
    fn of(plan: &Arc<Plan>, input: &Arc<Plan>, plain: bool, ctx: &ExecCtx) -> Result<Option<BoxNode>> {
        if !plain {
            return Ok(None);
        }
        let types = crate::sql::paths::colls::run_types(input, ctx);
        if types.is_empty() || types.iter().any(|t| *t == crate::types::DataType::Unknown || !equal_is_identical(t)) {
            return Ok(None);
        }
        // (Right under a LIMIT whose plan has it so: `pghash::note_limit_distinct`.)
        let noted = ctx.agg_estimates.borrow().get(&(Arc::as_ptr(plan) as usize)).cloned();
        let cols = match noted.as_ref().and_then(|e| e.sorted.as_ref()) {
            Some(s) => s.iter().map(|k| k.0).collect(),
            None => match super::pghash::distinct_order(plan, ctx) {
                Some(cols) => cols,
                None => return Ok(None),
            },
        };
        let mut covered = vec![false; types.len()];
        for &c in &cols {
            if let Some(x) = covered.get_mut(c) {
                *x = true;
            }
        }
        if covered.contains(&false) {
            return Ok(None);
        }
        // (Over the ORDER BY's own Sort its rows keep that one's order: only one this node's is
        // the same as.)
        if let Plan::Sort { keys, .. } = &**input
            && !(keys.len() <= cols.len()
                && keys.iter().zip(&cols).all(|(k, c)| matches!(k.expr, Expr::Col(i, _) if i == *c) && !k.desc && !k.nulls_first))
        {
            return Ok(None);
        }
        // (The comparisons `sort_rows_by` makes: each column under its collation, an enum by
        // its labels' places.)
        let keys = cols
            .iter()
            .map(|&c| {
                let expr = Expr::Col(c, types[c].clone());
                SortKey { using: super::agg::coll_lt(&expr, Some(&**plan), ctx), expr, desc: false, nulls_first: false }
            })
            .collect();
        let norms = types
            .iter()
            .map(|t| matches!(t, crate::types::DataType::Bpchar(_)).then_some(super::agg::KeyNorm::Bpchar(None)))
            .collect();
        let below = match &noted {
            Some(e) if e.incr > 0 => Some(e.incr),
            Some(e) => e.presort.as_ref().map(|_| 0),
            None => super::pghash::distinct_sort(plan, ctx),
        };
        let counted = ctx.instrumented().then(|| shown_key(input));
        let early = noted.as_ref().is_some_and(|e| e.under_limit);
        Ok(Some(Box::new(UniqueNode { input: Some(open(input, ctx)?), keys, types, norms, sorted: None, prev: None, below, counted, early })))
    }
}

impl Node for UniqueNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(input) = self.input.take() {
            // (As PostgreSQL's plan reads it: an input in the keys' order as it comes, one in
            // the order of the first of them through an Incremental Sort, a run at a time, so
            // a LIMIT above stops the input early; else sorted whole. Only as far as the input
            // really comes ordered, `Node::key_order`.)
            let ordered = input.key_order().map_or(0, |o| {
                self.keys
                    .iter()
                    .zip(&o)
                    .take_while(|(k, (c, desc, nf))| matches!(k.expr, Expr::Col(i, _) if i == *c) && !*desc && !*nf)
                    .count()
            });
            let types = std::mem::take(&mut self.types);
            self.sorted = Some(match self.below {
                // (Not a key under a nondeterministic collation: the parts group on its bytes.)
                None if ordered == self.keys.len() => match self.early
                    || self.counted.is_some()
                    || self.keys.iter().any(|k| k.using.as_ref().and_then(|f| f.coll.as_ref()).is_some_and(|c| !c.deterministic))
                {
                    true => input,
                    // (Read through the parts path as a grouping, when its input takes it:
                    // `AggNode::parts_for_distinct`.)
                    false => match super::agg::AggNode::parts_for_distinct(input, &types, ctx)? {
                        Ok(grouped) => grouped,
                        Err(input) => input,
                    },
                },
                Some(pre) if pre > 0 && pre <= ordered && pre < self.keys.len() && (self.early || self.counted.is_some()) => {
                    sort_presorted(input, &self.keys, types, None, pre, self.counted, ctx)
                }
                // (Counted for the Sort EXPLAIN shows below the Unique: its tuplesort's figures.)
                _ => sort_all(input, &self.keys, types, None, self.counted.filter(|_| self.below == Some(0)), ctx)?,
            });
        }
        let Some(sorted) = self.sorted.as_mut() else { return Ok(None) };
        while let Some(r) = sorted.next(ctx)? {
            let k = super::agg::group_key(&r, &self.norms);
            if self.prev.as_ref() == Some(&k) {
                continue;
            }
            self.prev = Some(k);
            return Ok(Some(r));
        }
        Ok(None)
    }
}

/// A sorted INTERSECT / EXCEPT [ALL] (EXPLAIN's SetOp over its inputs sorted on every column,
/// `distinct_order`), of values that compare equal only when identical. The first input read
/// (EXCEPT's left; INTERSECT's with fewer groups) is collected sized as the Sort below it counts
/// its tuples (one in every 256); while it fits in work_mem the rows go to `SetOpNode`'s
/// in-memory operation (`SetOpNode::combine`). Past it, each input is sorted through extsort as
/// PostgreSQL's Sorts below it are (runs on disk), then merged a group of equal rows at a time
/// (setop_retrieve_sorted): a group the first input has comes out as many times as the
/// operation keeps it.
struct SortedSetOpNode {
    kind: SetOpKind,
    all: bool,
    /// The input read first (EXCEPT's left; INTERSECT's with fewer groups) and the other,
    /// until opened; whether the first is the right one.
    first: Option<Arc<Plan>>,
    second: Option<Arc<Plan>>,
    swapped: bool,
    records: Option<super::setop_sorted::RecordKeys>,
    keys: Vec<SortKey>,
    types: Vec<crate::types::DataType>,
    left: Option<BoxNode>,
    right: Option<BoxNode>,
    /// The next row of each, read ahead.
    l: Option<Row>,
    r: Option<Row>,
    /// The second input's group read and not yet matched: its first row and its rows.
    rg: Option<(Row, usize)>,
    /// The group being given out: its row and how many more copies of it.
    out: Option<(Row, usize)>,
    done: bool,
    /// The first input fit in work_mem: the operation's rows, made in memory.
    mem: Option<std::vec::IntoIter<Row>>,
    /// A hashed one's groups, or a sorted one's whose first input fit in work_mem: each group's
    /// row and how many times it comes out.
    counted: Option<std::vec::IntoIter<(Row, usize)>>,
    set: SetOpNode,
}

impl SortedSetOpNode {
    #[inline(never)]
    fn of(kind: SetOpKind, all: bool, left: &Arc<Plan>, right: &Arc<Plan>, nondet: &[Option<String>], plan: &Arc<Plan>, ctx: &ExecCtx) -> Option<BoxNode> {
        if !matches!(kind, SetOpKind::Intersect | SetOpKind::Except) {
            return None;
        }
        if matches!(**left, Plan::Context { .. }) || matches!(**right, Plan::Context { .. }) {
            return None;
        }
        // (Values that can be equal and differ, and nondeterministic collations, too: the keys
        // compare as the columns' types and collations do, `sort_keys`, and a group's row is
        // the first input's first in its Sort's order.)
        let types = crate::sql::paths::colls::run_types(left, ctx);
        if types.is_empty() || types.contains(&crate::types::DataType::Unknown) {
            return None;
        }
        let records = if types.iter().any(|t| t.holds_composite()) {
            Some(super::setop_sorted::RecordKeys::new(&types, [left.as_ref(), right.as_ref()].into_iter())?)
        } else {
            None
        };
        // (Whether EXPLAIN shows it sorted, and which input it reads first, are found as the
        // in-memory operation finds them, when they are needed: a SetOp that fits costs what
        // `SetOpNode`'s does.)
        Some(Box::new(SortedSetOpNode {
            kind,
            all,
            first: Some(left.clone()),
            second: Some(right.clone()),
            swapped: false,
            records,
            keys: Vec::new(),
            types,
            left: None,
            right: None,
            l: None,
            r: None,
            rg: None,
            out: None,
            done: false,
            mem: None,
            counted: None,
            set: SetOpNode::new(kind, all, left.clone(), right.clone()).nondet(nondet).planned(plan.clone()),
        }))
    }

    /// The keys a SetOp EXPLAIN shows over sorted inputs sorts them on, when they are every
    /// column (`distinct_order`); None: a hashed one.
    fn sort_keys(plan: &Arc<Plan>, types: &[crate::types::DataType], ctx: &ExecCtx) -> Option<Vec<SortKey>> {
        let cols = super::pghash::setop_order(plan, ctx)?.cols;
        let mut covered = vec![false; types.len()];
        for &c in &cols {
            *covered.get_mut(c)? = true;
        }
        if covered.contains(&false) {
            return None;
        }
        // (Each column under its collation where that doesn't sort by bytes, as the Sorts below
        // the SetOp compare: `setop_sorted::Order`'s keys.)
        Some(
            cols.iter()
                .map(|&c| {
                    let expr = Expr::Col(c, types[c].clone());
                    SortKey { using: super::agg::coll_lt(&expr, Some(&**plan), ctx), expr, desc: false, nulls_first: false }
                })
                .collect(),
        )
    }

    /// An input's rows in the keys' order: `plan`'s as they come when the plan reads it so
    /// (`presorted`), else sorted (`sorted`).
    fn input(&self, plan: &Arc<Plan>, presorted: bool, ctx: &ExecCtx) -> Result<BoxNode> {
        match presorted && same_orders(plan, &self.keys, ctx) {
            true => Ok(super::widths::in_order(open(plan, ctx)?, "a set operation's input", &self.keys)),
            false => self.sorted(plan, ctx),
        }
    }

    /// `plan`'s rows sorted on the keys. Under EXPLAIN ANALYZE as the Sort EXPLAIN shows over
    /// it (its key the plan's address + 1): the rows read of it and its tuplesort's figures.
    fn sorted(&self, plan: &Arc<Plan>, ctx: &ExecCtx) -> Result<BoxNode> {
        let instr = ctx.instr.borrow().clone();
        let key = Arc::as_ptr(plan) as usize + 1;
        ctx.statement(|| {
            let sorted = sort_counted(open(plan, ctx)?, &self.keys, self.types.clone(), None, None, Some(key), ctx)?;
            Ok(match instr {
                Some(instr) => super::InstrNode::wrap(sorted, key, instr),
                None => sorted,
            })
        })
    }

    fn cmp(keys: &[SortKey], a: &Row, b: &Row, ctx: &ExecCtx) -> Result<Ordering> {
        for k in keys {
            let Expr::Col(c, _) = k.expr else { unreachable!("column keys") };
            match compare_values(&a[c], &b[c], k, ctx)? {
                Ordering::Equal => {}
                o => return Ok(o),
            }
        }
        Ok(Ordering::Equal)
    }

    /// The first input read; within work_mem, the operation run in memory, else both inputs
    /// sorted: an empty first input leaves the other unread.
    #[inline(never)]
    fn start(&mut self, ctx: &ExecCtx) -> Result<()> {
        let (mut first, mut second) = (self.first.take().unwrap(), self.second.take().unwrap());
        self.swapped = self.kind == SetOpKind::Intersect && super::pghash::setop_shape(&first, &second, true, ctx).0;
        if self.swapped {
            std::mem::swap(&mut first, &mut second);
        }
        let (types, plan) = (&self.types, self.set.plan.as_ref().expect("a planned SetOp"));
        // (EXPLAIN ANALYZE of a sorted one: both inputs sorted, for the Sorts' own figures.)
        // Hashing an input by its values alone skips cross-input record comparisons.
        let analyzed = match self.records.is_some() || ctx.instr.borrow().is_some() {
            true => Self::sort_keys(plan, types, ctx),
            false => None,
        };
        // (A hashed one: neither input is held, the first grouped and the second counted as
        // they are read.)
        if self.set.order(ctx).is_none() {
            self.counted = Some(self.set.hashed_groups(&first, &second, ctx)?.into_iter());
            return Ok(());
        }
        // (An input the plan reads in the keys' order, an index scan with no Sort over it
        // (`SetOpOrder::presorted`: the input read first, then the other): read as it comes
        // and merged with the other, sorted or as it comes too; neither input is held.)
        let presorted = self.set.order(ctx).map(|o| o.presorted.clone()).unwrap_or_default();
        let pre = |i: usize| presorted.get(i).copied().unwrap_or(false);
        let streamed = match analyzed {
            None if pre(0) || pre(1) => Self::sort_keys(plan, types, ctx),
            keys => keys,
        };
        let held = match streamed {
            Some(keys) => Err((None, keys)),
            None => ctx.temp_cleanup.run(|| {
            ctx.statement(|| {
                let mut node = open(&first, ctx)?;
                let allowed = super::workmem::work_mem(ctx);
                // (One row's tuple in every `SAMPLE`, times `SAMPLE`, as a Sort counts it: the
                // tuple and its SortTuple.)
                const SAMPLE: usize = 256;
                let mut est = 0i64;
                // (None once a hashed SetOp is past work_mem: held in memory, as before.)
                let mut sized = Some(allowed);
                let mut rows = Vec::new();
                while let Some(r) = node.next(ctx)? {
                    if let Some(allowed) = sized
                        && (rows.len() + 1).is_multiple_of(SAMPLE)
                    {
                        let t = super::workmem::minimal_tuple_len_cols(&r, types, None, ctx);
                        est += SAMPLE as i64 * (super::workmem::maxalign(t) + 16 + 24);
                        if est > allowed {
                            let Some(keys) = Self::sort_keys(plan, types, ctx) else {
                                sized = None;
                                rows.push(r);
                                continue;
                            };
                            rows.push(r);
                            let rest = Box::new(PrefixNode { rows: rows.into_iter(), input: Some(node) });
                            return Ok(Err((Some(sort_all(rest, &keys, types.clone(), None, None, ctx)?), keys)));
                        }
                    }
                    rows.push(r);
                }
                Ok(Ok(rows))
            })
        })?,
        };
        let mut a = match held {
            Ok(rows) => {
                note_sorted_input(&first, rows.len(), ctx);
                if rows.is_empty() {
                    self.done = true;
                    return Ok(());
                }
                // (A sorted one: the second input read a row at a time and counted into the
                // first's groups, none of its rows held.)
                if let Some(o) = self.set.order(ctx).cloned() {
                    self.counted = Some(self.set.sorted_groups(rows, &second, &o, plan, ctx)?.into_iter());
                    return Ok(());
                }
                let b = collect(&second, ctx, None)?;
                note_sorted_input(&second, b.len(), ctx);
                let (l, r) = if self.swapped { (b, rows) } else { (rows, b) };
                self.mem = Some(self.set.combine(l, r, ctx)?.into_iter());
                return Ok(());
            }
            Err((sorted, keys)) => {
                self.keys = keys;
                match sorted {
                    Some(s) => s,
                    None => self.input(&first, pre(0), ctx)?,
                }
            }
        };
        let ra = a.next(ctx)?;
        if ra.is_none() {
            self.done = true;
            return Ok(());
        }
        let mut b = self.input(&second, pre(1), ctx)?;
        let rb = b.next(ctx)?;
        // (The first input drives the merge, nodeSetOp's outer one: INTERSECT's with fewer
        // groups. Either side's row of a group is the same value.)
        (self.left, self.l, self.right, self.r) = (Some(a), ra, Some(b), rb);
        Ok(())
    }

    /// The second input's next group (setop_load_group): its first row and its rows, the row
    /// after it read ahead; None at its end.
    fn right_group(&mut self, ctx: &ExecCtx) -> Result<Option<(Row, usize)>> {
        let Some(first) = self.r.take() else { return Ok(None) };
        let mut n = 1usize;
        let right = self.right.as_mut().unwrap();
        loop {
            ctx.check()?;
            match right.next(ctx)? {
                Some(x) if Self::cmp(&self.keys, &x, &first, ctx)? == Ordering::Equal => n += 1,
                x => {
                    self.r = x;
                    return Ok(Some((first, n)));
                }
            }
        }
    }

    /// The next group of the left input's rows: its row and how many times it comes out.
    fn group(&mut self, ctx: &ExecCtx) -> Result<Option<(Row, usize)>> {
        loop {
            let Some(row) = self.l.take() else { return Ok(None) };
            let mut nl = 1usize;
            let (keys, left) = (&self.keys, self.left.as_mut().unwrap());
            loop {
                ctx.check()?;
                match left.next(ctx)? {
                    Some(x) => {
                        if Self::cmp(keys, &x, &row, ctx)? == Ordering::Equal {
                            nl += 1;
                        } else {
                            self.l = Some(x);
                            break;
                        }
                    }
                    None => break,
                }
            }
            // (setop_retrieve_sorted: the second input read a group at a time, as far as
            // the first's groups go.)
            let nr = loop {
                if self.rg.is_none() {
                    self.rg = self.right_group(ctx)?;
                }
                let Some((x, n)) = &self.rg else { break 0 };
                let cmp = match &self.records {
                    Some(records) => {
                        let (i, j) = if self.swapped { (1, 0) } else { (0, 1) };
                        records.compare(self.keys.iter(), (i, &row), (j, x), true, ctx)?
                    }
                    None => Self::cmp(&self.keys, &row, x, ctx)?,
                };
                match cmp {
                    Ordering::Less => break 0,
                    Ordering::Equal => {
                        let n = *n;
                        self.rg = None;
                        break n;
                    }
                    Ordering::Greater => self.rg = None,
                }
            };
            let n = match (self.kind, self.all) {
                (SetOpKind::Intersect, true) => nl.min(nr),
                (SetOpKind::Intersect, false) => usize::from(nr > 0),
                (_, true) => nl.saturating_sub(nr),
                (_, false) => usize::from(nr == 0),
            };
            if n > 0 {
                return Ok(Some((row, n)));
            }
        }
    }
}

impl Node for SortedSetOpNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.first.is_some() {
            self.start(ctx)?;
        }
        if let Some(m) = &mut self.mem {
            return Ok(m.next());
        }
        if self.done {
            return Ok(None);
        }
        // (A group kept more than once: its other copies, the last moved out.)
        if let Some((row, n)) = self.out.as_mut() {
            if *n > 1 {
                *n -= 1;
                return Ok(Some(row.clone()));
            }
            return Ok(self.out.take().map(|(r, _)| r));
        }
        if let Some(groups) = &mut self.counted {
            return Ok(match groups.next() {
                Some((row, 1)) => Some(row),
                Some((row, n)) => {
                    debug_assert!(n > 0, "a group that comes out no times");
                    self.out = Some((row.clone(), n - 1));
                    Some(row)
                }
                None => {
                    self.done = true;
                    None
                }
            });
        }
        match self.group(ctx)? {
            Some((row, 1)) => Ok(Some(row)),
            Some((row, n)) => {
                self.out = Some((row.clone(), n - 1));
                Ok(Some(row))
            }
            None => {
                self.done = true;
                Ok(None)
            }
        }
    }
}

struct SetOpNode {
    kind: SetOpKind,
    all: bool,
    left: Arc<Plan>,
    right: Arc<Plan>,
    out: Option<std::vec::IntoIter<Row>>,
    /// Per column, the nondeterministic collation equality follows.
    nondet: Vec<Option<String>>,
    /// The plan node (a hashed UNION's estimate sizes its table).
    plan: Option<Arc<Plan>>,
    /// A hashed UNION's rows, a batch at a time.
    rows: Option<Box<dyn HashedRows>>,
    /// Its sorted form in the plan it runs in (`SetOpNode::order`), once asked.
    order: std::cell::OnceCell<Option<crate::sql::explain::SetOpOrder>>,
    /// An INTERSECT's or EXCEPT's groups, each with how many times it comes out, and the group
    /// being given out (its row, its copies left).
    groups: Option<std::vec::IntoIter<(Row, usize)>>,
    copies: Option<(Row, usize)>,
}

/// What `SetOpNode::run` makes: the operation's rows, or its groups with their counts.
enum SetOut {
    Rows(Vec<Row>),
    Groups(Vec<(Row, usize)>),
}

/// EXPLAIN ANALYZE of a SetOp over sorted inputs run in memory: the Sort EXPLAIN shows over
/// input `plan` (`SortedSetOpNode::sorted`'s key) with the input's `rows`.
#[inline(never)]
fn note_sorted_input(plan: &Arc<Plan>, rows: usize, ctx: &ExecCtx) {
    if let Some(instr) = ctx.instr.borrow().as_ref() {
        instr.update(Arc::as_ptr(plan) as usize + 1, |s| {
            s.loops += 1;
            s.rows += rows as u64;
        });
    }
}

impl SetOpNode {
    fn new(kind: SetOpKind, all: bool, left: Arc<Plan>, right: Arc<Plan>) -> Self {
        SetOpNode {
            kind,
            all,
            left,
            right,
            out: None,
            nondet: Vec::new(),
            plan: None,
            rows: None,
            order: std::cell::OnceCell::new(),
            groups: None,
            copies: None,
        }
    }

    /// The sorted form the statement's plan has of it (`pghash::setop_order`: under an
    /// ORDER BY its columns lead, a Unique over its rows sorted where alone it would hash),
    /// found once; None: hashed.
    fn order(&self, ctx: &ExecCtx) -> Option<&crate::sql::explain::SetOpOrder> {
        self.order.get_or_init(|| self.plan.as_ref().and_then(|p| super::pghash::setop_order(p, ctx))).as_ref()
    }

    /// Whether two of its rows can be equal and differ (`1.0` and `1.00`, a bpchar's trailing
    /// spaces, a nondeterministic collation's strings): the row a sorted form keeps of a group
    /// then shows, and follows the order PostgreSQL's plan reads them in (`setop_sorted`).
    fn ties_differ(&self, ctx: &ExecCtx) -> bool {
        self.nondet.iter().any(Option::is_some) || self.col_types(ctx).iter().any(|t| !equal_is_identical(t))
    }

    /// Its columns' types: its first arm's (its left input may be a set operation itself), as
    /// `sort_rows_by` types them.
    fn col_types(&self, ctx: &ExecCtx) -> Vec<crate::types::DataType> {
        crate::sql::paths::colls::run_types(&self.left, ctx)
    }

    fn nondet(mut self, nondet: &[Option<String>]) -> Self {
        self.nondet = nondet.to_vec();
        self
    }

    fn planned(mut self, plan: Arc<Plan>) -> Self {
        self.plan = Some(plan);
        self
    }

    /// A UNION's arms: plan_union_children folds nested UNIONs (and UNION ALLs) into its
    /// Append.
    fn union_arms(&self) -> Vec<Arc<Plan>> {
        fn arms(p: &Arc<Plan>, top: &[Option<String>], out: &mut Vec<Arc<Plan>>) {
            match &**p {
                Plan::SetOp {
                    kind: SetOpKind::Union,
                    left,
                    right,
                    nondet,
                    ..
                } if crate::sql::plan::same_nondet(nondet, top) => {
                    arms(left, top, out);
                    arms(right, top, out);
                }
                Plan::Append { inputs, inh: None, .. } => {
                    inputs.iter().for_each(|i| arms(i, top, out));
                }
                _ => out.push(p.clone()),
            }
        }
        let mut list = Vec::new();
        arms(&self.left, &self.nondet, &mut list);
        arms(&self.right, &self.nondet, &mut list);
        list
    }

    /// A hashed UNION (a HashAggregate over its arms' Append): each arm's rows read as they
    /// come into the table, as nodeAgg reads the Append (each arm was collected whole first).
    fn hashed_union(&self, plan: &Arc<Plan>, ctx: &ExecCtx) -> Result<Option<Box<dyn HashedRows>>> {
        let colls = self.key_norms(ctx);
        match colls.iter().all(Option::is_none) {
            true => self.union_into(WholeRow, plan, ctx),
            false => self.union_into(Normed(colls), plan, ctx),
        }
    }

    fn union_into<K: DistinctKey + 'static>(&self, key: K, plan: &Arc<Plan>, ctx: &ExecCtx) -> Result<Option<Box<dyn HashedRows>>> {
        let mut table: Option<HashedDistinct<K>> = None;
        let mut key = Some(key);
        for a in &self.union_arms() {
            super::for_rows(a, ctx, |node| match &mut table {
                Some(t) => t.absorb(None, |_| node.next(ctx), ctx),
                None => {
                    let Some(first) = node.next(ctx)? else { return Ok(()) };
                    let types = output_types(&self.left, Some(&first));
                    let t = table.insert(HashedDistinct::new(key.take().expect("key"), types, true, plan, ctx));
                    t.absorb(Some(first), |_| node.next(ctx), ctx)
                }
            })?;
        }
        let Some(mut t) = table else { return Ok(None) };
        t.finish(false, ctx)?;
        Ok(Some(Box::new(t)))
    }

    /// A non-ALL UNION's rows in its sorted form `o` (`setop_sorted`), given out as its Sorts
    /// are read. Rows that can be equal and differ, and any under EXPLAIN ANALYZE (its Sorts'
    /// figures are theirs): put in the form's order before the groups are made, each arm on its
    /// own under a Merge Append. Rows identical when equal: the distinct rows, hashed as the
    /// hashed form reads its arms, then sorted on every column (no two of them tie, so that is
    /// the Unique's output).
    fn sorted_union(&self, o: &crate::sql::explain::SetOpOrder, plan: &Arc<Plan>, ctx: &ExecCtx) -> Result<Box<dyn HashedRows>> {
        let order = super::setop_sorted::Order::new(&o.cols, &self.col_types(ctx), plan, ctx);
        // (Every arm comes in the form's order, an index's, `SetOpOrder::presorted`: merged
        // as they are read, the first row of each run kept; nothing is hashed, sorted or
        // held. The planner orders arms only where equal rows are the same row, so which is
        // kept doesn't show; under EXPLAIN ANALYZE the form runs with its figures.)
        if !ctx.instrumented()
            && !self.ties_differ(ctx)
            && !o.presorted.is_empty()
            && o.presorted.iter().all(|p| *p)
            && self.key_norms(ctx).iter().all(Option::is_none)
        {
            let list = self.union_arms();
            if o.presorted.len() == list.len() && list.iter().all(|a| same_orders(a, &order.keys(), ctx)) {
                return Ok(Box::new(super::setop_sorted::union_merged(&list, order, ctx)?));
            }
        }
        if self.ties_differ(ctx) || ctx.instrumented() {
            let list = self.union_arms();
            // (The Sort over the arms, or their Merge Append, is counted at the set
            // operation's address + 1: a key of its own, apart from the Unique's, which is
            // the set operation's, as a sorted SetOp's input Sorts are at theirs + 1.)
            let counted = ctx
                .instrumented()
                .then(|| super::setop_sorted::Counted { at: Arc::as_ptr(plan) as usize + 1, arms: list.iter().map(shown_key).collect(), presorted: o.presorted.clone() });
            return super::setop_sorted::union(&list, o.merged, order, self.key_norms(ctx), counted.as_ref(), ctx);
        }
        let mut table = self.hashed_union(plan, ctx)?;
        Ok(Box::new(super::setop_sorted::sorted(
            order,
            &mut || {
                let Some(t) = &mut table else { return Ok(None) };
                let r = t.next_row(ctx)?;
                // (Its last row out: the table goes before the Sort sorts.)
                if r.is_none() {
                    table = None;
                }
                Ok(r)
            },
            ctx,
        )?))
    }

    /// A hashed INTERSECT or EXCEPT (`first` the input read first): its table filled as the
    /// inputs are read, a group's row and how many times it comes out. An empty first input
    /// leaves the other unread.
    #[inline(never)]
    fn hashed_groups(&self, first: &Arc<Plan>, second: &Arc<Plan>, ctx: &ExecCtx) -> Result<Vec<(Row, usize)>> {
        let colls = self.key_norms(ctx);
        let key = |r: &Row| -> Row { super::agg::group_key(r, &colls) };
        let est = super::pghash::setop_shape(&self.left, &self.right, self.kind == SetOpKind::Intersect, ctx).1;
        let mut table = HashedSetOp::new(est, ctx);
        let mut n = 0usize;
        super::for_rows(first, ctx, |node| {
            while let Some(r) = node.next(ctx)? {
                ctx.check()?;
                n += 1;
                table.first(r, &key, first, ctx);
            }
            Ok(())
        })?;
        note_sorted_input(first, n, ctx);
        if n == 0 {
            return Ok(Vec::new());
        }
        let mut n = 0usize;
        super::for_rows(second, ctx, |node| {
            while let Some(r) = node.next(ctx)? {
                ctx.check()?;
                n += 1;
                table.second(&r, &key);
            }
            Ok(())
        })?;
        note_sorted_input(second, n, ctx);
        Ok(table.finish(self.kind, self.all))
    }

    /// A sorted INTERSECT or EXCEPT whose first input's rows (`first`) are held: the second
    /// input read a row at a time and counted into the first's groups, none of its rows held.
    #[inline(never)]
    fn sorted_groups(
        &self,
        first: Vec<Row>,
        second: &Arc<Plan>,
        o: &crate::sql::explain::SetOpOrder,
        plan: &Arc<Plan>,
        ctx: &ExecCtx,
    ) -> Result<Vec<(Row, usize)>> {
        let order = super::setop_sorted::Order::new(&o.cols, &self.col_types(ctx), plan, ctx);
        let norms = self.key_norms(ctx);
        let (intersect, all) = (self.kind == SetOpKind::Intersect, self.all);
        let mut n = 0usize;
        let mut out = Vec::new();
        super::for_rows(second, ctx, |node| {
            let mut next = || {
                let r = node.next(ctx)?;
                n += usize::from(r.is_some());
                Ok(r)
            };
            out = super::setop_sorted::nonunion(intersect, all, first, &mut next, &order, &norms, ctx)?;
            Ok(())
        })?;
        note_sorted_input(second, n, ctx);
        Ok(out)
    }

    fn run(&self, ctx: &ExecCtx) -> Result<SetOut> {
        let (left, right) = if self.kind == SetOpKind::Union && !self.all {
            let list = self.union_arms();
            let mut rows = Vec::new();
            for a in &list {
                rows.extend(collect(a, ctx, None)?);
            }
            (rows, Vec::new())
        } else if matches!(self.kind, SetOpKind::Intersect | SetOpKind::Except) {
            // nodeSetOp: the first input read (EXCEPT's left; INTERSECT's with fewer groups,
            // generate_nonunion_paths) being empty, the other one is never read (nor what
            // evaluating it would raise).
            let swapped = self.kind == SetOpKind::Intersect
                && super::pghash::setop_shape(&self.left, &self.right, true, ctx).0;
            let (first, second) = if swapped { (&self.right, &self.left) } else { (&self.left, &self.right) };
            // (What `SortedSetOpNode` leaves to this node, composites and a SQL function's
            // statement: a hashed one's inputs are read into its table as they come.)
            if self.plan.is_some() && self.order(ctx).is_none() {
                return Ok(SetOut::Groups(self.hashed_groups(first, second, ctx)?));
            }
            let a = collect(first, ctx, None)?;
            note_sorted_input(first, a.len(), ctx);
            if a.is_empty() {
                return Ok(SetOut::Rows(Vec::new()));
            }
            // (A sorted one of rows that can be equal and differ, as composites can: its
            // second input counted into the first's groups.)
            if let (Some(o), Some(plan), true) = (self.order(ctx), self.plan.as_ref(), self.ties_differ(ctx)) {
                return Ok(SetOut::Groups(self.sorted_groups(a, second, o, plan, ctx)?));
            }
            let b = collect(second, ctx, None)?;
            note_sorted_input(second, b.len(), ctx);
            if swapped { (b, a) } else { (a, b) }
        } else {
            (collect(&self.left, ctx, None)?, collect(&self.right, ctx, None)?)
        };
        Ok(SetOut::Rows(self.combine(left, right, ctx)?))
    }

    /// Rows compare by their keys: strings under a nondeterministic collation by what it
    /// finds equal, bpchar without trailing spaces.
    fn key_norms(&self, ctx: &ExecCtx) -> Vec<Option<super::agg::KeyNorm>> {
        // (The first arm's: a three-arm UNION's left is a set operation, whose own types
        // aren't known, and its bpchar columns were then grouped with their trailing spaces.)
        let types = self.col_types(ctx);
        let width = types.len().max(self.nondet.len());
        let cat = (!self.nondet.is_empty() || types.iter().any(|t| t.own_order())).then(|| ctx.catalog());
        (0..width)
            .map(|i| {
                let c = match (&cat, self.nondet.get(i), types.get(i)) {
                    (Some(cat), Some(Some(n)), t) => match t {
                        Some(t) if t.own_order() => super::agg::string_order(cat, Some(n), t),
                        _ => crate::types::collation::by_name(cat, n),
                    }
                    .filter(|c| !c.deterministic),
                    // (Composites with fields under nondeterministic collations.)
                    (Some(cat), _, Some(t)) if t.own_order() => {
                        crate::types::collation::for_type(cat, t).filter(|c| !c.deterministic)
                    }
                    _ => None,
                };
                if matches!(types.get(i), Some(crate::types::DataType::Bpchar(_))) {
                    Some(super::agg::KeyNorm::Bpchar(c))
                } else {
                    super::agg::KeyNorm::of(c)
                }
            })
            .collect()
    }

    /// The operation over its inputs' rows (INTERSECT's and EXCEPT's in the order
    /// nodeSetOp reads them).
    fn combine(&self, left: Vec<Row>, right: Vec<Row>, ctx: &ExecCtx) -> Result<Vec<Row>> {
        let colls = self.key_norms(ctx);
        let key = |r: &Row| -> Row { super::agg::group_key(r, &colls) };
        let mut out = Vec::new();
        match self.kind {
            SetOpKind::Union if self.all => out.extend(left.into_iter().chain(right)),
            SetOpKind::Union => {
                // (One with no plan to ask. A sorted one's rows are made in `sorted_union`; a
                // hashed one, a HashAggregate over the arms' Append, reads its arms as they
                // come: `hashed_union`. Both from `next`.)
                let mut seen: HashMap<Row, ()> = HashMap::default();
                for r in left.into_iter().chain(right) {
                    if let std::collections::hash_map::Entry::Vacant(e) = seen.entry(key(&r)) {
                        e.insert(());
                        out.push(r);
                    }
                }
                return Ok(out);
            }
            SetOpKind::Intersect | SetOpKind::Except if self.plan.is_some() && self.order(ctx).is_none() => {
                return self.hashed_setop(left, right, &key, ctx);
            }
            SetOpKind::Intersect | SetOpKind::Except => {
                // (Rows that can be equal and differ: a group's row is the first of the input
                // read first, in its Sort's order.)
                if let (Some(o), Some(plan), true) = (self.order(ctx), self.plan.as_ref(), self.ties_differ(ctx)) {
                    let intersect = self.kind == SetOpKind::Intersect;
                    let swapped = intersect && super::pghash::setop_shape(&self.left, &self.right, true, ctx).0;
                    let (first, second) = if swapped { (right, left) } else { (left, right) };
                    let order = super::setop_sorted::Order::new(&o.cols, &self.col_types(ctx), plan, ctx);
                    let mut second = second.into_iter();
                    let groups = super::setop_sorted::nonunion(intersect, self.all, first, &mut || Ok(second.next()), &order, &colls, ctx)?;
                    for (row, n) in groups {
                        out.extend(std::iter::repeat_n(row, n));
                    }
                    return Ok(out);
                }
                let mut counts: HashMap<Row, usize> = HashMap::default();
                for r in right {
                    *counts.entry(key(&r)).or_insert(0) += 1;
                }
                let mut emitted: HashMap<Row, ()> = HashMap::default();
                for r in left {
                    let k = key(&r);
                    let c = counts.get(&k).copied().unwrap_or(0);
                    let keep = if self.kind == SetOpKind::Intersect {
                        if self.all {
                            if c > 0 {
                                *counts.get_mut(&k).unwrap() -= 1;
                                true
                            } else {
                                false
                            }
                        } else {
                            c > 0 && !emitted.contains_key(&k)
                        }
                    } else if self.all {
                        if c > 0 {
                            *counts.get_mut(&k).unwrap() -= 1;
                            false
                        } else {
                            true
                        }
                    } else {
                        c == 0 && !emitted.contains_key(&k)
                    };
                    if keep {
                        if !self.all {
                            emitted.insert(k.clone(), ());
                        }
                        out.push(r);
                    }
                }
                // (A sorted SetOp: its rows in the columns' order.)
                if let Some(plan) = &self.plan
                    && let Some(o) = self.order(ctx)
                {
                    sort_rows_by(&mut out, &o.cols, plan, ctx)?;
                }
            }
        }
        Ok(out)
    }
}

impl SetOpNode {
    /// HashSetOp (nodeSetOp.c) over both inputs' rows collected: `HashedSetOp`.
    fn hashed_setop(
        &self,
        left: Vec<Row>,
        right: Vec<Row>,
        key: &dyn Fn(&Row) -> Row,
        ctx: &ExecCtx,
    ) -> Result<Vec<Row>> {
        let intersect = self.kind == SetOpKind::Intersect;
        let (swapped, est) = super::pghash::setop_shape(&self.left, &self.right, intersect, ctx);
        let (left, right, lplan) = if swapped {
            (right, left, &self.right)
        } else {
            (left, right, &self.left)
        };
        let mut table = HashedSetOp::new(est, ctx);
        for r in left {
            ctx.check()?;
            table.first(r, key, lplan, ctx);
        }
        for r in right {
            ctx.check()?;
            table.second(&r, key);
        }
        let mut out = Vec::new();
        for (row, n) in table.finish(self.kind, self.all) {
            out.extend(std::iter::repeat_n(row, n));
        }
        Ok(out)
    }
}

/// HashSetOp's table (nodeSetOp.c): the first input's rows grouped in a TupleHashTable, a
/// group its first row and both inputs' counts; the second input's rows are only counted, into
/// the groups that are there. Fed a row at a time: it holds a row a group.
struct HashedSetOp {
    index: HashMap<Row, usize>,
    groups: Vec<(Row, usize, usize)>,
    /// The table's order (its first row's types tell how its keys hash).
    order: Option<super::pghash::GroupOrder>,
    /// The table's size: the planner's estimate of the groups in hash_mem.
    nbuckets: u64,
}

impl HashedSetOp {
    /// The table for a SetOp of `est` estimated groups.
    fn new(est: f64, ctx: &ExecCtx) -> HashedSetOp {
        HashedSetOp {
            index: HashMap::default(),
            groups: Vec::new(),
            order: None,
            nbuckets: super::pghash::setop_nbuckets(est, super::pghash::hash_mem(ctx)),
        }
    }

    /// A row of the first input (`plan`).
    fn first(&mut self, r: Row, key: &dyn Fn(&Row) -> Row, plan: &Plan, ctx: &ExecCtx) {
        let HashedSetOp { index, groups, order, nbuckets } = self;
        // (Sized as it is made: a row's lookup goes into the table, none is kept for later.)
        let order = order.get_or_insert_with(|| {
            let mut o = super::pghash::GroupOrder::new(output_types(plan, Some(&r)), ctx);
            o.size(*nbuckets);
            o
        });
        let k = key(&r);
        let g = match index.get(&k) {
            Some(g) => *g,
            None => {
                groups.push((r, 0, 0));
                index.insert(k.clone(), groups.len() - 1);
                groups.len() - 1
            }
        };
        groups[g].1 += 1;
        order.row(&k, g);
    }

    /// A row of the second input.
    fn second(&mut self, r: &Row, key: &dyn Fn(&Row) -> Row) {
        if let Some(g) = self.index.get(&key(r)) {
            self.groups[*g].2 += 1;
        }
    }

    /// The groups in the table's order, each with how many times the operation keeps it.
    fn finish(self, kind: SetOpKind, all: bool) -> Vec<(Row, usize)> {
        let Some(mut order) = self.order else { return Vec::new() };
        let mut groups: Vec<Option<(Row, usize, usize)>> = self.groups.into_iter().map(Some).collect();
        let mut out = Vec::new();
        for g in order.order(self.nbuckets) {
            // (The table's order names each group once.)
            debug_assert!(groups[g].is_some(), "a group ordered twice");
            let Some((row, l, r)) = groups[g].take() else { continue };
            let n = match (kind, all) {
                (SetOpKind::Intersect, false) => usize::from(l > 0 && r > 0),
                (SetOpKind::Intersect, true) => l.min(r),
                (_, false) => usize::from(l > 0 && r == 0),
                (_, true) => l.saturating_sub(r),
            };
            if n > 0 {
                out.push((row, n));
            }
        }
        out
    }
}

impl Node for SetOpNode {
    /// A sorted form's rows come in its columns' order.
    fn output_order(&self, ctx: &ExecCtx) -> Option<Vec<(usize, bool, bool)>> {
        if self.all && self.kind == SetOpKind::Union {
            return None;
        }
        Some(self.order(ctx)?.cols.iter().map(|&c| (c, false, false)).collect())
    }

    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(rows) = &mut self.rows {
            return rows.next_row(ctx);
        }
        if self.out.is_none() {
            // (A hashed UNION: its arms read as they come, its rows a batch at a time. A sorted
            // one: its rows as its Sorts give them.)
            if self.kind == SetOpKind::Union
                && !self.all
                && let Some(plan) = self.plan.clone()
            {
                self.out = Some(Vec::new().into_iter());
                self.rows = match self.order(ctx).cloned() {
                    Some(o) => Some(self.sorted_union(&o, &plan, ctx)?),
                    None => self.hashed_union(&plan, ctx)?,
                };
                if let Some(rows) = &mut self.rows {
                    return rows.next_row(ctx);
                }
            } else {
                match self.run(ctx)? {
                    SetOut::Rows(rows) => self.out = Some(rows.into_iter()),
                    SetOut::Groups(groups) => {
                        self.out = Some(Vec::new().into_iter());
                        self.groups = Some(groups.into_iter());
                    }
                }
            }
        }
        // (A group kept more than once: its other copies, the last moved out.)
        if let Some((row, n)) = self.copies.as_mut() {
            if *n > 1 {
                *n -= 1;
                return Ok(Some(row.clone()));
            }
            return Ok(self.copies.take().map(|(r, _)| r));
        }
        if let Some(groups) = &mut self.groups {
            return Ok(match groups.next() {
                Some((row, 1)) => Some(row),
                Some((row, n)) => {
                    debug_assert!(n > 0, "a group that comes out no times");
                    self.copies = Some((row.clone(), n - 1));
                    Some(row)
                }
                None => None,
            });
        }
        Ok(self.out.as_mut().unwrap().next())
    }
}

struct AppendNode {
    inputs: Vec<Arc<Plan>>,
    i: usize,
    cur: Option<BoxNode>,
    /// UPDATE / DELETE of an inheritance tree: the members' AFTER triggers fire once all
    /// rows are done, row events first, as Postgres's after-trigger queue does.
    dml: bool,
    done: Vec<BoxNode>,
    /// The parent's transition tables take the members' rows.
    capture: bool,
    /// Each input is a command of its own (a rule's actions and the statement): it sees
    /// what the ones before it wrote.
    commands: bool,
    /// The first Async Foreign Scan member (the members' requests sent when the Append
    /// starts) and the members' nodes opened then, by place.
    first_async: Option<usize>,
    pre: Vec<(usize, BoxNode)>,
}

impl Node for AppendNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        loop {
            if self.cur.is_none() {
                let Some(p) = self.inputs.get(self.i) else {
                    if self.dml {
                        let mut done = std::mem::take(&mut self.done);
                        if self.capture && !done.is_empty() {
                            capture_into_parent(&mut done);
                        }
                        super::trigger::batch(ctx, || {
                            for n in &mut done {
                                n.end(ctx, false)?;
                            }
                            for n in &mut done {
                                n.end(ctx, true)?;
                            }
                            Ok(())
                        })?;
                    }
                    return Ok(None);
                };
                if self.commands {
                    if self.i > 0 {
                        ctx.next_command();
                    }
                    // (What the ones before it had open is closed.)
                    let mut open = Vec::new();
                    crate::sql::binder::perms::plan_reads(p, true, &mut open);
                    ctx.sess.uses(open.into_iter().map(|o| (o, crate::session::state::Use::Writes)));
                }
                // (ExecAppendAsyncBegin: each async member's request goes out now, one per
                // connection: a member sharing one sends its own when its turn comes.)
                if self.i == 0
                    && let Some(k) = self.first_async
                {
                    let mut used = Vec::new();
                    for j in k..self.inputs.len() {
                        let q = self.inputs[j].clone();
                        let Some(key) = crate::ext::postgres_fdw::scan::async_conn(&q, ctx) else { continue };
                        if used.contains(&key) {
                            continue;
                        }
                        used.push(key);
                        let mut n = open(&q, ctx)?;
                        n.prefetch(ctx)?;
                        self.pre.push((j, n));
                    }
                }
                ctx.defer_after.set(self.dml);
                ctx.capture.set(self.capture && self.i > 0);
                let pre = self.pre.iter().position(|(j, _)| *j == self.i).map(|x| self.pre.remove(x).1);
                let opened = match pre {
                    Some(n) => Ok(n),
                    None => open(p, ctx),
                };
                ctx.defer_after.set(false);
                ctx.capture.set(false);
                let opened = opened?;
                if self.dml && self.i == 0 {
                    self.capture = opened.captures();
                }
                self.cur = Some(opened);
                self.i += 1;
            }
            match self.cur.as_mut().unwrap().next(ctx)? {
                Some(r) => return Ok(Some(r)),
                None => {
                    let n = self.cur.take().unwrap();
                    if self.dml {
                        self.done.push(n);
                    }
                }
            }
        }
    }
}

/// The partitions of an Append left once the clauses' values known `by` then prune (run-time
/// partition pruning).
pub fn runtime_pruned(
    inputs: &[Arc<Plan>],
    by: crate::sql::binder::partition::Known,
    ctx: &ExecCtx,
) -> Vec<Arc<Plan>> {
    /// A member's scan and the clauses over its rows (a filter above the projection to the
    /// parent's columns is read through it).
    fn member(p: &Plan) -> Option<(&crate::sql::plan::ScanPlan, Vec<Expr>)> {
        match p {
            // (Its index conditions too: a parameterized scan's join clauses.)
            Plan::Scan(s) => {
                let mut quals: Vec<Expr> = s.filter.iter().cloned().collect();
                if let crate::sql::plan::Access::Index { quals: iq, .. } = &s.access {
                    for q in iq {
                        if !quals.iter().any(|x| x.same_as(&q.orig)) {
                            quals.push(q.orig.clone());
                        }
                    }
                }
                Some((s, quals))
            }
            // (A UNION ALL arm's projection: whatever it computes, the scan's quals are its
            // own.)
            Plan::Project { input, .. } if matches!(&**input, Plan::Scan(_)) => member(input),
            Plan::Project { input, exprs }
                if exprs
                    .iter()
                    .all(|e| matches!(e, Expr::Col(..) | Expr::Const(..))) =>
            {
                member(input)
            }
            Plan::Filter { input, pred } => {
                let (s, mut quals) = member(input)?;
                // Over the projection's output: its columns are the scan's.
                let pred = match &**input {
                    Plan::Project { exprs, .. } => pred
                        .clone()
                        .transform(&mut |e| match e {
                            Expr::Col(i, _) => Ok(exprs.get(i).cloned().unwrap_or(e)),
                            e => Ok(e),
                        })
                        .ok()?,
                    _ => pred.clone(),
                };
                quals.push(pred);
                Some((s, quals))
            }
            _ => None,
        }
    }
    // (An Append of one member is no Append at all: set_append_references removes it, and
    // its run-time pruning with it.)
    if inputs.len() == 1 {
        return inputs.to_vec();
    }
    // (enable_partition_pruning off: none pruned when the plan runs either.)
    let on = ctx
        .sess
        .settings
        .borrow()
        .get_raw("enable_partition_pruning")
        .is_none_or(|v| !matches!(v.as_str(), "off" | "false" | "0"));
    inputs
        .iter()
        .filter(|p| match member(p) {
            Some((s, quals)) if on && !quals.is_empty() => match &s.part {
                Some(levels) => {
                    !crate::sql::binder::partition::pruned_at(&quals, levels, by, &mut |e| {
                        crate::sql::expr::eval(e, &[], ctx)
                    })
                }
                None => true,
            },
            _ => true,
        })
        .cloned()
        .collect()
}

/// Hand the members' captured rows to the parent (the first member), as its rows.
fn capture_into_parent(done: &mut [BoxNode]) {
    let Some(root) = done[0].dml_table() else {
        return;
    };
    let mut rows = Vec::new();
    for n in done[1..].iter_mut() {
        let got = n.take_captured();
        let Some(t) = n.dml_table().filter(|_| !got.is_empty()) else {
            continue;
        };
        let map: Vec<Option<usize>> = root
            .columns
            .iter()
            .map(|c| {
                if c.dropped {
                    None
                } else {
                    t.column_index(&c.name)
                }
            })
            .collect();
        let conv = |r: &Row| -> Row {
            map.iter()
                .map(|m| m.map_or(Value::Null, |j| r[j].clone()))
                .collect()
        };
        for a in got {
            rows.push(super::trigger::AfterRow {
                event: a.event,
                old: a.old.as_ref().map(conv),
                new: a.new.as_ref().map(conv),
                key: Vec::new(),
            });
        }
    }
    done[0].add_captured(rows);
}

/// A join condition's kernel, boxed and compiled apart: `open_node`, on the stack of every
/// plan level (and of every level of a recursive SQL function), stays its size.
#[inline(never)]
fn compile_boxed(cond: Option<&Expr>) -> Option<Box<super::kernel::K>> {
    cond.and_then(super::kernel::compile).map(Box::new)
}

/// An outer and an inner row read as their concatenation (`NestLoopNode::cond_kernel`).
struct Pair<'a>(&'a [Value], &'a [Value]);

impl super::kernel::Cols for Pair<'_> {
    #[inline]
    fn col(&self, i: usize) -> Option<&Value> {
        if i < self.0.len() { self.0.get(i) } else { self.1.get(i - self.0.len()) }
    }
}

/// A join's outer row isn't as wide as its plan: the inner row's columns, numbered after all of
/// its, would be read as others. An error, never another column's value.
#[cold]
#[inline(never)]
fn misfit(got: usize, want: usize) -> crate::error::Error {
    crate::error::internal(format!("a join's outer row has {got} columns for {want}"))
}

fn concat_rows(l: &[Value], r: &[Value]) -> Row {
    let mut out = Vec::with_capacity(l.len() + r.len());
    out.extend_from_slice(l);
    out.extend_from_slice(r);
    out
}

/// A Memoize over a nested loop's parameterized inner side: the inner rows for each set
/// of key values, run once per distinct set (counted under `key` for EXPLAIN ANALYZE).
struct Memoize {
    keys: Vec<Expr>,
    key: usize,
    /// Per key: its rows, its place in the LRU order, its bytes.
    cache: HashMap<Vec<Value>, (Rc<Vec<Row>>, u64, u64)>,
    /// Cache Mode: binary: keys equal only as they are (`Value::same_image`): the inner side
    /// may show the value itself, and `1` isn't `1.0`. Kept under `Value::image_key`.
    binary: bool,
    /// The key values themselves where their images are the key: an entry's bytes are theirs.
    vals: Vec<Value>,
    /// The cached tuples' columns (`plan::Memo::tlist`; None: the whole row).
    tlist: Option<Vec<usize>>,
    /// The entries by last use (oldest first), the bytes they take and hash_mem's limit:
    /// past it the least recently used go (cache_reduce_memory).
    lru: std::collections::BTreeMap<u64, Vec<Value>>,
    stamp: u64,
    mem: u64,
    limit: u64,
}

/// Nested loop: the right side is materialised once, or re-run per left row for LATERAL.
struct NestLoopNode {
    kind: JoinKind,
    left: BoxNode,
    /// The outer side's plan and the columns it was opened with: opened again by a rescan
    /// (ExecReScanNestLoop) when the outer node can't rescan itself (a sequential scan).
    left_plan: Arc<Plan>,
    left_need: Option<Vec<bool>>,
    right_plan: Arc<Plan>,
    cond: Option<Expr>,
    /// The condition compiled (`exec::kernel`), checked on the outer and inner row in place:
    /// a pair is copied into one row only once it passes (a catalog join's filter rejecting
    /// thousands of pairs of wide rows copied each).
    cond_kernel: Option<Box<super::kernel::K>>,
    /// Those of `params` that are values of a row further out.
    passed: Option<Rc<super::kept::Passed>>,
    params: Vec<Expr>,
    nleft: usize,
    nright: usize,
    right: Option<Rc<Vec<Row>>>,
    /// Without a displayed Materialize, report each actual reuse of this run's input.
    report_rescans: bool,
    right_stats: Vec<(usize, super::NodeStats)>,
    right_matched: Vec<bool>,
    /// The outer row, its inner rows (with the next one's place) and whether one matched.
    cur: Option<(Row, InnerRows, bool)>,
    /// A parameterized inner side kept open across outer rows and rescanned for each
    /// (`streams`), once opened; an unparameterized one's Material node past work_mem
    /// (`held_right`).
    inner: Option<BoxNode>,
    unmatched_right: Option<usize>,
    memo: Option<Memoize>,
    /// A RIGHT / FULL join whose right side reads only an enclosing query's values: run
    /// once, its rows' matches kept.
    fixed: bool,
    /// Its plan's instrumentation key (EXPLAIN ANALYZE's rows the join filter removed).
    key: usize,
    /// The joined rows' columns anything reads (None: all).
    keep: Option<Box<[bool]>>,
    /// Its inner scans run in a parallel scan's workers below (`lookup`): the level of its
    /// rows (`pipe::ALL`: not), and the stage (its statistics are counted as it ends).
    level: u8,
    tried: bool,
    stage: Option<Arc<super::pipe::Stage>>,
    /// Rescans of the join (a correlated SubPlan's tree run again for its next outer row).
    rescans: u32,
    /// An unparameterized inner side's node, kept once the join has been rescanned and
    /// rescanned for each collection of its rows (they may read the enclosing row), not
    /// opened again.
    right_node: Option<BoxNode>,
    /// The joined rows' columns a projection above takes (`project_columns`): each row made
    /// of them alone, from the outer and inner rows where they are.
    pick: Option<Box<[u32]>>,
    /// Every row of the join will be read (`Node::read_whole`), and its inner index scans
    /// read a batch of outer rows at a time (`Ahead`), once tried (`whole`: asked, not tried
    /// yet).
    whole: bool,
    /// Neither the outer plan nor the consumer can fail between probes.
    batch_safe: bool,
    /// Its reader takes every row, and nothing it computes of them can fail.
    takes_all: bool,
    bitmap_outer: bool,
    ahead: Option<Box<Ahead>>,
}

/// Inner rows a batch of a serial nested loop's outer rows fetches together, about: the
/// batch's outer rows are as many as fetched that many inner rows in the batch before, the
/// first batch's one. (TPC-H q02's build side, 80 inner rows an outer row, plain dist: 2.173 G
/// rescanning per outer row; 1.944 G at 128, 1.964 at 512, 1.972 at 2,048, 1.990 at 16,384,
/// 1.938 with every outer row in one batch, whose rows a multi-get reads in the table's
/// order; q11 0.727, 0.632, 0.647, 0.651, 0.657, 0.656. Cycles rose with the batch: at
/// 16,384 q02 took 4 to 11% more than rescanning, a batch's rows decoded long after its
/// multi-get sought them.)
const AHEAD_ROWS: usize = 128;
/// Outer rows of a batch, at most (`pipe`'s `LOOKUP_BATCH`: the outer rows a parallel scan's
/// workers look up together).
const AHEAD_MAX: usize = 64;
/// Index entries of a batch, at most (`LookupScratch::bound`): a batch that finds more (an
/// outer row whose key has that many rows) goes to the serial join, which reads an inner
/// scan's rows a few at a time and holds none of them.
const AHEAD_ENTRIES: usize = 4096;

/// A serial nested loop's inner index scans a batch of outer rows at a time, when every row
/// of the join will be read (`Node::read_whole`: a hash join's build side, an aggregate's
/// input): the batch's outer rows are read first, then their index entries, then every
/// entry's row by one sorted multi-get (`Lookup::batch`, as a parallel scan's workers run
/// it), each row decoded once into the columns the join reads, where the join rescanning its
/// inner side per outer row pays the scan node's calls for every row (TPC-H q02's build
/// side: 80 partsupp rows of each of 1,984 suppliers; q11's two joins the same). The joined
/// rows, their order and the scans' counts are the serial join's; a batch with a row a
/// kernel leaves to `eval`, or with more index entries than a batch holds, is run the serial
/// way, its counts dropped (three such batches running: the rest of the join too).
struct Ahead {
    lk: Box<super::lookup::Lookup>,
    sc: super::lookup::LookupScratch,
    /// The batch's outer rows, each one's inner rows (`rows`: the table's columns a row) and
    /// the outer row and inner row the join is at.
    ls: Vec<Row>,
    got: Vec<super::lookup::Got>,
    rows: Vec<Value>,
    at: usize,
    pos: Option<usize>,
    /// Index whose scans and matches are counted as the join consumes them.
    tie_index: Option<u32>,
    /// The next batch's outer rows.
    size: usize,
    /// The batch's rows go to the serial join (the lookup left one to it), and the batches
    /// left so one after another (after a few: the rest of the join).
    serial: bool,
    left: u32,
    /// An outer row at a time (`Lookup::rows`): a unique key of a small table, whose rows the
    /// lookup keeps by key (`Lookup::batches` false: a batch's sorts and searches would cost
    /// more than they save; TPC-H q02's SubPlan looks up 4 suppliers and their nations a
    /// run, 1,309 runs).
    rowwise: bool,
    /// Modelled ties and full unique keys (even past the heap model)
    /// must finish this probe before a fallible outer can advance.
    single_probe: bool,
}

/// A lookup's remaining inner matches for the same outer row. The projection
/// is in column order, so only its suffix changes.
pub struct ProjectedTail<'a> {
    rows: std::slice::ChunksExactMut<'a, Value>,
    cols: &'a [u32],
    nleft: usize,
}

impl ProjectedTail<'_> {
    pub(super) fn inner_width(&self) -> usize {
        self.cols.len()
    }

    /// Keep the outer values and move the inner ones as `ahead_step` would.
    pub(super) fn advance(&mut self, row: &mut [Value], ctx: &ExecCtx) -> Result<bool> {
        let Some(inner) = self.rows.next() else { return Ok(false) };
        ctx.check()?;
        let from = row.len() - self.cols.len();
        for (v, &c) in row[from..].iter_mut().zip(self.cols) {
            *v = std::mem::replace(&mut inner[c as usize - self.nleft], Value::Null);
        }
        Ok(true)
    }
}

/// Whether the probe reads a bitmap, and whether advancing to the next
/// outer row can be done without an expression failing. A failure during
/// read-ahead would skip the inner scans for the rows already collected.
fn probe_batch(p: &Plan, ctx: &ExecCtx) -> (bool, bool) {
    use crate::sql::plan::{Access, BitmapQual, JoinMethod};
    use super::kernel::{compile, StoredCmps};
    match p {
        Plan::Scan(s) => {
            let plain = match &s.access {
                Access::Seq => true,
                Access::Bitmap(q, _) => matches!(&**q, BitmapQual::Index { index, .. } if index.method == "btree"),
                Access::Index { .. } | Access::Unplanned => s.index.as_ref().is_none_or(|(ix, _)| ix.method == "btree"),
                _ => false,
            };
            let safe = plain && s.mark.is_none() && s.sample.is_none() && s.current_of.is_none()
                && s.table.foreign.is_none() && !s.table.columns.iter().any(|c| c.virtual_gen)
                && s.filter.as_ref().is_none_or(|f| compile(f).as_ref().and_then(StoredCmps::of).is_some_and(|c| c.exact()));
            (matches!(s.access, Access::Bitmap(..)), safe)
        }
        Plan::Join { kind, left, right, hash, cond, params, meta, nleft, nright } => {
            let (bitmap, safe) = probe_batch(left, ctx);
            if !safe || cond.is_some() {
                return (bitmap, false);
            }
            // The hash build finishes before the first match. Only the
            // probe and its key expressions run between matches.
            if let Some((keys, _)) = hash {
                return (bitmap, params.is_empty() && !meta.swapped && meta.method != Some(JoinMethod::Merge)
                    && keys.iter().all(|e| matches!(e, Expr::Col(..))));
            }
            // A lower nested loop also evaluates its inner scan for
            // each row. Require the same proof as for this lookup.
            let lookup = !bitmap && params.iter().all(|e| matches!(e, Expr::Col(..) | Expr::Const(..)))
                && matches!(&**right, Plan::Scan(s) if !s.table.columns.iter().any(|c| c.virtual_gen))
                && super::lookup::Lookup::new(*kind, right, params, None, *nleft, *nright, None, true, ctx)
                    .ok().flatten().is_some_and(|l| l.accepts_bitmap_batch());
            (bitmap, lookup)
        }
        Plan::Project { input, .. } | Plan::Filter { input, .. } => (probe_batch(input, ctx).0, false),
        _ => (false, false),
    }
}

/// Whether running `p` shows in nothing but its rows, its errors and its scans' counts
/// whenever it runs: no volatile call and no data change (`plan_observable`), and no function
/// of the user's at all (a stable one may raise a notice).
fn plan_silent(p: &Plan) -> bool {
    fn user_call(e: &Expr) -> bool {
        let mut u = false;
        e.walk(&mut |x| match x {
            Expr::Call(d, ..) if d.oid >= crate::catalog::FIRST_USER_OID => u = true,
            Expr::Subquery(s) => u |= s.func.is_some() || user_calls(&s.plan),
            _ => {}
        });
        u
    }
    fn user_calls(p: &Plan) -> bool {
        let mut es = Vec::new();
        crate::sql::explain::node_exprs(p, &mut es);
        es.iter().any(|e| user_call(e)) || crate::sql::explain::plan_inputs(p).iter().any(|c| user_calls(c))
    }
    !crate::sql::explain::plan_observable(p) && !user_calls(p)
}

/// What `NestLoopNode::ahead_step` gives: a joined row, or the next outer row to join the
/// serial way (None: the outer side has ended).
enum AheadStep {
    Row(Row),
    Outer(Option<Row>),
}

/// A nested loop's inner rows for one outer row: collected (a Material's, a memo's, a
/// fixed or unparameterized side's), or read from the inner node as the join asks, under
/// the outer row's parameters.
enum InnerRows {
    Rows(Rc<Vec<Row>>, usize),
    Stream(Rc<Row>),
}

/// An unparameterized inner side's rows: in memory, or in a Material node past work_mem.
enum Held {
    Mem(Vec<Row>),
    Material(BoxNode),
}

/// A nested loop's unparameterized inner side past work_mem, as PostgreSQL's Materialize
/// over it holds it: a tuplestore (on disk when its count of the tuples passes work_mem),
/// read from its first row again on each rescan (ExecReScanMaterial).
struct MaterialNode {
    store: super::tuplestore::Tuplestore,
    slot: usize,
    /// The Materialize's plan node (EXPLAIN ANALYZE's figures).
    key: usize,
}

impl MaterialNode {
    /// The side's rows read so far (`rows`, then `r`) and the rest of `node`'s, stored;
    /// under EXPLAIN ANALYZE the store's figures are the Materialize's (plan node `key`).
    #[allow(clippy::too_many_arguments)]
    fn fill(rows: Vec<Row>, r: Row, mut node: BoxNode, types: Vec<crate::types::DataType>, cols: Option<Vec<bool>>, key: usize, ctx: &ExecCtx) -> Result<Held> {
        let mut store = super::tuplestore::Tuplestore::new(types, false, ctx).with_cols(cols);
        for r in rows {
            store.put(r, None, ctx)?;
        }
        store.put(r, None, ctx)?;
        while let Some(r) = node.next(ctx)? {
            store.put(r, None, ctx)?;
        }
        if let Some(rows) = store.take_rows() {
            return Ok(Held::Mem(rows));
        }
        if let Some(instr) = ctx.instr.borrow().as_ref() {
            let (disk, bytes) = store.stats();
            instr.update(key, |s| {
                let (d0, b0) = s.material.unwrap_or_default();
                s.material = Some((d0 || disk, b0.max(bytes)));
            });
        }
        let slot = store.reader();
        Ok(Held::Material(Box::new(MaterialNode { store, slot, key })))
    }
}

impl Node for MaterialNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        self.store.read(self.slot, ctx)
    }

    fn rescan(&mut self, ctx: &ExecCtx) -> Result<bool> {
        self.store.close_reader(self.slot);
        self.slot = self.store.reader();
        // (Read from its start again: the file's last block is written out, and the store's
        // size is every byte from here on.)
        if let Some(instr) = ctx.instr.borrow().as_ref() {
            self.store.read_from_start();
            let (disk, bytes) = self.store.stats();
            instr.update(self.key, |s| {
                let (d0, b0) = s.material.unwrap_or_default();
                s.material = Some((d0 || disk, b0.max(bytes)));
            });
        }
        Ok(true)
    }

    fn can_rescan(&self) -> bool {
        true
    }
}

/// Snapshot only work owned by this inner input. Lazy InitPlans and enclosing CTE
/// producers can run during collection, but are not rescanned with the input.
fn rescan_snapshot(plan: &Arc<Plan>, instr: &super::Instr, enclosing: bool) -> HashMap<usize, super::NodeStats> {
    use crate::sql::expr::SubqueryKind;
    use crate::sql::plan::{Access, BitmapQual, IndexBounds};

    fn bounds<'a>(b: &'a IndexBounds, exprs: &mut Vec<&'a Expr>) {
        exprs.extend(b.eq.iter().chain(&b.any));
        exprs.extend(b.lower.iter().chain(&b.upper).map(|v| &v.0));
        exprs.extend(b.order.iter().map(|k| &k.expr));
        if let Some(skip) = &b.skip {
            bounds(&skip.bounds, exprs);
        }
    }
    fn bitmap<'a>(q: &'a BitmapQual, exprs: &mut Vec<&'a Expr>, instr: &super::Instr, before: &mut HashMap<usize, super::NodeStats>) {
        let key = q as *const BitmapQual as usize;
        before.insert(key, instr.get(key).unwrap_or_default());
        match q {
            BitmapQual::Index { quals, pred, bounds: b, .. } => {
                exprs.extend(quals.iter().flat_map(|q| [&q.expr, &q.orig]));
                exprs.extend(pred);
                bounds(b, exprs);
            }
            BitmapQual::And(inputs) | BitmapQual::Or(inputs) => {
                for q in inputs {
                    bitmap(q, exprs, instr, before);
                }
            }
        }
    }
    fn visit(p: &Arc<Plan>, instr: &super::Instr, enclosing: bool, before: &mut HashMap<usize, super::NodeStats>) {
        let key = Arc::as_ptr(p) as usize;
        if before.contains_key(&key) {
            return;
        }
        before.insert(key, instr.get(key).unwrap_or_default());
        let mut exprs = Vec::new();
        crate::sql::explain::node_exprs(p, &mut exprs);
        if let Plan::Scan(s) = p.as_ref() {
            let key = &**s as *const crate::sql::plan::ScanPlan as usize;
            before.insert(key, instr.get(key).unwrap_or_default());
            exprs.extend(s.current_of.as_ref());
            if let Some((_, b)) = &s.index {
                bounds(b, &mut exprs);
            }
            match &s.access {
                Access::Index { quals, .. } => exprs.extend(quals.iter().flat_map(|q| [&q.expr, &q.orig])),
                Access::Bitmap(q, _) => bitmap(q, &mut exprs, instr, before),
                Access::Tid { quals, .. } | Access::TidRange(quals) => exprs.extend(quals),
                _ => {}
            }
        }
        if let Plan::Join { meta, .. } = p.as_ref()
            && meta.memoize.is_some()
        {
            before.insert(key + 1, instr.get(key + 1).unwrap_or_default());
        }
        for e in exprs {
            e.walk(&mut |e| {
                if let Expr::Subquery(s) = e {
                    // Enclosing-only parameters are cached per outer frame. ANY/ALL
                    // with parameters are SubPlans, rescanned at every call.
                    let mut rescanned = !enclosing || matches!(s.kind, SubqueryKind::Any | SubqueryKind::All);
                    for param in &s.params {
                        param.walk(&mut |e| match e {
                            Expr::Col(..) | Expr::Subquery(_) => rescanned = true,
                            Expr::Call(d, ..) if d.volatility == 'v' => rescanned = true,
                            _ => {}
                        });
                    }
                    if !s.params.is_empty() && rescanned {
                        visit(&s.plan, instr, true, before);
                    }
                }
            });
        }
        // CTEs defined here are owned here; a CteScan alone does not own its producer.
        if let Plan::With { ctes, .. } = p.as_ref() {
            for (_, p) in ctes {
                visit(p, instr, enclosing, before);
            }
        }
        for child in crate::sql::explain::plan_inputs(p) {
            visit(child, instr, enclosing, before);
        }
    }
    let mut before = HashMap::default();
    visit(plan, instr, enclosing, &mut before);
    before
}

impl NestLoopNode {
    /// Where joined column `c` is in the rows it makes (`pick`).
    fn at(&self, c: usize) -> Option<usize> {
        match &self.pick {
            Some(p) => p.iter().position(|&x| x as usize == c),
            None => Some(c),
        }
    }

    /// A whole joined row as a projection above takes it (`pick`), its picked values moved.
    fn picked(&self, mut r: Row) -> Row {
        match &self.pick {
            Some(p) => p.iter().map(|&c| r.get_mut(c as usize).map_or(Value::Null, |v| std::mem::replace(v, Value::Null))).collect(),
            None => r,
        }
    }

    /// Whether the inner side is read as ExecNestLoop reads it: rescanned per outer row
    /// (ExecReScan with the new parameters) and its rows taken as the join asks, not
    /// collected first (a plan that can't rescan is opened again for each outer row). A
    /// parameterized side without a memo (Memoize collects); not under EXPLAIN ANALYZE (each open counts a loop) or outside a
    /// running statement (collecting runs it as one).
    fn streams(&self, ctx: &ExecCtx) -> bool {
        !self.params.is_empty()
            && self.memo.is_none()
            && !self.fixed
            && !ctx.instrumented()
            && ctx.snapshot().is_some()
            && ctx.temp_cleanup.active()
    }

    /// The inner node read again for the outer row whose parameters are `p`: rescanned,
    /// or opened (the first time, or when it can't rescan).
    fn open_inner(&mut self, p: &Rc<Row>, ctx: &ExecCtx) -> Result<()> {
        if let Some(n) = self.inner.as_mut()
            && ctx.with_outer_again(p.clone(), self.passed.as_ref(), || n.rescan(ctx))?
        {
            return Ok(());
        }
        // (The last one goes first: its scan's marks are made as it ends.)
        self.inner = None;
        let need = self.keep.as_ref().map(|k| (self.nleft..self.nleft + self.nright).map(|i| k.get(i).copied().unwrap_or(false)).collect());
        self.inner = Some(ctx.with_outer_again(p.clone(), self.passed.as_ref(), || open_need(&self.right_plan, need, ctx))?);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        kind: JoinKind,
        left: BoxNode,
        left_plan: Arc<Plan>,
        left_need: Option<Vec<bool>>,
        right_plan: Arc<Plan>,
        cond: Option<Expr>,
        params: Vec<Expr>,
        nleft: usize,
        nright: usize,
    ) -> Self {
        let fixed = matches!(kind, JoinKind::Right | JoinKind::Full)
            && !params.is_empty()
            && params.iter().all(|e| e.columns().is_empty());
        NestLoopNode {
            kind,
            left,
            left_plan,
            left_need,
            right_plan,
            cond_kernel: compile_boxed(cond.as_ref()),
            cond,
            passed: super::kept::passed(&params),
            params,
            nleft,
            nright,
            right: None,
            report_rescans: false,
            right_stats: Vec::new(),
            right_matched: Vec::new(),
            cur: None,
            inner: None,
            unmatched_right: None,
            memo: None,
            fixed,
            key: 0,
            keep: None,
            level: super::pipe::ALL,
            tried: false,
            stage: None,
            rescans: 0,
            right_node: None,
            pick: None,
            whole: false,
            batch_safe: false,
            takes_all: false,
            bitmap_outer: false,
            ahead: None,
        }
    }

    /// Whether a rescan can start the join over in place: a join that returns no unmatched
    /// inner rows and keeps nothing across outer rows but what a new outer row replaces (no
    /// memo, no fixed side), run on this thread (no lookup stage in a parallel scan's workers).
    fn rescannable(&self) -> bool {
        matches!(self.kind, JoinKind::Inner | JoinKind::Left | JoinKind::Semi | JoinKind::Anti)
            && self.memo.is_none()
            && !self.fixed
            && self.stage.is_none()
            && self.level == super::pipe::ALL
    }

    /// Its inner scans as a stage a parallel scan's workers run (`lookup`), when they can
    /// be one.
    fn lookup_stage(&mut self, ctx: &ExecCtx, output: bool) -> Result<Option<Arc<super::pipe::Stage>>> {
        // (A memoized inner side scans once per distinct key: its scans' counts differ.)
        if self.memo.is_some() || self.fixed || self.right.is_some() {
            return Ok(None);
        }
        let lk = super::lookup::Lookup::new(
            self.kind,
            &self.right_plan,
            &self.params,
            self.cond.as_ref(),
            self.nleft,
            self.nright,
            self.keep.clone(),
            self.whole,
            ctx,
        )?;
        // A worker reads multiple outer rows before handing back a match.
        let lk = lk.filter(|l| (!self.bitmap_outer && l.tie_index().is_none())
            || (self.batch_safe && l.accepts_bitmap_batch()));
        let st = lk.map(|mut l| {
            // A row batch would copy the final pair immediately. Reserve space
            // in the preceding join's rows and let the last match take them.
            l.row_batch = output && matches!(&*self.left_plan, Plan::Join { .. })
                && matches!(l.kind, JoinKind::Inner | JoinKind::Left);
            Arc::new(super::pipe::Stage::Lookup(Box::new(l)))
        });
        self.stage = st.clone();
        Ok(st)
    }

    /// The stage's statistics so far (`Lookup::flush`).
    fn flush(&self, ctx: &ExecCtx) {
        if let Some(st) = &self.stage
            && let super::pipe::Stage::Lookup(l) = &**st
        {
            l.flush(ctx);
        }
    }

    /// The inner side's rows, read with only the columns the join's output and condition
    /// read (the others NULL: a scan doesn't decode them). Once the join has been rescanned,
    /// an unparameterized side's node is kept and rescanned for the next collection (a
    /// SubPlan's tree run per outer row: the inner side reads the enclosing row).
    fn collect_right(&mut self, ctx: &ExecCtx) -> Result<Vec<Row>> {
        let kept = self.rescans > 0 && self.params.is_empty() && !ctx.instrumented();
        if kept && let Some(n) = self.right_node.as_mut() {
            let rows = ctx.temp_cleanup.run(|| {
                ctx.statement(|| {
                    if !n.rescan(ctx)? {
                        return Ok(None);
                    }
                    let mut out = Vec::new();
                    while let Some(r) = n.next(ctx)? {
                        out.push(r);
                    }
                    Ok(Some(out))
                })
            })?;
            if let Some(rows) = rows {
                return Ok(rows);
            }
        }
        self.right_node = None;
        let need = self.keep.as_ref().map(|k| (self.nleft..self.nleft + self.nright).map(|i| k.get(i).copied().unwrap_or(false)).collect());
        if !kept {
            return super::collect_need(&self.right_plan, need, ctx, |r| r);
        }
        let (rows, node) = ctx.temp_cleanup.run(|| {
            ctx.statement(|| {
                let mut n = open_need(&self.right_plan, need, ctx)?;
                // (Collected: read to its end.)
                n.read_whole(ctx);
                let mut out = Vec::new();
                while let Some(r) = n.next(ctx)? {
                    out.push(r);
                }
                Ok((out, n))
            })
        })?;
        if node.can_rescan() {
            self.right_node = Some(node);
        }
        Ok(rows)
    }

    fn right_rows(&mut self, left: &[Value], ctx: &ExecCtx) -> Result<InnerRows> {
        if self.fixed {
            if self.right.is_none() {
                let p = eval_all(&self.params, &[], ctx)?;
                let rows = ctx.with_outer_again(Rc::new(p), self.passed.clone().as_ref(), || self.collect_right(ctx))?;
                self.right_matched = vec![false; rows.len()];
                self.right = Some(Rc::new(rows));
            }
            return Ok(InnerRows::Rows(self.right.clone().unwrap(), 0));
        }
        if !self.params.is_empty() {
            let memo_key = match &mut self.memo {
                Some(m) => {
                    let mut k = eval_all(&m.keys, left, ctx)?;
                    m.vals.clear();
                    if m.binary && !k.iter().all(Value::equal_is_image) {
                        for v in k.iter_mut() {
                            let image = v.image_key();
                            m.vals.push(std::mem::replace(v, image));
                        }
                    }
                    Some(k)
                }
                None => None,
            };
            if let (Some(m), Some(k)) = (&mut self.memo, &memo_key)
                && let Some((rows, at, _)) = m.cache.get_mut(k)
            {
                // (Now the most recently used.)
                m.stamp += 1;
                let old = std::mem::replace(at, m.stamp);
                if let Some(kk) = m.lru.remove(&old) {
                    m.lru.insert(m.stamp, kk);
                }
                let rows = rows.clone();
                let (n, key) = (rows.len() as u64, m.key);
                ctx.count(key, |st| {
                    st.loops += 1;
                    st.rows += n;
                    st.cache_hits += 1;
                });
                return Ok(InnerRows::Rows(rows.clone(), 0));
            }
            let p = eval_all(&self.params, left, ctx)?;
            let rows = ctx.with_outer_again(Rc::new(p), self.passed.clone().as_ref(), || self.collect_right(ctx))?;
            let rows = Rc::new(rows);
            if let (Some(m), Some(k)) = (&mut self.memo, memo_key) {
                // EMPTY_ENTRY_MEMORY_BYTES and CACHE_TUPLE_BYTES.
                let mut bytes = (24 + 24 + minimal_len(if m.vals.is_empty() { &k } else { &m.vals }, ctx)) as u64;
                for r in rows.iter() {
                    bytes += 16 + match &m.tlist {
                        Some(t) => {
                            let vals: Vec<Value> = t.iter().filter_map(|&c| r.get(c).cloned()).collect();
                            minimal_len(&vals, ctx)
                        }
                        None => minimal_len(r, ctx),
                    } as u64;
                }
                // (Over the limit: the least recently used entries go first.)
                m.mem += bytes;
                let mut evicted = 0u64;
                while m.mem > m.limit
                    && let Some((_, old)) = m.lru.pop_first()
                {
                    if let Some((_, _, b)) = m.cache.remove(&old) {
                        m.mem -= b;
                        evicted += 1;
                    }
                }
                let mem = m.mem;
                let (n, key) = (rows.len() as u64, m.key);
                ctx.count(key, |st| {
                    st.loops += 1;
                    st.rows += n;
                    st.cache_misses += 1;
                    st.cache_evictions += evicted;
                    st.cache_bytes = st.cache_bytes.max(mem);
                });
                m.stamp += 1;
                m.lru.insert(m.stamp, k.clone());
                m.cache.insert(k, (rows.clone(), m.stamp, bytes));
            }
            return Ok(InnerRows::Rows(rows, 0));
        }
        if self.right.is_none() {
            if let Some(material) = self.held_right(ctx)? {
                return Ok(material);
            }
        } else if let Some(instr) = ctx.instr.borrow().as_ref() {
            instr.repeat_rescan(&self.right_stats);
        }
        Ok(InnerRows::Rows(self.right.clone().unwrap(), 0))
    }

    /// An unparameterized inner side's rows: collected for the first outer row (`right`),
    /// or, past work_mem, held in a Material node (`inner`, `collect_held`) that each outer
    /// row reads from its start, as the join reads a parameterized side (`InnerRows::Stream`).
    #[inline(never)]
    fn held_right(&mut self, ctx: &ExecCtx) -> Result<Option<InnerRows>> {
        if let Some(n) = self.inner.as_mut() {
            n.rescan(ctx)?;
            return Ok(Some(InnerRows::Stream(Rc::default())));
        }
        let instr = ctx.instr.borrow().clone().filter(|_| self.report_rescans);
        let before = instr.as_ref().map(|i| rescan_snapshot(&self.right_plan, i, !ctx.outer.borrow().is_empty()));
        let rows = match self.collect_held(ctx)? {
            Held::Mem(rows) => rows,
            Held::Material(n) => {
                self.inner = Some(n);
                return Ok(Some(InnerRows::Stream(Rc::default())));
            }
        };
        if let (Some(instr), Some(before)) = (instr, before) {
            self.right_stats = instr.rescan_delta(&before);
        }
        self.material_stats(&rows, ctx);
        self.right_matched = vec![false; rows.len()];
        self.right = Some(Rc::new(rows));
        Ok(None)
    }

    /// `collect_right` for an unparameterized side, its rows sized as PostgreSQL's
    /// Materialize counts its tuplestore's tuples (the columns the join reads): past work_mem
    /// they go to a tuplestore that writes its file where PostgreSQL's does, read by a
    /// `MaterialNode`. A RIGHT / FULL join (its unmatched inner rows are kept by number), a
    /// side kept for rescans, and under EXPLAIN ANALYZE one PostgreSQL rescans without a
    /// Materialize (its counters repeated each outer row: `report_rescans`) keep them in
    /// memory (`material_stats` counts the store); under a Materialize EXPLAIN ANALYZE runs as
    /// the plain run, past work_mem on disk.
    fn collect_held(&mut self, ctx: &ExecCtx) -> Result<Held> {
        if matches!(self.kind, JoinKind::Right | JoinKind::Full) || self.rescans > 0 || (ctx.instrumented() && self.report_rescans) {
            return self.collect_right(ctx).map(Held::Mem);
        }
        self.right_node = None;
        let need: Option<Vec<bool>> =
            self.keep.as_ref().map(|k| (self.nleft..self.nleft + self.nright).map(|i| k.get(i).copied().unwrap_or(false)).collect());
        let plan = self.right_plan.clone();
        ctx.temp_cleanup.run(|| {
            ctx.statement(|| {
                let mut node = open_need(&plan, need.clone(), ctx)?;
                node.read_whole(ctx);
                let types = crate::sql::paths::analyzejoins::col_types(&plan);
                let allowed = super::workmem::work_mem(ctx);
                // (One row's tuple in every `SAMPLE`, times `SAMPLE`; near work_mem the store
                // counts each.)
                const SAMPLE: usize = 256;
                let mut est = 0i64;
                let mut rows = Vec::new();
                while let Some(r) = node.next(ctx)? {
                    if (rows.len() + 1).is_multiple_of(SAMPLE) {
                        let t = super::workmem::minimal_tuple_len_cols(&r, &types, need.as_deref(), ctx);
                        est += SAMPLE as i64 * (super::workmem::maxalign(t) + 16);
                        if est > allowed {
                            return MaterialNode::fill(rows, r, node, types, need, Arc::as_ptr(&plan) as usize, ctx);
                        }
                    }
                    rows.push(r);
                }
                Ok(Held::Mem(rows))
            })
        })
    }

    /// EXPLAIN ANALYZE: what a Materialize over the inner side would have held, its
    /// tuplestore's tuples of the columns the join reads (`workmem::StoreMem`).
    fn material_stats(&self, rows: &[Row], ctx: &ExecCtx) {
        let Some(instr) = ctx.instr.borrow().clone() else { return };
        let cols: Option<Vec<bool>> =
            self.keep.as_ref().map(|k| (self.nleft..self.nleft + self.nright).map(|i| k.get(i).copied().unwrap_or(false)).collect());
        let types = crate::sql::paths::analyzejoins::col_types(&self.right_plan);
        let mut m = super::workmem::StoreMem::new(super::workmem::work_mem(ctx), false);
        let mut held: Vec<i64> = Vec::new();
        for r in rows {
            let len = super::workmem::minimal_tuple_len_cols(r, &types, cols.as_deref(), ctx);
            if m.disk.is_none() {
                held.push(len);
            }
            if m.put(len) {
                for l in held.drain(..) {
                    m.dumped(l);
                }
            }
        }
        let (disk, bytes) = m.stats();
        instr.update(Arc::as_ptr(&self.right_plan) as usize, |s| {
            let (d0, b0) = s.material.unwrap_or_default();
            s.material = Some((d0 || disk, b0.max(bytes as u64)));
        });
    }
}

impl NestLoopNode {
    /// `Ahead` for this join, when its inner side is one a lookup reads (`Lookup::new`: a
    /// plain index scan by equality with the outer row's values, nothing per row on this
    /// thread) and the serial join would rescan it per outer row (`streams`).
    #[cold]
    #[inline(never)]
    fn start_ahead(&mut self, ctx: &ExecCtx) -> Result<()> {
        // Ahead emits joined rows. A semi or anti join uses the
        // worker lookup only, stopping at its first inner match.
        if !matches!(self.kind, JoinKind::Inner | JoinKind::Left)
            || !self.streams(ctx) || self.stage.is_some() || self.inner.is_some()
        {
            return Ok(());
        }
        let lk = super::lookup::Lookup::new(
            self.kind,
            &self.right_plan,
            &self.params,
            self.cond.as_ref(),
            self.nleft,
            self.nright,
            self.keep.clone(),
            true,
            ctx,
        )?;
        // (The inner rows a batch's values hold: the scan's own columns.)
        let table_wide = matches!(&*self.right_plan, Plan::Scan(s) if s.table.columns.len() == self.nright);
        if let Some(lk) = lk.filter(|l| table_wide && (!self.bitmap_outer || l.accepts_bitmap_batch()) && (!l.bitmap() || self.takes_all)) {
            let mut sc = super::lookup::LookupScratch::default();
            sc.bound(AHEAD_ENTRIES);
            super::lookup::note_serial();
            self.ahead = Some(Box::new(Ahead {
                rowwise: !lk.batches(),
                single_probe: (lk.unique || lk.tie_index().is_some()) && !(self.batch_safe && lk.accepts_bitmap_batch()),
                tie_index: lk.tie_index().filter(|_| !lk.bitmap() && super::pgstat::scan_counts(ctx)),
                lk: Box::new(lk),
                sc,
                ls: Vec::new(),
                got: Vec::new(),
                rows: Vec::new(),
                at: 0,
                pos: None,
                size: 1,
                serial: false,
                left: 0,
            }));
        }
        Ok(())
    }

    /// The join's next row from the batch read ahead (`Ahead`), the next batch read when it
    /// is done; or the next outer row for the serial join (a batch the lookup left a row of,
    /// and the outer side's end).
    fn ahead_step(&mut self, ctx: &ExecCtx) -> Result<AheadStep> {
        use super::lookup::Got;
        let NestLoopNode { ahead, left, pick, kind, nleft, nright, .. } = self;
        let (nleft, nright) = (*nleft, *nright);
        let taken = |v: &mut Value| std::mem::replace(v, Value::Null);
        loop {
            let a = ahead.as_mut().expect("a batch read ahead");
            if a.serial {
                if a.at < a.ls.len() {
                    a.at += 1;
                    return Ok(AheadStep::Outer(Some(std::mem::take(&mut a.ls[a.at - 1]))));
                }
                // (Left batch after batch: a join the lookup can't decide. Else on with the
                // next batch: one key with too many rows doesn't end the batches.)
                if a.left >= 3 {
                    *ahead = None;
                    return Ok(AheadStep::Outer(left.next(ctx)?));
                }
                a.serial = false;
            }
            while a.at < a.ls.len() {
                let Got::Rows(from, to) = a.got[a.at] else { unreachable!("a batch with a row left is serial") };
                let (from, to) = (from as usize, to as usize);
                if a.pos.is_none() && let Some(ix) = a.tie_index {
                    super::pgstat::count_index_scan(ctx, ix);
                }
                let pos = a.pos.unwrap_or(from);
                if pos >= to {
                    let l = std::mem::take(&mut a.ls[a.at]);
                    a.at += 1;
                    a.pos = None;
                    if from == to && *kind == JoinKind::Left {
                        let mut out = l;
                        out.extend(std::iter::repeat_n(Value::Null, nright));
                        return Ok(AheadStep::Row(match pick {
                            Some(p) => p.iter().map(|&c| out.get_mut(c as usize).map_or(Value::Null, taken)).collect(),
                            None => out,
                        }));
                    }
                    super::pipe::drop_row(l);
                    continue;
                }
                ctx.check()?;
                if let Some(ix) = a.tie_index {
                    super::pgstat::count_index_tuple(ctx, ix);
                }
                a.pos = Some(pos + nright);
                let (l, r) = (&a.ls[a.at], &mut a.rows[pos..pos + nright]);
                let row: Row = match pick {
                    Some(p) => p
                        .iter()
                        .map(|&c| match c as usize {
                            c if c < nleft => l.get(c).cloned().unwrap_or(Value::Null),
                            c => r.get_mut(c - nleft).map_or(Value::Null, taken),
                        })
                        .collect(),
                    None => {
                        let mut out = Vec::with_capacity(nleft + nright);
                        out.extend_from_slice(l);
                        out.extend(r.iter_mut().map(taken));
                        out
                    }
                };
                return Ok(AheadStep::Row(row));
            }
            // The next batch: its outer rows, then their inner rows.
            a.ls.clear();
            a.at = 0;
            a.pos = None;
            while a.ls.len() < a.size {
                match left.next(ctx)? {
                    Some(l) => {
                        if l.len() != nleft {
                            return Err(misfit(l.len(), nleft));
                        }
                        a.ls.push(l)
                    }
                    None => break,
                }
            }
            if a.ls.is_empty() {
                return Ok(AheadStep::Outer(None));
            }
            if a.rowwise {
                a.got.clear();
                a.got.push(match a.lk.rows(&a.ls[0], &mut a.rows, &mut a.sc) {
                    true => Got::Rows(0, a.rows.len() as u32),
                    false => Got::Left,
                });
            } else {
                a.lk.batch(&a.ls, &mut a.got, &mut a.rows, &mut a.sc, None);
            }
            // (A run whose filter leaves no row comes back here with no look at a cancel.)
            if a.lk.bitmap() {
                ctx.check_now()?;
            }
            // For a NULL key or a filtered tie the output alone cannot tell
            // us how far the scan got before an error. Let the scan count it.
            if a.got.iter().any(|g| matches!(g, Got::Left))
                || (a.tie_index.is_some() && !a.sc.counts_match(a.ls.len(), a.rows.len() / nright))
            {
                a.lk.drop_counts(&mut a.sc);
                super::pipe::truncate_row(&mut a.rows, 0);
                a.serial = true;
                a.left += 1;
                continue;
            }
            a.left = 0;
            // (The next batch's outer rows: as many as fetch about `AHEAD_ROWS` rows, going by
            // this one's.)
            let per = (a.sc.fetched() as usize).div_ceil(a.ls.len()).max(1);
            a.size = if a.rowwise || a.single_probe { 1 } else { (AHEAD_ROWS / per).clamp(1, AHEAD_MAX) };
            if a.tie_index.is_some() {
                a.lk.drop_counts(&mut a.sc);
            } else {
                a.lk.take_counts(&mut a.sc);
                a.lk.flush(ctx);
            }
        }
    }

    /// The next row (with its level) or part.
    fn step(&mut self, ctx: &ExecCtx) -> Result<Option<super::pipe::Item>> {
        use super::pipe::Item;
        if !self.tried {
            self.tried = true;
            if let Some(st) = self.lookup_stage(ctx, true)?
                && let Some(l) = self.left.pipeline(vec![st], None, ctx)?
            {
                self.level = l + 1;
                super::lookup::note_started();
            } else {
                self.stage = None;
            }
        }
        let level = self.level;
        loop {
            if let Some(i) = self.unmatched_right.as_mut() {
                // RIGHT/FULL: right rows that matched nothing.
                let rows = self.right.clone().unwrap_or_default();
                while *i < rows.len() {
                    let j = *i;
                    *i += 1;
                    if !self.right_matched[j] {
                        let mut out = vec![Value::Null; self.nleft];
                        out.extend(rows[j].iter().cloned());
                        return Ok(Some(Item::Row(out, level)));
                    }
                }
                return Ok(None);
            }
            if self.cur.is_none() {
                if std::mem::take(&mut self.whole) && level == super::pipe::ALL {
                    self.start_ahead(ctx)?;
                }
                let next = match level {
                    super::pipe::ALL if self.ahead.is_some() => match self.ahead_step(ctx)? {
                        AheadStep::Row(r) => return Ok(Some(Item::Row(r, level))),
                        AheadStep::Outer(l) => l,
                    },
                    super::pipe::ALL => self.left.next(ctx)?,
                    _ => match self.left.next_item(ctx)? {
                        None => None,
                        Some(Item::Part(p)) => return Ok(Some(Item::Part(p))),
                        // (Joined in the workers already.)
                        Some(Item::Row(r, l)) if l >= level => return Ok(Some(Item::Row(self.picked(r), l))),
                        Some(Item::Row(r, _)) => Some(r),
                    },
                };
                if let Some(l) = next.as_ref().filter(|l| l.len() != self.nleft) {
                    return Err(misfit(l.len(), self.nleft));
                }
                match next {
                    Some(l) if self.streams(ctx) => {
                        let p = Rc::new(eval_all(&self.params, &l, ctx)?);
                        self.open_inner(&p, ctx)?;
                        self.cur = Some((l, InnerRows::Stream(p), false));
                    }
                    Some(l) => {
                        let rows = self.right_rows(&l, ctx)?;
                        self.cur = Some((l, rows, false));
                    }
                    None => {
                        self.flush(ctx);
                        if matches!(self.kind, JoinKind::Right | JoinKind::Full) {
                            if self.right.is_none() {
                                let _ = self.right_rows(&[], ctx)?;
                            }
                            self.unmatched_right = Some(0);
                            continue;
                        }
                        return Ok(None);
                    }
                }
            }
            let (l, rows, matched) = self.cur.as_mut().unwrap();
            loop {
                ctx.check()?;
                let streamed;
                let (j, r) = match rows {
                    InnerRows::Rows(rows, i) => {
                        let Some(r) = rows.get(*i) else { break };
                        *i += 1;
                        (*i - 1, r)
                    }
                    InnerRows::Stream(p) => {
                        let n = self.inner.as_mut().expect("an inner side open");
                        match ctx.with_outer_again(p.clone(), self.passed.as_ref(), || n.next(ctx))? {
                            Some(r) => {
                                streamed = r;
                                (usize::MAX, &streamed)
                            }
                            None => break,
                        }
                    }
                };
                debug_assert_eq!(r.len(), self.nright, "a nested loop's inner row: {:?}", self.right_plan);
                let pair = Pair(l, r);
                let early = self.cond_kernel.as_ref().and_then(|k| k.passes(&pair));
                // (Columns a projection above picks (`pick`): the row made of them from the
                // pair in place, unless the condition is evaluated over the whole row.)
                let whole = self.pick.is_none() || (early.is_none() && self.cond.is_some());
                let combined = match (early, &self.pick) {
                    (Some(false), _) => None,
                    (_, Some(p)) if !whole => Some(p.iter().map(|&c| super::kernel::Cols::col(&pair, c as usize).cloned().unwrap_or(Value::Null)).collect()),
                    _ => Some(concat_rows(l, r)),
                };
                let ok = match (&self.cond, early, &combined) {
                    (_, Some(b), _) => b,
                    (Some(c), None, Some(combined)) => eval_bool(c, combined, ctx)?,
                    _ => true,
                };
                let Some(combined) = combined.filter(|_| ok) else {
                    if self.key != 0 {
                        ctx.filtered(self.key);
                    }
                    continue;
                };
                *matched = true;
                if (self.params.is_empty() || self.fixed) && j < self.right_matched.len() {
                    self.right_matched[j] = true;
                }
                // EXPLAIN ANALYZE: a semi or anti join reads its inner side up to its first
                // match (ExecNestLoop's single_match); the rows collected after it were never
                // read there.
                if matches!(self.kind, JoinKind::Semi | JoinKind::Anti)
                    && self.memo.is_none()
                    && let InnerRows::Rows(all, i) = rows
                    && all.len() > *i
                    && ctx.instrumented()
                {
                    let unread = (all.len() - *i) as u64;
                    ctx.count(Arc::as_ptr(&self.right_plan) as usize, |st| st.rows = st.rows.saturating_sub(unread));
                }
                match self.kind {
                    JoinKind::Semi => {
                        let out = l.clone();
                        self.cur = None;
                        return Ok(Some(Item::Row(out, level)));
                    }
                    JoinKind::Anti => {
                        self.cur = None;
                        break;
                    }
                    _ if whole => return Ok(Some(Item::Row(self.picked(combined), level))),
                    _ => return Ok(Some(Item::Row(combined, level))),
                }
            }
            let Some((l, _, matched)) = self.cur.take() else {
                continue;
            };
            if !matched {
                match self.kind {
                    JoinKind::Left | JoinKind::Full => {
                        let mut out = l;
                        out.extend(std::iter::repeat_n(Value::Null, self.nright));
                        return Ok(Some(Item::Row(self.picked(out), level)));
                    }
                    JoinKind::Anti => return Ok(Some(Item::Row(l, level))),
                    _ => {}
                }
            }
        }
    }
}

impl Node for NestLoopNode {
    /// ExecReScanNestLoop: the outer side read again from its start (rescanned, or opened
    /// again when it can't be), an unparameterized inner side's rows collected again for the
    /// enclosing row pushed now (`collect_right`), a parameterized one rescanned per outer
    /// row as before.
    fn rescan(&mut self, ctx: &ExecCtx) -> Result<bool> {
        if !self.rescannable() || ctx.instrumented() {
            return Ok(false);
        }
        if !self.left.rescan(ctx)? {
            self.left = open_need(&self.left_plan, self.left_need.clone(), ctx)?;
        }
        self.cur = None;
        if self.params.is_empty() {
            self.right = None;
            self.inner = None;
        }
        // (A batch read ahead is the run before's: its rest goes unread, as its outer rows'.)
        match self.ahead.as_mut() {
            Some(a) if a.serial => self.ahead = None,
            Some(a) => {
                a.ls.clear();
                a.at = 0;
                a.pos = None;
            }
            None => {}
        }
        self.right_matched.clear();
        self.rescans += 1;
        Ok(true)
    }

    fn can_rescan(&self) -> bool {
        self.rescannable()
    }

    /// The outer side's order: each outer row's joined rows come together, in the outer
    /// rows' order, the outer columns first (a right or full join's unmatched inner rows
    /// come last: none).
    fn key_order(&self) -> Option<Vec<(usize, bool, bool)>> {
        match self.kind {
            JoinKind::Inner | JoinKind::Left | JoinKind::Semi | JoinKind::Anti if self.cur.is_none() => {
                // (Of rows made of the columns a projection above takes, by their places in them.)
                let order = self.left.key_order()?;
                let order: Vec<_> = order.into_iter().map_while(|(c, desc, nf)| Some((self.at(c)?, desc, nf))).collect();
                (!order.is_empty()).then_some(order)
            }
            _ => None,
        }
    }

    /// An inner join's parameterized inner scan equates a column of its own with a column of
    /// the outer row (`inner.x = outer.y`, its index condition): equal in every joined row.
    fn equal_cols(&self) -> Vec<(usize, usize)> {
        if self.kind != JoinKind::Inner || self.params.is_empty() {
            return Vec::new();
        }
        crate::sql::explain::param_equalities(&self.right_plan)
            .into_iter()
            // (Not where other strings are equal too, `x COLLATE ci = y`.)
            .filter_map(|(j, k, under)| match self.params.get(k) {
                Some(Expr::Col(i, _)) if j < self.nright && under.is_none() => Some((self.at(*i)?, self.at(self.nleft + j)?)),
                _ => None,
            })
            .collect()
    }

    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        match self.step(ctx)? {
            None => Ok(None),
            Some(super::pipe::Item::Row(r, _)) => Ok(Some(r)),
            Some(super::pipe::Item::Part(_)) => Err(crate::error::internal("parts from a nested loop")),
        }
    }

    fn next_item(&mut self, ctx: &ExecCtx) -> Result<Option<super::pipe::Item>> {
        self.step(ctx)
    }

    /// Semi and anti joins stop early only on the inner side. Like
    /// inner and left joins they consume every outer row.
    fn read_whole_for(&mut self, agg: Option<&super::agg::AggNode>, ctx: &ExecCtx) {
        let first = matches!(self.kind, JoinKind::Semi | JoinKind::Anti);
        if (matches!(self.kind, JoinKind::Inner | JoinKind::Left) || (first && agg.is_some()))
            && self.cur.is_none() && self.unmatched_right.is_none()
        {
            // (Its outer rows read ahead of its inner scans: only when reading them shows in
            // nothing that the rows between would come between.)
            let (bitmap, outer_safe) = probe_batch(&self.left_plan, ctx);
            let consumer_safe = agg.is_some_and(super::agg::AggNode::accepts_bitmap_batch);
            if first && (bitmap || !outer_safe || !consumer_safe || self.memo.is_some()
                || !self.params.iter().all(|e| matches!(e, Expr::Col(..) | Expr::Const(..))))
            {
                return;
            }
            self.bitmap_outer = bitmap;
            self.batch_safe = outer_safe && consumer_safe;
            self.takes_all = consumer_safe;
            self.whole = plan_silent(&self.left_plan) && (!bitmap || self.batch_safe);
            // Pass only the consumer guarantee down. Each nested loop
            // checks its own outer plan before batching its probes.
            let pass = consumer_safe && self.whole && !bitmap
                && matches!(&*self.left_plan, Plan::Join { hash: None, .. })
                && super::lookup::Lookup::new(
                    self.kind, &self.right_plan, &self.params, self.cond.as_ref(),
                    self.nleft, self.nright, None, true, ctx,
                ).ok().flatten().is_some_and(|l| l.accepts_bitmap_batch());
            if !first || pass {
                self.left.read_whole_for(agg.filter(|_| pass), ctx);
            }
        }
    }

    /// (An inner or left join's rows: both sides' columns.)
    fn row_width(&self) -> Option<usize> {
        matches!(self.kind, JoinKind::Inner | JoinKind::Left).then_some(self.nleft + self.nright)
    }

    fn projected_tail(&mut self) -> Option<ProjectedTail<'_>> {
        let a = self.ahead.as_mut()?;
        let pick = self.pick.as_deref()?;
        // Ties charged one at a time must go through ahead_step.
        if a.serial || a.tie_index.is_some() || self.cur.is_some() {
            return None;
        }
        // Only ahead_step returning a matched row leaves a position in this run.
        let super::lookup::Got::Rows(_, end) = *a.got.get(a.at)? else { return None };
        let (from, to) = (a.pos?, end as usize);
        if from >= to {
            return None;
        }
        let first = pick.partition_point(|&c| (c as usize) < self.nleft);
        let rows = a.rows[from..to].chunks_exact_mut(self.nright);
        debug_assert!((to - from).is_multiple_of(self.nright));
        a.pos = Some(to);
        Some(ProjectedTail { rows, cols: &pick[first..], nleft: self.nleft })
    }

    /// (An inner or left join, before its first row, not under EXPLAIN ANALYZE: its rows
    /// made of columns `cols`, `picked`.)
    fn project_columns(&mut self, cols: &[u32], ctx: &ExecCtx) -> bool {
        if !matches!(self.kind, JoinKind::Inner | JoinKind::Left)
            || self.tried
            || self.cur.is_some()
            || ctx.instrumented()
            || cols.last().is_none_or(|&c| c as usize >= self.nleft + self.nright)
        {
            return false;
        }
        self.pick = Some(cols.into());
        true
    }

    fn pipeline(
        &mut self,
        above: Vec<Arc<super::pipe::Stage>>,
        spec: Option<Arc<super::partial::Spec>>,
        ctx: &ExecCtx,
    ) -> Result<Option<u8>> {
        if self.tried || self.cur.is_some() {
            return Ok(None);
        }
        let with_spec = spec.is_some();
        let Some(st) = self.lookup_stage(ctx, above.is_empty() && !with_spec)? else {
            self.tried = !with_spec;
            return Ok(None);
        };
        let mut stages = vec![st];
        stages.extend(above);
        match self.left.pipeline(stages, spec, ctx)? {
            Some(l) => {
                self.tried = true;
                self.level = l + 1;
                super::lookup::note_started();
                Ok(Some(l + 1))
            }
            None => {
                self.stage = None;
                self.tried = !with_spec;
                Ok(None)
            }
        }
    }
}

/// The types hash keys hash as.
fn key_types(keys: &[Expr]) -> Vec<crate::types::DataType> {
    keys.iter().map(Expr::ty).collect()
}

/// A MinimalTuple's length for a row of values (the heap tuple's, less
/// MINIMAL_TUPLE_OFFSET).
fn minimal_len(row: &[Value], ctx: &ExecCtx) -> usize {
    let types: Vec<crate::types::DataType> = row.iter().map(value_type).collect();
    let fmt = ctx.fmt();
    let text = |v: &Value, ty: &crate::types::DataType| {
        crate::types::text::format_value(v, ty, fmt)
    };
    crate::catalog::relsize::heap_tuple_len(&types, row, &text).saturating_sub(8)
}

fn value_type(v: &Value) -> crate::types::DataType {
    use crate::types::DataType as T;
    match v {
        Value::Bool(_) => T::Bool,
        Value::Int2(_) => T::Int2,
        Value::Int4(_) => T::Int4,
        Value::Int8(_) => T::Int8,
        Value::Float4(_) => T::Float4,
        Value::Float8(_) => T::Float8,
        Value::Numeric(_) => T::NUMERIC,
        Value::Date(_) => T::Date,
        Value::Timestamp(_) => T::TIMESTAMP,
        Value::Timestamptz(_) => T::TIMESTAMPTZ,
        Value::Uuid(_) => T::Uuid,
        Value::Oid(_) => T::Oid,
        _ => T::Text,
    }
}

/// Build a hash join's table from `rows`: each row's keys hashed (ExecHashGetHashValue);
/// a row with a NULL key goes in (hashing as 0) only when unmatched inner rows are
/// returned (`keep_nulls`). `nbuckets`: the planner's bucket count (None: as many as
/// rows, at least 1024). `norms`: how each key's values are compared (`pipe::norms`).
fn build_hash(
    rows: Vec<Row>,
    keys: &[Expr],
    norms: &[super::pipe::Norm],
    nbuckets: Option<u32>,
    keep_nulls: bool,
    merge: bool,
    ctx: &ExecCtx,
) -> Result<super::pipe::Built> {
    let types = key_types(keys);
    let cat = ctx.catalog();
    let mut tuples = Vec::with_capacity(rows.len());
    let mut by_key: Vec<(Vec<Value>, usize)> = Vec::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        let k = eval_all(keys, r, ctx)?;
        let null = k.iter().any(Value::is_null);
        if null && !keep_nulls {
            continue;
        }
        let h = super::pghash::combine(&k, &types, Some(&cat));
        tuples.push((i, h, 0));
        if !null {
            by_key.push((normed(k, norms), i));
        }
    }
    let nb = nbuckets.unwrap_or_else(|| (tuples.len() as u32).max(1024));
    if tuples.len() > nb as usize + 1 {
        // The buckets get rebuilt: where the dense chunks break matters.
        for t in &mut tuples {
            t.2 = minimal_len(&rows[t.0], ctx);
        }
    }
    let table = super::pghash::JoinTable::build(nb, tuples);
    Ok(super::pipe::Built::new(rows, by_key, table, merge))
}

/// Key values as the join compares them (`pipe::norm`).
fn normed(k: Vec<Value>, norms: &[super::pipe::Norm]) -> Vec<Value> {
    k.into_iter()
        .zip(norms.iter().copied().chain(std::iter::repeat(super::pipe::Norm::Int)))
        .map(|(v, n)| super::pipe::norm(v, n))
        .collect()
}

/// EXPLAIN ANALYZE's view of a hash join's inner rows: how they bunch on their keys (which
/// batching can't split) and each column's values as a tuple stores them (what the ones the
/// table keeps take decides a batch's size), for the model of a Hash it didn't run.
struct InnerStats {
    counts: HashMap<String, u64>,
    bytes: [u64; 32],
    rows: u64,
    types: Vec<crate::types::DataType>,
    tuples: HashTuples,
}

/// The tuples a Hash puts in its table, (hash value, t_len) in the order they come: a
/// Parallel Hash's Memory Usage in EXPLAIN (`hashjoin::parallel_memory_kb`).
struct HashTuples {
    /// The hashed rows' column types, and the tuple's columns in the Hash's target list
    /// order (`HashJoinNode::hash_order`).
    types: Vec<crate::types::DataType>,
    order: Vec<usize>,
    ktypes: Vec<crate::types::DataType>,
    keep_nulls: bool,
    cat: Arc<crate::catalog::Catalog>,
    lens: super::workmem::OrderLen,
    out: Vec<(u32, u32)>,
}

impl HashTuples {
    /// A row of keys `k` (as evaluated, not normalised) hashed: a NULL key's only when the
    /// join keeps the hashed side's unmatched rows.
    fn push(&mut self, k: &[Value], r: &[Value], ctx: &ExecCtx) {
        if self.keep_nulls || !k.iter().any(Value::is_null) {
            self.out.push((super::pghash::combine(k, &self.ktypes, Some(&self.cat)), self.lens.of(r, &self.types, &self.order, ctx) as u32));
        }
    }

    /// Kept for EXPLAIN under the hashed side's nodes (`hashed_keys`).
    fn record(self, plan: &Arc<Plan>, instr: &super::Instr) {
        let tuples: Arc<[(u32, u32)]> = self.out.into();
        for k in hashed_keys(plan) {
            instr.hash_tuples.borrow_mut().entry(instr.own(k)).or_default().push(tuples.clone());
        }
    }
}

/// The nodes EXPLAIN may key a Hash of `plan`'s rows by: its own, and those below its Sorts
/// and projections (EXPLAIN's plan may hash a relation where this one merges, its node
/// keyed by the scan).
fn hashed_keys(plan: &Arc<Plan>) -> Vec<usize> {
    let mut keys = vec![Arc::as_ptr(plan) as usize];
    let mut p: &Plan = plan;
    while let Plan::Sort { input, .. } | Plan::Project { input, .. } = p {
        keys.push(Arc::as_ptr(input) as usize);
        p = input;
    }
    keys
}

impl InnerStats {
    /// A hash join's inner rows under EXPLAIN ANALYZE (`join`'s, whole rows of `plan`).
    fn new(join: &HashJoinNode, plan: &Plan, ctx: &ExecCtx) -> InnerStats {
        let types = crate::sql::paths::analyzejoins::col_types(plan);
        let tuples = HashTuples {
            types: types.clone(),
            order: join.hash_order(types.len(), join.inner_cols().as_deref()),
            ktypes: key_types(&join.rkeys),
            keep_nulls: matches!(join.kind, JoinKind::Right | JoinKind::Full),
            cat: ctx.catalog(),
            lens: Default::default(),
            out: Vec::new(),
        };
        InnerStats { counts: HashMap::default(), bytes: [0; 32], rows: 0, types, tuples }
    }

    fn add(&mut self, r: &[Value], keys: &[Expr], ctx: &ExecCtx) -> Result<()> {
        let k = eval_all(keys, r, ctx)?;
        self.tuples.push(&k, r, ctx);
        *self.counts.entry(format!("{k:?}")).or_default() += 1;
        let text = |v: &Value, ty: &crate::types::DataType| crate::types::text::format_value(v, ty, ctx.fmt());
        for ((v, ty), b) in r.iter().zip(&self.types).zip(self.bytes.iter_mut()) {
            if !v.is_null() {
                *b += crate::catalog::relsize::datum_bytes(0, v, ty, &text) as u64;
            }
        }
        self.rows += 1;
        Ok(())
    }

    fn record(self, plan: &Arc<Plan>, ctx: &ExecCtx) {
        let Some(instr) = ctx.instr.borrow().clone() else { return };
        let max = self.counts.values().copied().max().unwrap_or(0);
        // (The bunching and the values' sizes under the inner relation's own nodes too, below a merge
        // join's Sort and the projection over its scan: `hashed_keys`.)
        let keys = hashed_keys(plan);
        self.tuples.record(plan, &instr);
        for k in keys {
            instr.update(k, |s| {
                s.hash_max_group = s.hash_max_group.max(max);
                s.hash_rows += self.rows;
                for (a, b) in s.hash_col_bytes.iter_mut().zip(self.bytes) {
                    *a += b;
                }
            });
        }
    }
}

/// Hash join on equality keys; the right side is the build side. A merge join runs this
/// way too (its matches in the inner side's order).
struct HashJoinNode {
    kind: JoinKind,
    left: BoxNode,
    right_plan: Arc<Plan>,
    lkeys: Vec<Expr>,
    rkeys: Vec<Expr>,
    cond: Option<Expr>,
    nleft: usize,
    nright: usize,
    table: Option<Arc<super::pipe::Built>>,
    matched: Vec<bool>,
    /// The outer row being joined, its candidates, the next one, and whether one matched.
    cur: Option<(Row, (u32, u32), u32, bool)>,
    unmatched_right: Option<std::vec::IntoIter<usize>>,
    nbuckets: Option<u32>,
    merge: bool,
    /// A merge join's key directions (`JoinMeta::merge_dirs`).
    merge_dirs: Vec<(bool, bool, Option<Arc<crate::sql::func::FuncDef>>)>,
    /// A merge join: how many of its keys, from the first, its outer rows come by the values of (`keys_by_value`), the order it
    /// compares by. (A key in an ICU collation's order isn't one, nor is one after it.)
    outer_by_value: usize,
    /// A merge right / full join's rows.
    merged: std::vec::IntoIter<Row>,
    /// A merge join's first outer row, read before the inner side runs.
    first: Option<Row>,
    /// The probe key's vector, reused.
    kbuf: Vec<Value>,
    /// How the outer and inner keys' values are compared (`pipe::norms`).
    lnorm: Vec<super::pipe::Norm>,
    rnorm: Vec<super::pipe::Norm>,
    /// The joined rows' columns anything reads, the condition's too (None: all).
    keep: Option<Box<[bool]>>,
    /// Its rows are only counted (`count_rest`) and `keep` reads none of their columns: they are
    /// of no columns. Never for a reader that takes them: a join above numbers its inner side's
    /// columns after all of this one's.
    none: bool,
    /// An inner hash join can consume its outer row at the final match.
    take_last: bool,
    /// Its probes run in a parallel scan's workers below (`pipe`): the level of its rows
    /// (`pipe::ALL`: not).
    level: u8,
    /// Whether that was tried.
    tried: bool,
    /// The probe can charge heap fetches at exhaustion (Probe::whole).
    whole_probe: bool,
    /// A right or full join's inner rows the workers matched (`pipe::Probe::matched`).
    shared_matched: Option<Arc<[std::sync::atomic::AtomicBool]>>,
    /// Whether its outer side was asked to leave out rows of keys the inner side lacks
    /// (`Node::restrict_keys`).
    restricted: bool,
    /// `start` has run through: the build, the probes' stage and the restriction are done.
    ready: bool,
    /// ExecHashJoin reads an outer row before building (`JoinMeta::outer_first`).
    outer_first: bool,
    /// An inner or semi merge join's end (ExecMergeJoin's MJ_ENDINNER): the merge order's
    /// keys and the last inner row's keys that can match (None: not known yet, or not
    /// such a join).
    merge_end: Option<Option<(Vec<SortKey>, Vec<Value>)>>,
    /// The merge passed the last matching key, or the hash probe
    /// proved empty when a pipeline tried to build its table.
    probe_ended: bool,
    /// Under EXPLAIN ANALYZE, the outer rows as a Hash of them would hold them
    /// (`HashTuples`), until the outer side ends: EXPLAIN shows the sides the other way
    /// round when its costs say so, PostgreSQL hashing these rows.
    outer_tuples: Option<HashTuples>,
    /// `msim` or `outer_tuples` may be set: the probe's per-row work for them.
    rare: bool,
    /// The vector of the outer row the probe last finished with, while a batch's outer
    /// rows are read from its file: the next one is decoded into it (`next_outer`).
    spare: Row,
    /// The planner's estimate of the inner side (rows, width), which sizes PostgreSQL's
    /// table: a planned hash join's table is modelled (`hashjoin`), and batched past
    /// hash_mem.
    inner_est: Option<(f64, u32)>,
    /// A merge join under EXPLAIN ANALYZE: what ExecMergeJoin would have read of its inner
    /// side, walked as the outer rows are read (`merge_reads`).
    msim: Option<Box<MergeAsk>>,
    /// The join's plan (EXPLAIN ANALYZE's "Rows Removed by Join Filter" is counted under
    /// it; 0: not counted), and whether an outer row is done at its first match
    /// (single_match: no pair of it is tried after).
    filter_key: usize,
    single: bool,
    /// The inner columns read above the join (its output), apart from its keys and
    /// condition: they come first in the Hash's tuple (the relation's reltarget lists the
    /// target list's columns before the join clauses').
    above: Option<Box<[bool]>>,
    /// The inner columns the Hash's target list has beside those (`JoinMeta::hash_carried`).
    carried: Vec<usize>,
    left_plan: Arc<Plan>,
    batching: Option<Box<Batching>>,
    /// The outer keys' values (as evaluated, not normalized) of the outer row `next_outer`
    /// returned, evaluated there (its hash, its batch) or carried in its batch file: the
    /// probe takes them, not evaluating them again (ExecHashJoin evaluates an outer row's hash
    /// keys once, `ExecHashGetHashValue`).
    okeys: Option<Vec<Value>>,
    /// Whether some outer key isn't a column: an outer row of a later batch is saved with its
    /// keys' values after its columns (`okeys`), as ExecHashJoinSaveTuple saves its hash
    /// value. Decided at the first batched row.
    store_keys: Option<bool>,
    /// The outer keys that run something (a sub-select, a volatile or user function):
    /// evaluated again for each candidate inner row of a hash join, as ExecScanHashBucket's
    /// ExecQual of the hash clauses evaluates them (`key_reruns`).
    rerun: Box<[usize]>,
}

/// Whether evaluating outer key `e` can be seen beside its value: it runs a sub-select, a
/// volatile function or a user's (a NOTICE).
fn key_reruns(e: &Expr) -> bool {
    let mut v = false;
    e.walk(&mut |x| match x {
        Expr::Subquery(_) => v = true,
        Expr::Call(d, ..) if d.volatility == 'v' || d.oid >= crate::catalog::FIRST_USER_OID => v = true,
        _ => {}
    });
    v
}

/// The column a hash join's one outer key is, if any (create_hashjoin_plan's skew column:
/// a Var, under a RelabelType or not).
fn skew_column(keys: &[Expr]) -> Option<usize> {
    match keys {
        [Expr::Col(i, _)] => Some(*i),
        [Expr::Relabel(x, _)] => match &**x {
            Expr::Col(i, _) => Some(*i),
            _ => None,
        },
        _ => None,
    }
}

/// The skew column's MCVs as ExecHashBuildSkewHash reads them from pg_statistic: (hash
/// value, frequency), most common first; none when it isn't a table's column.
fn skew_mcvs(outer: &Plan, keys: &[Expr], ctx: &ExecCtx) -> Vec<(u32, f32)> {
    let Some(col) = skew_column(keys) else { return Vec::new() };
    let Some((scan, c, _)) = crate::sql::explain::pwagg::origin(outer, col) else { return Vec::new() };
    let cat = ctx.catalog();
    let Some(st) = crate::sql::costs::col_stats(&cat, scan.table.oid, c) else { return Vec::new() };
    let Some(sl) = st.slots.iter().find(|s| s.kind == 1) else { return Vec::new() };
    let (Some(nums), Some((ty, vals))) = (&sl.numbers, &sl.values) else { return Vec::new() };
    let Some(values) = crate::sql::costs::slot_values(sl, ty, vals, ctx.fmt()) else { return Vec::new() };
    let kty = keys[0].ty();
    values.iter().zip(nums).map(|(v, &f)| (super::pghash::hash32(v, &kty, Some(&cat)), f)).collect()
}

/// A hash join's table as PostgreSQL's (`hashjoin::HashTable`) and what its batches need.
struct Batching {
    hj: super::hashjoin::HashTable,
    /// The inner rows' keys (over narrowed rows) and how a batch's rows are kept
    /// (`Built::narrowed` places, or the columns `Built::compact` keeps).
    rkeys: Vec<Expr>,
    places: Option<Box<[u32]>>,
    compact: Option<Vec<bool>>,
    /// The batch's outer file being probed.
    outer: Option<super::hashjoin::BatchReader>,
    /// The outer columns the join reads (the others go to batch files as NULL), the outer
    /// row's types, and the outer keys' types.
    ocols: Option<Vec<bool>>,
    otypes: Vec<crate::types::DataType>,
    oktypes: Vec<crate::types::DataType>,
    /// The outer rows' tuple length while their columns (`okept`, those of `ocols`) are
    /// fixed-width values.
    olen: super::workmem::FixedLen,
    okept: Vec<usize>,
    cat: Arc<crate::catalog::Catalog>,
    /// The table's rows' keys, while it has one batch (`build_hashed`).
    prekeys: Option<Vec<Vec<Value>>>,
    /// Those keys where each is one integer, none NULL (`prekeys` is then empty).
    preints: Option<Vec<i64>>,
}

/// A Merge Join of a Gather's part that PostgreSQL's plan has as a Parallel Hash Join
/// (`ExecCtx::merge_hashes`): its inputs as that join reads them (the merge's Sorts left
/// out; a full index scan of the outer table read as the Parallel Seq Scan it is there)
/// and its meta as a hash join's, the table sized from the Parallel Hash's estimate. Not
/// under EXPLAIN ANALYZE, whose counters are kept by the plan's own nodes.
fn merge_as_parallel_hash(plan: &Arc<Plan>, ctx: &ExecCtx) -> Option<(Arc<Plan>, Arc<Plan>, crate::sql::plan::JoinMeta)> {
    use crate::sql::plan::{Access, JoinMethod};
    if ctx.instrumented() || !ctx.merge_hashes.borrow().contains(&(Arc::as_ptr(plan) as usize)) {
        return None;
    }
    let Plan::Join { left, right, meta, .. } = &**plan else { return None };
    let (left, right) = (super::parallel_part::unsorted(left), super::parallel_part::unsorted(right));
    let ph = ctx.parallel_hashes.borrow().iter().find(|h| h.inner == Arc::as_ptr(right) as usize).copied()?;
    let left = match &**left {
        Plan::Scan(sp) if ph.outer_seq && !matches!(sp.access, Access::Seq) => {
            let full = match (&sp.access, &sp.index) {
                (Access::Index { only: false, quals, .. }, Some((_, b))) => {
                    quals.is_empty() && b.eq.is_empty() && b.any.is_none() && b.lower.is_none() && b.upper.is_none() && b.skip.is_none()
                }
                _ => false,
            };
            if !full
                || sp.with_key
                || sp.mark.is_some()
                || sp.limit.is_some()
                || sp.sample.is_some()
                || sp.current_of.is_some()
                || sp.fdw.is_some()
            {
                return None;
            }
            Arc::new(Plan::Scan(Box::new(crate::sql::plan::ScanPlan {
                index: None,
                reverse: false,
                access: Access::Seq,
                ..(**sp).clone()
            })))
        }
        Plan::Scan(_) => left.clone(),
        _ if ph.outer_seq => return None,
        _ => left.clone(),
    };
    let mut m = meta.clone();
    m.method = Some(JoinMethod::Hash);
    m.hash_inner = Some((ph.rows_total, ph.width));
    m.hash_buckets = None;
    m.merge_dirs = Vec::new();
    m.scansel = None;
    Some((left, right.clone(), *m))
}

/// A Parallel Hash's inner side that is an index-only scan of a whole index (no bounds,
/// conditions or predicate) as a sequential scan of its table: the rows the index has an
/// entry of, which are the table's, read by the parallel scan's workers (`compute_in_workers`).
fn whole_index_as_seq(p: &Arc<Plan>) -> Option<Arc<Plan>> {
    use crate::sql::plan::Access;
    let Plan::Scan(sp) = &**p else { return None };
    let (ix, b) = sp.index.as_ref()?;
    let whole = matches!(&sp.access, Access::Index { only: true, quals, .. } if quals.is_empty())
        && ix.predicate.is_none()
        && ix.method == "btree"
        && b.eq.is_empty()
        && b.any.is_none()
        && b.lower.is_none()
        && b.upper.is_none()
        && b.skip.is_none();
    if !whole
        || sp.with_key
        || sp.mark.is_some()
        || sp.limit.is_some()
        || sp.sample.is_some()
        || sp.current_of.is_some()
        || sp.fdw.is_some()
        || sp.sys
    {
        return None;
    }
    Some(Arc::new(Plan::Scan(Box::new(crate::sql::plan::ScanPlan { index: None, reverse: false, access: Access::Seq, ..(**sp).clone() }))))
}

/// Whether `p`'s rows come sorted because a Sort or an index scan makes them, not because an
/// estimate says so (a grouping, a set operation or a CTE run another way than planned).
fn comes_sorted(p: &Plan, ctx: &ExecCtx) -> bool {
    match p {
        Plan::Sort { .. } => true,
        // (`ordered` says a Sort was left out for it: the join search's own index scans have it
        // false, and come in their index's order as well.)
        Plan::Scan(s) => matches!(s.access, crate::sql::plan::Access::Index { .. }),
        Plan::Project { input, .. } | Plan::Filter { input, .. } | Plan::Barrier { input, .. } | Plan::Limit { input, .. } => comes_sorted(input, ctx),
        Plan::SysScan { path, .. } => path.as_ref().is_some_and(|p| p.ordered),
        Plan::Join { left, .. } => comes_sorted(left, ctx),
        Plan::CteScan { id, .. } => ctx.cte_plans.borrow().get(id).cloned().is_some_and(|c| comes_sorted(c.plan(), ctx)),
        _ => false,
    }
}

/// `node`, opened for `plan`, its rows sorted by `keys` where nothing but the planner's estimate
/// says they come so: a grouping, a set operation or a window below may run another way than it
/// was planned. (The rows of a merge join come in its outer side's order, which the nodes above
/// count on.)
fn sorted_for(node: BoxNode, plan: &Arc<Plan>, mut keys: Vec<SortKey>, ctx: &ExecCtx) -> BoxNode {
    if comes_sorted(plan, ctx) || comes_by(&node, &keys, ctx) {
        return node;
    }
    // (In the order the nodes above take them to be in: the column's collation's, its enum's.)
    for k in keys.iter_mut().filter(|k| k.using.is_none()) {
        k.using = column_order(plan, &k.expr, ctx).flatten().and_then(|c| lt_by(&k.expr.ty(), c));
    }
    sort_presorted_node(node, &keys, crate::sql::paths::analyzejoins::col_types(plan), None, 0, None)
}

/// How many of `keys`, a merge join's, from the first, `p`'s rows come sorted by the values of: the order the join compares by. A
/// key of an index or a Sort in another order, a made operator class's, a collation's that doesn't sort by bytes, an enum's, isn't
/// one; nor is one whose order isn't known. (The column's own order counts as well: a Sort by value may be left out over rows that
/// come in that, `sort_elided`. A key the join compares under a collation, `dirs`, isn't one.)
fn keys_by_value(p: &Plan, keys: &[Expr], dirs: &[(bool, bool, Option<Arc<crate::sql::func::FuncDef>>)], ctx: &ExecCtx) -> usize {
    let sorted = comes_sorted(p, ctx);
    let by_value = |&(i, k): &(usize, &Expr)| {
        dirs.get(i).is_none_or(|d| d.2.is_none())
            && matches!(column_order(p, k, ctx), Some(None))
            && (!sorted || matches!(found_order(p, k, ctx), Some(By::Value)))
    };
    keys.iter().enumerate().take_while(by_value).count()
}

/// What a column's rows are in the order of.
#[derive(Clone)]
enum By {
    /// The values as they are (`Value`'s own order).
    Value,
    /// A collation, an enum's places, a composite's fields, a made operator class (`Collation`: its oid is that order's identity).
    Coll(Arc<crate::types::collation::Collation>),
    /// Another operator, `USING`'s, by its name.
    Op(Arc<str>),
}

impl By {
    fn coll(c: Option<Arc<crate::types::collation::Collation>>) -> By {
        // (A made operator class's comparison function stands in as a collation that has nothing else of one.)
        c.filter(|c| !c.bytewise() || crate::catalog::partition::comparator_fn(c).is_some()).map_or(By::Value, By::Coll)
    }

    fn using(u: Option<&Arc<crate::sql::func::FuncDef>>) -> By {
        match u {
            None => By::Value,
            Some(u) if u.coll.is_some() => By::coll(u.coll.clone()),
            Some(u) => By::Op(u.name.to_string().into()),
        }
    }

    fn same(&self, o: &By) -> bool {
        match (self, o) {
            (By::Value, By::Value) => true,
            (By::Coll(a), By::Coll(b)) => match (crate::catalog::partition::comparator_order(a), crate::catalog::partition::comparator_order(b)) {
                (None, None) => a.oid == b.oid,
                (f, g) => f == g,
            },
            (By::Op(a), By::Op(b)) => a == b,
            _ => false,
        }
    }
}

/// Whether what `p` says of its order agrees with `keys`, which the plan takes it to come sorted by: each in the same order, not only
/// sorted (two collations' orders of one column are two: a set operation over a DISTINCT read in the one's while it compares by the
/// other's loses rows, and invents some). The Sort a merge join has its outer side in is by the values, or by the collation it
/// compares under (`merge_dirs`), a window's by the column's; an ORDER BY or a set operation above by either. Whoever leaves a sort
/// out because of its input's order asks this first.
fn same_orders(p: &Arc<Plan>, keys: &[SortKey], ctx: &ExecCtx) -> bool {
    runs_sorted(p, &keys.iter().map(|k| KeyBelow { e: Some(k.expr.clone()), desc: k.desc, nulls_first: k.nulls_first }).collect::<Vec<_>>(), ctx) && keys.iter().all(|k| order_of(p, &k.expr, false, &own_order, ctx).is_some_and(|o| o.same(&By::using(k.using.as_ref()))))
}

/// The order of `e` over the rows of `p`, a node that names no key of its own for it: its column's (a DISTINCT, a grouping, a window
/// and a set operation sort by that). None: not known, or a merge join (`merged`: one above, below which `p` is) may have sorted
/// them by the values. By the values: certain of a column that sorts by them whoever sorts it.
fn own_order(p: &Plan, e: &Expr, merged: bool, ctx: &ExecCtx) -> Option<By> {
    match By::coll(column_order(p, e, ctx)?) {
        By::Value => Some(By::Value),
        o => (!merged && !over_merge(p, ctx)).then_some(o),
    }
}

/// A grouping right below the LIMIT `limit`, over `input`, runs in the form the LIMIT's plan has of it.
fn note_below_limit(limit: &Arc<Plan>, input: &Arc<Plan>, ctx: &ExecCtx) {
    let mut q = input;
    while let Plan::Project { input: i, .. } | Plan::Filter { input: i, .. } = &**q {
        q = i;
    }
    match &**q {
        Plan::Agg { sets: None, .. } => super::pghash::note_limit_grouping(limit, q, ctx),
        Plan::Distinct { on: None, .. } => super::pghash::note_limit_distinct(limit, q, ctx),
        // The Limit can favor a sorted SetOp even without ORDER BY.
        Plan::Sort { .. } | Plan::SetOp { kind: SetOpKind::Intersect | SetOpKind::Except, .. } => super::pghash::note_order_grouping(limit, q, ctx),
        _ => {}
    }
}

/// A sort key of a node above as an expression over the rows of one below it (None: not of its columns).
#[derive(Clone)]
struct KeyBelow {
    e: Option<Expr>,
    desc: bool,
    nulls_first: bool,
}

impl KeyBelow {
    fn is_col(&self, c: usize) -> bool {
        matches!(self.e.as_ref().map(Expr::uncollated), Some(Expr::Col(i, _)) if *i == c)
    }

    fn all(keys: &[KeyBelow], f: impl Fn(&Expr) -> Option<Expr>) -> Vec<KeyBelow> {
        keys.iter().map(|k| KeyBelow { e: k.e.as_ref().and_then(&f), ..*k }).collect()
    }
}

/// Whether what gives `p` its order, as it runs, sorts by `keys` one after the other: a DISTINCT, a GROUP BY or a set operation may be hashed,
/// which is decided for it alone, whatever the plan above took it to be (with sorts and hashed grouping both disabled, sorted there and hashed
/// here), and a plan tells columns by their names, which two constants can share.
fn runs_sorted(p: &Arc<Plan>, keys: &[KeyBelow], ctx: &ExecCtx) -> bool {
    match &**p {
        // (None named: a Unique over an input in some order already.)
        Plan::Distinct { on: None, input, .. } => match super::pghash::distinct_order(p, ctx) {
            Some(cols) if cols.is_empty() => runs_sorted(input, keys, ctx),
            Some(cols) => keys.len() <= cols.len() && keys.iter().zip(&cols).all(|(k, c)| k.is_col(*c)),
            None => false,
        },
        // (With a DISTINCT or ordered aggregate it sorts its groups in any case: `AggNode::group_order`.)
        Plan::Agg { groups, sets: None, aggs, .. } => {
            groups.is_empty()
                || aggs.iter().any(|a| a.distinct || !a.order_by.is_empty())
                || super::pghash::agg_estimate(p, ctx)
                    .sorted
                    .as_ref()
                    .is_some_and(|by| keys.iter().zip(by).all(|(k, &(c, desc, nulls_first))| k.is_col(c) && (k.desc, k.nulls_first) == (desc, nulls_first)))
        }
        Plan::Agg { sets: Some(_), .. } => false,
        Plan::SetOp { kind, all, .. } => {
            !(*all && *kind == SetOpKind::Union)
                && super::pghash::setop_order(p, ctx)
                    .is_some_and(|o| keys.len() <= o.cols.len() && keys.iter().zip(&o.cols).all(|(k, c)| k.is_col(*c) && !k.desc && !k.nulls_first))
        }
        // (Of a column its ORDER BY doesn't name nothing is known, whatever order its input has it in: a Sort bounded by a LIMIT leaves ties as they fall.)
        Plan::Sort { keys: by, .. } => {
            let same = |k: &KeyBelow, b: &SortKey| {
                k.e.as_ref().is_some_and(|e| b.expr.uncollated().same_as(e.uncollated())) && (k.desc, k.nulls_first) == (b.desc, b.nulls_first)
            };
            keys.len() <= by.len() && keys.iter().zip(by).all(|(k, b)| same(k, b))
        }
        Plan::CteScan { id, .. } => {
            let cte = ctx.cte_plans.borrow().get(id).cloned();
            cte.is_none_or(|c| runs_sorted(c.plan(), keys, ctx))
        }
        Plan::With { body, .. } => runs_sorted(body, keys, ctx),
        // (Asked before the LIMIT's node is opened, which says so then: the first estimate asked for is the one it runs by.)
        Plan::Limit { input, .. } => {
            note_below_limit(p, input, ctx);
            runs_sorted(input, keys, ctx)
        }
        Plan::Project { input, exprs } => runs_sorted(input, &KeyBelow::all(keys, |e| super::agg::through_projection(e.uncollated(), exprs)), ctx),
        Plan::Join { left, nleft, hash, .. } => {
            // (A column of the inner side by the outer's that it equals, as `order_of` has it.)
            let outer = |e: &Expr| match e.columns().iter().all(|c| c < nleft) {
                true => Some(e.clone()),
                false => hash.as_ref().and_then(|(l, r)| Some(l[r.iter().position(|x| x.clone().remap_cols(&|c| c + nleft).uncollated().same_as(e.uncollated()))?].clone())),
            };
            runs_sorted(left, &KeyBelow::all(keys, outer), ctx)
        }
        Plan::Filter { input, .. } | Plan::Barrier { input, .. } | Plan::Context { input, .. } | Plan::LockRows { input, .. } => runs_sorted(input, keys, ctx),
        _ => true,
    }
}

/// Whether nobody can say how `p`'s output column `c` sorts.
fn blind(p: &Plan, c: usize, ctx: &ExecCtx) -> bool {
    let ty = match p {
        Plan::Agg { groups, .. } => groups[c].ty(),
        _ => crate::sql::paths::colls::run_types(p, ctx).get(c).cloned().unwrap_or(crate::types::DataType::Unknown),
    };
    (ty.collatable() || ty == crate::types::DataType::Unknown) && column_collation(p, c, ctx).is_none()
}

/// Whether the rows of `p` may come in the order a merge join below has its outer side in, or a grouping in one it couldn't name. (Of every kind of node, each by name: one
/// that hands on its input's rows and isn't followed here is taken for sorted by whoever asks, and loses rows.)
fn over_merge(p: &Plan, ctx: &ExecCtx) -> bool {
    over_merge_in(p, &mut Vec::new(), ctx)
}

/// `over_merge`, each CTE looked at once (`seen`: their ids; one may read another twice, that one a third twice).
fn over_merge_in(p: &Plan, seen: &mut Vec<usize>, ctx: &ExecCtx) -> bool {
    let mut over = |p: &Plan| over_merge_in(p, seen, ctx);
    match p {
        Plan::Join { left, meta, .. } => meta.method == Some(crate::sql::plan::JoinMethod::Merge) || over(left),
        Plan::Project { input, .. }
        | Plan::ProjectSet { input, .. }
        | Plan::Filter { input, .. }
        | Plan::Barrier { input, .. }
        | Plan::Context { input, .. }
        | Plan::Limit { input, .. }
        | Plan::LockRows { input, .. }
        | Plan::Distinct { input, on: Some(_), .. }
        | Plan::Window { input, .. } => over(input),
        // (Sorted by keys whose collation it may not have found, either.)
        Plan::Distinct { input, on: None, .. } => over(input) || (0..crate::sql::binder::plan_width(p)).any(|c| blind(p, c, ctx)),
        Plan::Agg { input, groups, .. } => over(input) || (0..groups.len()).any(|c| blind(p, c, ctx)),
        Plan::Append { inputs, .. } => inputs.iter().any(|i| over(i)),
        Plan::SetOp { left, right, .. } => over(left) || over(right),
        Plan::Recursive { base, recursive, .. } => over(base) || over(recursive),
        Plan::With { ctes, body, .. } => over(body) || ctes.iter().any(|(_, p)| over(p)),
        Plan::CteScan { id, .. } => {
            if seen.contains(id) {
                return false;
            }
            seen.push(*id);
            ctx.cte_plans.borrow().get(id).cloned().is_some_and(|p| over_merge_in(p.plan(), seen, ctx))
        }
        // (What RETURNING gives comes as the rows were found.)
        Plan::Insert(_) | Plan::Update(_) | Plan::Delete(_) | Plan::Merge(_) => true,
        // (In an order of its own, which `order_of` reads.)
        Plan::Sort { .. } => false,
        // (No join below.)
        Plan::One
        | Plan::Empty { .. }
        | Plan::Values { .. }
        | Plan::Scan(_)
        | Plan::SysScan { .. }
        | Plan::FunctionScan { .. }
        | Plan::PlCall { .. }
        | Plan::WorkScan { .. }
        | Plan::EnrScan { .. }
        | Plan::Foreign(_) => false,
    }
}

/// Whether a Sort by `k` compares the values as they are.
fn key_by_value(k: &SortKey) -> bool {
    matches!(By::using(k.using.as_ref()), By::Value)
}

/// Of a Sort or an index scan that gives `p` its order: the order `e`, a key of it, is in. None: not a key of it, or none is found.
fn found_order(p: &Plan, e: &Expr, ctx: &ExecCtx) -> Option<By> {
    order_of(p, e, false, &|_, _, _, _| None, ctx)
}

/// `found_order`, and what `own` says of the node none is found below (`merged`: of one a merge join above it takes its order from).
fn order_of(p: &Plan, e: &Expr, merged: bool, own: &dyn Fn(&Plan, &Expr, bool, &ExecCtx) -> Option<By>, ctx: &ExecCtx) -> Option<By> {
    let e = e.uncollated();
    let found = match p {
        Plan::Sort { keys, .. } => match keys.iter().find(|k| k.expr.uncollated().same_as(e)) {
            Some(k) => Some(By::using(k.using.as_ref())),
            // (By another member of its class: certain only where all of the Sort is by the values.)
            None => keys.iter().all(key_by_value).then_some(By::Value),
        },
        Plan::Scan(s) => match (e, s.index.as_ref()) {
            // (`order`: by a made operator class, all of the index's keys in it.)
            (Expr::Col(c, _), Some((ix, b))) => ix
                .columns
                .iter()
                .position(|k| matches!(k.key, crate::catalog::IndexKey::Column(at) if at == *c))
                .map(|i| match (b.order.get(i).and_then(|k| k.using.as_ref()), b.coll(i)) {
                    (Some(u), _) => By::using(Some(u)),
                    (None, Some(k)) if !k.trims_only() => By::Coll(if k.bpchar { k.coll.blank_trimmed() } else { k.coll.clone() }),
                    _ => By::Value,
                }),
            _ => None,
        },
        Plan::Project { input, exprs } => match super::agg::through_projection(e, exprs) {
            Some(e) => return order_of(input, &e, merged, own, ctx),
            None => None,
        },
        Plan::Filter { input, .. } | Plan::Barrier { input, .. } | Plan::Limit { input, .. } => return order_of(input, e, merged, own, ctx),
        Plan::Join { left, right, hash, nleft, meta, .. } => {
            let merge = meta.method == Some(crate::sql::plan::JoinMethod::Merge);
            // (A key it compares under a collation: its rows come in that one's order where they are sorted for it, `sorted_for`. An index's
            // or a Sort's below stay as they come, by a pattern class's bytes say, whatever it compares under.)
            let for_it = merge && !comes_sorted(left, ctx);
            let collated = |i: usize| meta.merge_dirs.get(i).filter(|_| for_it).and_then(|d| d.2.as_ref()).map(|u| By::using(Some(u)));
            let below = |e: &Expr| order_of(left, e, merged || merge, own, ctx);
            if e.columns().iter().all(|c| c < nleft) {
                let key = hash.as_ref().and_then(|(l, _)| l.iter().position(|x| x.uncollated().same_as(e)));
                return key.and_then(collated).or_else(|| below(e));
            }
            // (A column of the inner side comes in the order of the outer's that it equals.)
            // (Of a hash join or a nested loop: not where they are equal under a nondeterministic collation, which 'a' and 'A' can be.
            // Nobody takes such rows for sorted today; if a plan does, they are sorted.)
            let exact = |p: &Plan, x: &Expr| {
                (matches!(x, Expr::Col(..)) || !x.ty().collatable()) && column_order(p, x, ctx).is_some_and(|o| o.is_none_or(|c| c.deterministic))
            };
            match hash.as_ref().and_then(|(l, r)| Some((l, r, r.iter().position(|x| x.clone().remap_cols(&|c| c + nleft).uncollated().same_as(e))?))) {
                Some((l, r, i)) if merge || (exact(left, &l[i]) && exact(right, &r[i])) => return collated(i).or_else(|| below(&l[i])),
                Some(_) => return None,
                None => None,
            }
        }
        Plan::CteScan { id, .. } => match ctx.cte_plans.borrow().get(id).cloned() {
            Some(p) => return order_of(p.plan(), e, merged, own, ctx),
            None => None,
        },
        // (A system table's columns: a name, an oid, a number.)
        Plan::SysScan { .. } => Some(By::Value),
        _ => None,
    };
    found.or_else(|| own(p, e, merged, ctx))
}

/// The order of `e` over `plan`'s rows as its type and collation sort it. Some(None): by value; None: not known.
fn column_order(plan: &Plan, e: &Expr, ctx: &ExecCtx) -> Option<Option<Arc<crate::types::collation::Collation>>> {
    let (ty, cat) = (e.ty(), ctx.catalog());
    match (ty.collatable(), e) {
        (false, _) => Some(crate::types::collation::for_type(&cat, &ty)),
        (true, Expr::Col(c, _)) => column_collation(plan, *c, ctx).map(|n| super::agg::string_order(&cat, Some(&n), &ty)),
        (true, _) => match crate::sql::paths::colls::run_expr_collation(plan, e, ctx) {
            Some(n) => Some(super::agg::string_order(&cat, Some(&n), &ty)),
            None => by_bytes(plan, e, ctx).then_some(None),
        },
    }
}

/// The name of the collation of `p`'s output column `c` (`colls`), or "C" of a computed one that no other one can reach.
pub(super) fn column_collation(p: &Plan, c: usize, ctx: &ExecCtx) -> Option<String> {
    crate::sql::paths::colls::run_col_collation(p, c, ctx).or_else(|| match p {
        Plan::Project { input, exprs } => match exprs.get(c)? {
            Expr::Col(j, _) => column_collation(input, *j, ctx),
            e => by_bytes(input, e, ctx).then(|| "C".into()),
        },
        Plan::Sort { input, .. }
        | Plan::Filter { input, .. }
        | Plan::Distinct { input, .. }
        | Plan::Limit { input, .. }
        | Plan::LockRows { input, .. }
        | Plan::Barrier { input, .. } => column_collation(input, c, ctx),
        _ => None,
    })
}

/// Whether `e` over `p`'s rows sorts by bytes whatever collation it derives: the database's default does, and every one in it.
fn by_bytes(p: &Plan, e: &Expr, ctx: &ExecCtx) -> bool {
    let cat = ctx.catalog();
    let bytes = |n: &str| crate::types::collation::by_name(&cat, n).is_some_and(|c| c.bytewise() && c.deterministic);
    let mut ok = bytes("default");
    e.walk(&mut |x| {
        ok = ok
            && match x {
                Expr::Collate(_, n, _) => bytes(n),
                Expr::Col(c, t) if t.collatable() => column_collation(p, *c, ctx).is_some_and(|n| bytes(&n)),
                Expr::Field(_, _, t) => !t.collatable(),
                Expr::Subquery(..) | Expr::Outer(..) | Expr::Agg(..) | Expr::Window(..) | Expr::Srf(..) | Expr::CoerceToDomain(..) => false,
                _ => true,
            };
    });
    ok
}

/// `<` over values of type `ty` in the order `by`.
fn lt_by(ty: &crate::types::DataType, by: Arc<crate::types::collation::Collation>) -> Option<Arc<crate::sql::func::FuncDef>> {
    let lt = crate::sql::func::family_op("<", ty).ok()?.def;
    Some(Arc::new(crate::sql::func::FuncDef { coll: Some(by), ..(*lt).clone() }))
}

/// Whether `node` itself says its rows come by `keys`, each a column.
fn comes_by(node: &BoxNode, keys: &[SortKey], ctx: &ExecCtx) -> bool {
    node.output_order(ctx).is_some_and(|o| {
        keys.len() <= o.len()
            && keys.iter().zip(&o).all(|(k, &(c, desc, nf))| {
                k.using.is_none() && matches!(k.expr, Expr::Col(i, _) if i == c) && k.desc == desc && k.nulls_first == nf
            })
    })
}

/// `rows` and their merge keys in the merge's order: as they come when they do, else sorted.
fn in_merge_order(rows: Vec<Row>, keys: Vec<Vec<Value>>, cmp: &dyn Fn(&[Value], &[Value]) -> Result<Ordering>) -> Result<(Vec<Row>, Vec<Vec<Value>>)> {
    let mut sorted = true;
    for w in keys.windows(2) {
        sorted &= cmp(&w[0], &w[1])? != Ordering::Greater;
    }
    if sorted {
        return Ok((rows, keys));
    }
    let mut failed = None;
    let mut both: Vec<(Row, Vec<Value>)> = rows.into_iter().zip(keys).collect();
    both.sort_by(|a, b| {
        cmp(&a.1, &b.1).unwrap_or_else(|e| {
            failed.get_or_insert(e);
            Ordering::Equal
        })
    });
    match failed {
        Some(e) => Err(e),
        None => Ok(both.into_iter().unzip()),
    }
}

/// A merge join's keys in its inputs' order: the inner input's sort, when it is a Sort (else
/// ascending).
fn merge_sort_keys(rkeys: &[Expr], right: &Plan, dirs: &[(bool, bool, Option<Arc<crate::sql::func::FuncDef>>)]) -> Vec<SortKey> {
    let key = |(i, k): (usize, &Expr)| {
        let found = match (right, dirs.get(i)) {
            (_, Some((desc, nulls_first, using))) => Some(SortKey { expr: k.clone(), desc: *desc, nulls_first: *nulls_first, using: using.clone() }),
            (Plan::Sort { keys, .. }, None) => keys.iter().find(|s| s.expr.same_as(k)).cloned(),
            _ => None,
        };
        found.unwrap_or(SortKey { expr: k.clone(), desc: false, nulls_first: false, using: None })
    };
    rkeys.iter().enumerate().map(key).collect()
}

/// Whether `keep` reads none of a joined row's columns. The rows of a hash join that are only
/// counted are then of no columns, not a NULL for each, made and dropped again: a chain of nine
/// joins' top join made 21 for each of its 294,738 rows.
/// Asked once, as the counting begins (`HashJoinNode::none`). Asked of `keep` for each joined
/// row it cost TPC-H q07 and q08 0.2-0.4%; a flag tested for each row in the pipeline's copies
/// as well cost q10 0.3% (and bought nothing: a pipeline's last stage hands a count(*) its
/// rows unmade).
fn reads_none(keep: Option<&[bool]>) -> bool {
    keep.is_some_and(|k| !k.contains(&true))
}

/// What a join's output needs copied: `need` and the columns its condition reads.
fn join_keep(need: Option<&[bool]>, cond: Option<&Expr>, width: usize) -> Option<Box<[bool]>> {
    let mut k: Vec<bool> = need?.to_vec();
    if let Some(c) = cond
        && !super::need::mark(c, &mut k)
    {
        return None;
    }
    k.resize(width.max(k.len()), false);
    Some(k.into_boxed_slice())
}

impl HashJoinNode {
    #[allow(clippy::too_many_arguments)]
    fn new(
        kind: JoinKind,
        left: BoxNode,
        left_plan: Arc<Plan>,
        right_plan: Arc<Plan>,
        lkeys: Vec<Expr>,
        rkeys: Vec<Expr>,
        cond: Option<Expr>,
        nleft: usize,
        nright: usize,
        meta: &crate::sql::plan::JoinMeta,
        need: Option<&[bool]>,
    ) -> Self {
        let (lnorm, rnorm) = super::pipe::norms(&lkeys, &rkeys);
        let rerun: Box<[usize]> = lkeys.iter().enumerate().filter(|(_, e)| key_reruns(e)).map(|(i, _)| i).collect();
        let keep = join_keep(need, cond.as_ref(), nleft + nright);
        HashJoinNode {
            none: false,
            take_last: false,
            keep,
            above: need.map(|n| (nleft..nleft + nright).map(|i| n.get(i).copied().unwrap_or(false)).collect()),
            carried: meta.hash_carried.clone(),
            lnorm,
            rnorm,
            level: super::pipe::ALL,
            tried: false,
            whole_probe: false,
            shared_matched: None,
            restricted: false,
            ready: false,
            kind,
            left,
            right_plan,
            lkeys,
            rkeys,
            cond,
            nleft,
            nright,
            table: None,
            matched: Vec::new(),
            cur: None,
            unmatched_right: None,
            nbuckets: meta.hash_buckets,
            merge: meta.method == Some(crate::sql::plan::JoinMethod::Merge),
            merge_dirs: meta.merge_dirs.clone(),
            outer_by_value: 0,
            merged: Vec::new().into_iter(),
            first: None,
            kbuf: Vec::new(),
            outer_first: meta.outer_first,
            merge_end: None,
            outer_tuples: None,
            rare: meta.method == Some(crate::sql::plan::JoinMethod::Merge),
            spare: Vec::new(),
            okeys: None,
            store_keys: None,
            rerun,
            probe_ended: false,
            inner_est: meta.hash_inner.filter(|_| meta.method != Some(crate::sql::plan::JoinMethod::Merge)),
            msim: (meta.method == Some(crate::sql::plan::JoinMethod::Merge)
                && matches!(kind, JoinKind::Inner | JoinKind::Left | JoinKind::Semi | JoinKind::Anti))
            .then(|| Box::new(MergeAsk { inner_unique: meta.inner_unique, material: meta.material, run: None })),
            filter_key: 0,
            single: meta.inner_unique,
            left_plan,
            batching: None,
        }
    }

    /// Whether ExecHashJoin would read the outer side's first row before building the hash
    /// table: it fills the outer side, or the outer side starts sooner than the hash is
    /// built, and it doesn't fill the inner side. Not a Parallel Hash Join (`parallel_aware`),
    /// which `build_waits` and the build's failure ask after this.
    fn reads_outer_first(&self) -> bool {
        !self.merge
            && !matches!(self.kind, JoinKind::Right | JoinKind::Full)
            && (self.outer_first || matches!(self.kind, JoinKind::Left | JoinKind::Anti))
    }

    /// Whether EXPLAIN shows this join as a Parallel Hash Join: its inner side a Parallel
    /// Hash's (`ExecCtx::parallel_hashes`), or the side it hashes that join's outer Parallel
    /// Seq Scan (EXPLAIN hashing the other way round, as `build_hashed` takes it). Its
    /// participants share the table, and ExecHashJoin's `parallel` branch reads no outer row
    /// before it is built (`hj_FirstOuterTupleSlot = NULL`): an empty one that needs no
    /// NULL-extended outer row leaves the outer side "never executed".
    fn parallel_aware(&self, ctx: &ExecCtx) -> bool {
        let right = Arc::as_ptr(&self.right_plan) as usize;
        ctx.parallel_hashes.borrow().iter().any(|p| p.inner == right || (p.outer_seq && p.outer == Some(right)))
    }

    /// Whether the outer side's first row is read before the build: as ExecHashJoin does
    /// when that shows, under EXPLAIN ANALYZE (the Hash "never executed") or when the build
    /// can be seen by itself (a notice, a volatile call). Otherwise the build comes first,
    /// so the probes can run in a parallel scan's workers.
    fn build_waits(&self, ctx: &ExecCtx) -> bool {
        self.reads_outer_first()
            && (ctx.instrumented() || crate::sql::explain::plan_observable(&self.right_plan))
            && !self.parallel_aware(ctx)
    }

    /// The build failed with `e`: as ExecHashJoin, which would have read the outer side
    /// first, nothing when that has no row (the inner side never ran), else the error (the
    /// outer side's own first, if it fails).
    fn outer_empty_or(&mut self, e: crate::error::Error, ctx: &ExecCtx) -> Result<Option<super::pipe::Item>> {
        // (A cancel, a timeout, want of memory or disk is the statement's, whichever side it came in.)
        if matches!(&e.code[..2], "57" | "53" | "58" | "XX") {
            return Err(e);
        }
        match self.left.next(ctx)? {
            None => Ok(None),
            Some(_) => Err(e),
        }
    }

    /// `matched` for a table of `n` inner rows: a right or full join's NULL-extended rows are
    /// the ones nothing matched; no other kind reads it, and `step` keeps it for those only.
    fn matched_rows(kind: JoinKind, n: usize) -> Vec<bool> {
        match kind {
            JoinKind::Right | JoinKind::Full => vec![false; n],
            _ => Vec::new(),
        }
    }

    fn build(&mut self, ctx: &ExecCtx) -> Result<()> {
        if self.table.is_some() {
            return Ok(());
        }
        if let Some(est) = self.inner_est {
            return self.build_hashed(est, ctx);
        }
        self.start_outer_tuples(ctx);
        // (The inner columns the output and condition read, and the keys': the inner rows are
        // read with only those, the keys over them.)
        let narrow = self.inner_narrow(4, ctx);
        let rows = match &narrow {
            Some((n, need, _)) => super::collect_need(&self.right_plan, Some(need.clone()), ctx, |r| n.shrink(r))?,
            // (Still told the columns read: a Sort below counts its tuples by them.)
            None => super::collect_need(&self.right_plan, self.inner_cols(), ctx, |r| r)?,
        };
        // (EXPLAIN ANALYZE: how the rows bunch on their keys, which batching can't split.)
        if ctx.instr.borrow().is_some() {
            let mut st = InnerStats::new(self, &self.right_plan, ctx);
            for r in &rows {
                st.add(r, &self.rkeys, ctx)?;
            }
            st.record(&self.right_plan, ctx);
        }
        let keep = matches!(self.kind, JoinKind::Right | JoinKind::Full);
        // (A merge join meets equal inner rows in their (sorted) order.)
        let rkeys = narrow.as_ref().map_or(&self.rkeys, |(_, _, k)| k);
        let mut built = build_hash(rows, rkeys, &self.rnorm, self.nbuckets, keep, self.merge, ctx)?;
        // (The inner columns the output and condition read, and the keys' (the outer side's
        // restriction evaluates them again): the table keeps only those.)
        if let Some((n, ..)) = &narrow {
            built.narrowed(n.places());
        } else if let Some(k) = &self.keep {
            let mut inner = k.get(self.nleft..).map(<[bool]>::to_vec).unwrap_or_default();
            inner.resize(self.nright.max(inner.len()), false);
            if self.rkeys.iter().all(|e| super::need::mark(e, &mut inner)) {
                built.compact(&inner);
            }
        }
        self.matched = Self::matched_rows(self.kind, built.rows.len());
        self.table = Some(Arc::new(built));
        Ok(())
    }
}

impl HashJoinNode {
    /// The inner rows narrowed to the columns the join's output, its condition and its keys
    /// read (`Narrow`, when `min` columns or more go), the mask the inner side is opened with,
    /// and the keys over the narrowed rows. None: whole rows (under EXPLAIN ANALYZE, whose
    /// sizes read them).
    fn inner_narrow(&self, min: usize, ctx: &ExecCtx) -> Option<(Narrow, Vec<bool>, Vec<Expr>)> {
        if ctx.instrumented() {
            return None;
        }
        let inner = self.inner_cols()?;
        let n = Narrow::dropping(&inner, self.nright, min)?;
        let keys = self.rkeys.iter().map(|e| n.expr(e)).collect::<Option<Vec<_>>>()?;
        Some((n, inner, keys))
    }

    /// The inner columns the join's output, its condition and its keys read (None: all). A
    /// semi or anti join returns its outer rows only: its condition and keys'.
    fn inner_cols(&self) -> Option<Vec<bool>> {
        let mut inner = match &self.keep {
            Some(k) => k.get(self.nleft..).map(<[bool]>::to_vec).unwrap_or_default(),
            None if matches!(self.kind, JoinKind::Semi | JoinKind::Anti) => {
                let mut m = Vec::new();
                if let Some(c) = &self.cond
                    && !super::need::mark(c, &mut m)
                {
                    return None;
                }
                m.get(self.nleft..).map(<[bool]>::to_vec).unwrap_or_default()
            }
            None => return None,
        };
        inner.resize(self.nright.max(inner.len()), false);
        if !self.rkeys.iter().all(|e| super::need::mark(e, &mut inner)) {
            return None;
        }
        // (The Hash's target list has them too: `JoinMeta::hash_carried`.)
        for &c in &self.carried {
            if let Some(x) = inner.get_mut(c) {
                *x = true;
            }
        }
        Some(inner)
    }

    /// Whether an outer row of keys `k` ends an inner or semi merge join, as ExecMergeJoin
    /// ends it having read that row: a null first key sorting last (MJEVAL_ENDOFJOIN), or
    /// keys past every inner row that can match (the inner side runs out, MJ_ENDINNER).
    /// The outer rows after it are never read.
    /// (The outer side is sorted either way, `sorted_for`; an inner side whose order is only the
    /// planner's word is asked for its greatest key, not its last. The same under EXPLAIN
    /// ANALYZE, whose statement may write what it reads.)
    /// (By the leading keys the outer rows come by the values of. In another order, an ICU collation's, an enum's, what is past the
    /// inner side's last key by value may be followed by what isn't.)
    fn merge_passed(&mut self, k: &[Value], ctx: &ExecCtx) -> Result<bool> {
        let by_value = self.outer_by_value;
        if by_value == 0 {
            return Ok(false);
        }
        if self.merge_end.is_none() {
            let mut keys = self.merge_keys();
            keys.truncate(by_value);
            let t = self.table.as_ref().unwrap();
            let sorted = comes_sorted(&self.right_plan, ctx) && keys_by_value(&self.right_plan, &self.rkeys, &self.merge_dirs, ctx) >= by_value;
            let mut last: Option<Vec<Value>> = None;
            for j in (0..t.rows.len()).rev() {
                let ik = normed(eval_all(&self.rkeys, &t.inner(j).to_row(), ctx)?, &self.rnorm);
                if ik.iter().any(Value::is_null) {
                    continue;
                }
                let mut order = Ordering::Greater;
                if let Some(l) = &last {
                    for (i, k) in keys.iter().enumerate() {
                        order = compare_values(&ik[i], &l[i], k, ctx)?;
                        if order != Ordering::Equal {
                            break;
                        }
                    }
                }
                if order == Ordering::Greater {
                    last = Some(ik);
                }
                if sorted {
                    break;
                }
            }
            self.merge_end = Some(last.map(|l| (keys, l)));
        }
        let Some(Some((keys, last))) = &self.merge_end else {
            return Ok(false);
        };
        if k.first().is_some_and(Value::is_null) && !keys[0].nulls_first {
            return Ok(true);
        }
        if k.iter().any(Value::is_null) {
            return Ok(false);
        }
        for (i, sk) in keys.iter().enumerate() {
            match compare_values(&k[i], &last[i], sk, ctx)? {
                Ordering::Equal => {}
                o => return Ok(o == Ordering::Greater),
            }
        }
        Ok(false)
    }

    /// EXPLAIN ANALYZE of a merge join: the join read an outer row with keys `k` (None: the
    /// outer side's end), for what ExecMergeJoin's walk of the two sorted inputs has its
    /// inner plan return (`mergesim::Run`, started here over the inner rows). `l`: the
    /// outer row, for a join filter's verdict on its pairs.
    #[inline(never)]
    fn merge_reads(&mut self, k: Option<&[Value]>, l: Option<&[Value]>, ctx: &ExecCtx) -> Result<()> {
        use super::mergesim::{Flags, Run};
        let Some(mut m) = self.msim.take() else { return Ok(()) };
        if m.run.is_none() {
            let (Some(t), Some(instr)) = (self.table.as_ref(), ctx.instr.borrow().clone()) else { return Ok(()) };
            // (A volatile join filter is asked once a pair, by the join alone.)
            if self.cond.as_ref().is_some_and(Expr::is_volatile) || self.level != super::pipe::ALL || self.batching.is_some() {
                return Ok(());
            }
            let types = crate::sql::paths::analyzejoins::col_types(&self.right_plan);
            let cols = self.inner_cols();
            let mut ikeys = Vec::with_capacity(t.rows.len());
            let mut lens = m.material.then(Vec::new);
            for j in 0..t.rows.len() {
                let row = t.inner(j).to_row();
                ikeys.push(normed(eval_all(&self.rkeys, &row, ctx)?, &self.rnorm));
                if let Some(l) = &mut lens {
                    l.push(super::workmem::minimal_tuple_len_cols(&row, &types, cols.as_deref(), ctx));
                }
            }
            let anti = self.kind == JoinKind::Anti;
            let single_match = self.kind == JoinKind::Semi || m.inner_unique;
            let flags = Flags {
                fill_outer: matches!(self.kind, JoinKind::Left | JoinKind::Anti),
                anti,
                single_match,
                // (final_cost_mergejoin: only when every join clause is a merge clause.)
                skip_mark_restore: (single_match || anti) && self.cond.is_none(),
                extra_marks: m.material,
            };
            let inner_key = Arc::as_ptr(&self.right_plan) as usize;
            m.run = Some(Run::new(self.merge_keys(), ikeys, lens, flags, inner_key, instr, ctx));
        }
        let more = {
            let (t, keep, cond) = (self.table.as_ref(), self.keep.as_deref(), self.cond.as_ref());
            let mut qual = |j: usize| match (cond, t, l) {
                (Some(c), Some(t), Some(l)) => eval_bool(c, &super::pipe::joined(l, t.inner(j), keep, 0), ctx),
                _ => Ok(true),
            };
            m.run.as_mut().unwrap().outer(k, &mut qual, ctx)?
        };
        if more && k.is_some() {
            self.msim = Some(m);
        }
        Ok(())
    }

    fn merge_keys(&self) -> Vec<SortKey> {
        merge_sort_keys(&self.rkeys, &self.right_plan, &self.merge_dirs)
    }

    /// A Merge Right / Full Join (nodeMergejoin.c): both inputs sorted on the keys, walked
    /// together; an inner row nothing matched comes out when the walk passes it.
    fn merge_outer(&mut self, ctx: &ExecCtx) -> Result<Vec<Row>> {
        let mut outer = Vec::new();
        while let Some(r) = self.left.next(ctx)? {
            ctx.check()?;
            outer.push(r);
        }
        let inner = super::collect_need(&self.right_plan, self.inner_cols(), ctx, |r| r)?;
        let sort_keys = self.merge_keys();
        let okeys: Vec<Vec<Value>> = outer
            .iter()
            .map(|r| eval_all(&self.lkeys, r, ctx).map(|k| normed(k, &self.lnorm)))
            .collect::<Result<_>>()?;
        let ikeys: Vec<Vec<Value>> = inner
            .iter()
            .map(|r| eval_all(&self.rkeys, r, ctx).map(|k| normed(k, &self.rnorm)))
            .collect::<Result<_>>()?;
        let cmp = |a: &[Value], b: &[Value]| -> Result<Ordering> {
            for (i, k) in sort_keys.iter().enumerate() {
                match compare_values(&a[i], &b[i], k, ctx)? {
                    Ordering::Equal => {}
                    o => return Ok(o),
                }
            }
            Ok(Ordering::Equal)
        };
        // (The walk below needs both sides sorted: one that isn't is, `comes_sorted`.)
        let (outer, okeys) = in_merge_order(outer, okeys, &cmp)?;
        let (inner, ikeys) = in_merge_order(inner, ikeys, &cmp)?;
        let null = |k: &[Value]| k.iter().any(Value::is_null);
        let fill_outer = self.kind == JoinKind::Full;
        let mut matched = vec![false; inner.len()];
        let mut out = Vec::new();
        let unmatched_inner = |r: &Row| {
            let mut o = vec![Value::Null; self.nleft];
            o.extend(r.iter().cloned());
            o
        };
        let lead_nulls = ikeys.iter().take_while(|k| null(k)).count();
        let (mut i, mut j) = (0, 0);
        while i < outer.len() {
            ctx.check()?;
            let ok = &okeys[i];
            if null(ok) {
                if fill_outer {
                    let mut o = outer[i].clone();
                    o.extend(std::iter::repeat_n(Value::Null, self.nright));
                    out.push(o);
                }
                i += 1;
                continue;
            }
            // (Inner rows with a null key match nothing: those that come first, under NULLS
            // FIRST, are passed over before any match, as nodeMergejoin skips non-matchable
            // inner tuples; one with a null in a later key where it sorts, among the others.)
            while j < inner.len() && (j < lead_nulls || cmp(ok, &ikeys[j])? == Ordering::Greater) {
                if !matched[j] {
                    out.push(unmatched_inner(&inner[j]));
                }
                j += 1;
            }
            let mut end = j;
            while end < inner.len() && !null(&ikeys[end]) && cmp(ok, &ikeys[end])? == Ordering::Equal {
                end += 1;
            }
            let mut any = false;
            for k in j..end {
                let combined = concat_rows(&outer[i], &inner[k]);
                if let Some(c) = &self.cond
                    && !eval_bool(c, &combined, ctx)?
                {
                    continue;
                }
                any = true;
                matched[k] = true;
                out.push(combined);
            }
            if !any && fill_outer {
                let mut o = outer[i].clone();
                o.extend(std::iter::repeat_n(Value::Null, self.nright));
                out.push(o);
            }
            i += 1;
        }
        for k in j..inner.len() {
            if !matched[k] {
                out.push(unmatched_inner(&inner[k]));
            }
        }
        Ok(out)
    }
}

impl HashJoinNode {
    /// The Hash's tuple's columns, in its target list's order (the columns read above first):
    /// places in the inner rows of `width` columns, of those in `cols` (None: all).
    fn hash_order(&self, width: usize, cols: Option<&[bool]>) -> Vec<usize> {
        let inner = |c: usize| cols.is_none_or(|m| m.get(c).copied().unwrap_or(false));
        let up = |c: usize| self.above.as_ref().is_none_or(|m| m.get(c).copied().unwrap_or(false));
        let first = (0..width).filter(|&c| inner(c) && up(c));
        let rest = (0..width).filter(|&c| inner(c) && !up(c));
        first.chain(rest).collect()
    }

    /// Under EXPLAIN ANALYZE, the outer rows as a Hash of them would hold them
    /// (`outer_tuples`; whether EXPLAIN hashes them is its own): their columns read above
    /// or by the keys, those read above first.
    fn start_outer_tuples(&mut self, ctx: &ExecCtx) {
        if !ctx.instrumented() {
            return;
        }
        let types = crate::sql::paths::analyzejoins::col_types(&self.left_plan);
        let up = |c: usize| self.keep.as_ref().is_none_or(|m| m.get(c).copied().unwrap_or(false));
        let mut read: Vec<bool> = (0..types.len()).map(up).collect();
        if !self.lkeys.iter().all(|e| super::need::mark(e, &mut read)) {
            read.iter_mut().for_each(|r| *r = true);
        }
        let first = (0..types.len()).filter(|&c| read.get(c).copied().unwrap_or(false) && up(c));
        let rest = (0..types.len()).filter(|&c| read.get(c).copied().unwrap_or(false) && !up(c));
        self.rare = true;
        self.outer_tuples = Some(HashTuples {
            order: first.chain(rest).collect(),
            types,
            ktypes: key_types(&self.lkeys),
            // (PostgreSQL's Right / Full join keeps its hashed side's unmatched rows.)
            keep_nulls: matches!(self.kind, JoinKind::Left | JoinKind::Full),
            cat: ctx.catalog(),
            lens: Default::default(),
            out: Vec::new(),
        });
    }

    /// The outer side ended: its rows' tuples kept for EXPLAIN (`start_outer_tuples`).
    fn end_outer_tuples(&mut self, ctx: &ExecCtx) {
        if let Some(t) = self.outer_tuples.take()
            && let Some(instr) = ctx.instr.borrow().clone()
        {
            t.record(&self.left_plan, &instr);
        }
    }

    /// A planned hash join's build: the inner rows go into PostgreSQL's table as its Hash
    /// puts them there (`hashjoin::HashTable`), into batches past hash_mem.
    fn build_hashed(&mut self, est: (f64, u32), ctx: &ExecCtx) -> Result<()> {
        self.start_outer_tuples(ctx);
        // (create_hashjoin_plan's skew column: one clause, over an outer column.)
        let useskew = skew_column(&self.lkeys).is_some_and(|c| crate::sql::explain::pwagg::origin(&self.left_plan, c).is_some());
        // (A Parallel Hash's table is shared by the participants: their combined hash_mem
        // when it holds the table whole.)
        let ph = ctx.parallel_hashes.borrow().iter().find(|p| p.inner == Arc::as_ptr(&self.right_plan) as usize).copied();
        // (A Parallel Hash Join EXPLAIN shows the other way round, hashing this join's outer
        // side: the rows hashed here are its Parallel Seq Scan's, read by its participants in
        // no set order too.)
        let parallel = ph.is_some()
            || ctx
                .parallel_hashes
                .borrow()
                .iter()
                .any(|p| p.outer_seq && p.outer == Some(Arc::as_ptr(&self.right_plan) as usize));
        let shared = ph.as_ref().and_then(|p| super::hashjoin::HashTable::new_shared(p, ctx));
        let mut hj = shared.unwrap_or_else(|| super::hashjoin::HashTable::new(est.0, est.1, useskew, ctx));
        // (A table in batches, or a Parallel Hash's, narrowed for any column that goes: each
        // batch's table would keep only the others anyway (`Built::compact`, a copy a row at
        // each batch's load), the batch files hold only those, and a Parallel Hash's scan
        // workers make the narrowed rows. Other builds: when four or more go.)
        let narrow = self.inner_narrow(if parallel || hj.batched() { 1 } else { 4 }, ctx);
        let cols = self.inner_cols();
        let types = crate::sql::paths::analyzejoins::col_types(&self.right_plan);
        // (The Hash's tuple has the columns of its target list: a narrowed row's all.)
        let (ttypes, tcols) = match &narrow {
            Some((_, need, _)) => (types.iter().zip(need).filter(|(_, k)| **k).map(|(t, _)| t.clone()).collect(), None),
            None => (types.clone(), cols.clone()),
        };
        // (The tuple's columns in the Hash's target list order, as places in the rows read.)
        let order: Vec<usize> = self
            .hash_order(types.len(), cols.as_deref())
            .into_iter()
            .map(|c| narrow.as_ref().map_or(Some(c), |(n, ..)| n.place(c)))
            .collect::<Option<Vec<usize>>>()
            .unwrap_or_default();
        let rkeys = narrow.as_ref().map_or_else(|| self.rkeys.clone(), |(_, _, k)| k.clone());
        let ktypes = key_types(&rkeys);
        let keep_nulls = matches!(self.kind, JoinKind::Right | JoinKind::Full);
        if useskew && hj.wants_skew() {
            hj.build_skew(&skew_mcvs(&self.left_plan, &self.lkeys, ctx));
        }
        let mut st = ctx.instr.borrow().is_some().then(|| InnerStats::new(self, &self.right_plan, ctx));
        let cat = ctx.catalog();
        let need = narrow.as_ref().map_or_else(|| tcols.clone(), |(_, n, _)| Some(n.clone()));
        // (The keys of the rows in the table, in its rows' order while it has one batch: the
        // batch's table is made of them, not of the keys evaluated again.)
        let mut prekeys = Some(Vec::new());
        // (One key compared as an integer, the workers' value or a column of the row: the
        // keys kept as integers while every one is an integer, no vector a row;
        // `Built::of_ints`.)
        let mut preints = (rkeys.len() == 1 && self.rnorm.first().is_none_or(|n| *n == super::pipe::Norm::Int)).then(Vec::new);
        // (The tuples' lengths, the columns that stay from row to row counted once a run.)
        let mut lens = super::workmem::OrderLen::default();
        // (A Parallel Hash over a whole index-only scan: its rows read as the table's, the
        // same rows in another order, which nothing reads.)
        let inner_plan = match (&ph, &st) {
            (Some(_), None) => whole_index_as_seq(&self.right_plan).unwrap_or_else(|| self.right_plan.clone()),
            _ => self.right_plan.clone(),
        };
        ctx.statement(|| {
            let mut node = open_need(&inner_plan, need, ctx)?;
            // A Parallel Hash's inner rows: PostgreSQL's participants scan and insert them
            // in no set order, so the scan's workers read them as stored, their keys computed
            // there (after each row's columns).
            let base = match &*inner_plan {
                Plan::Scan(_) if parallel && st.is_none() => match self.rkeys.iter().map(super::kernel::compile).collect::<Option<Vec<_>>>() {
                    // (The rows wanted narrowed, of the columns the table keeps.)
                    Some(extra) => {
                        let proj = narrow.as_ref().map(|(n, ..)| n.cols.clone());
                        node.compute_in_workers(super::Computed { extra, any_order: true, proj, ..Default::default() }, ctx)?
                    }
                    None => None,
                },
                // A serial Hash reads its table whole, in order: the scan's chunks on this thread
                // (`Computed::whole`). Keys that are columns: an expression could fail on a row
                // with rows after it read already. (An unfiltered table's: a filtered one starts
                // its chunks itself.)
                Plan::Scan(p) if st.is_none() && !ctx.instrumented() && p.filter.is_none() && rkeys.iter().all(|k| matches!(k, Expr::Col(..))) => {
                    let proj = narrow.as_ref().map(|(n, ..)| n.cols.clone());
                    node.compute_in_workers(super::Computed { whole: true, proj, ..Default::default() }, ctx)?
                }
                _ => None,
            };
            // (A scan whose workers make the narrowed rows says so by their length; a join
            // below makes them itself, of the columns kept.)
            let picked = narrow.as_ref().is_some_and(|(n, ..)| base == Some(n.kept()))
                || (base.is_none()
                    && st.is_none()
                    && matches!(&*inner_plan, Plan::Join { .. })
                    && narrow.as_ref().is_some_and(|(n, ..)| node.project_columns(&n.cols, ctx)));
            // (The build reads the inner side to its end.)
            node.read_whole(ctx);
            // (One key that is a column of the rows held: read there where the workers
            // didn't compute it.)
            let kcol = match &rkeys[..] {
                [Expr::Col(c, _)] => Some(*c),
                _ => None,
            };
            // A projected join with plain column keys. Once batched, the table
            // never needs prekeys or preints, even if its batch count grows.
            if picked && base.is_none() && hj.batched()
                && let Some(keys) = rkeys.iter()
                    .map(|k| skew_column(std::slice::from_ref(k)).filter(|&i| i < ttypes.len()))
                    .collect::<Option<Vec<_>>>()
            {
                return hj.build_projected(&mut *node, &keys, &ktypes, keep_nulls, &ttypes, &order, &cat, ctx);
            }
            // (A scan's workers' rows a batch at a call, `Node::next_run`, read from its end.)
            let mut run: Vec<Row> = Vec::new();
            while let Some(mut r) = match run.pop() {
                Some(r) => Some(r),
                // (A serial Hash's a row at a time, each counted as it goes in: a spill can fail.)
                None if base.is_some() && parallel => {
                    node.next_run(&mut run, ctx)?;
                    run.reverse();
                    run.pop()
                }
                None => node.next(ctx)?,
            } {
                // (The workers' one key, while the keys are kept as integers: taken off the
                // row's end, no vector made for it.)
                let tail = match (base, &preints) {
                    (Some(b), Some(_)) if r.len() == b + 1 => r.pop(),
                    _ => None,
                };
                let computed = match base {
                    Some(b) if r.len() > b => Some(r.split_off(b)),
                    _ => None,
                };
                let r = match &narrow {
                    Some((n, ..)) if !picked => n.shrink(r),
                    _ => r,
                };
                if let Some(st) = &mut st {
                    st.add(&r, &self.rkeys, ctx)?;
                }
                if let Some(ints) = &mut preints
                    && computed.is_none()
                {
                    let kv = tail.as_ref().or_else(|| kcol.and_then(|c| r.get(c)));
                    let x = match kv {
                        Some(Value::Int4(x)) => Some(*x as i64),
                        Some(Value::Int8(x)) => Some(*x),
                        Some(Value::Int2(x)) => Some(*x as i64),
                        Some(Value::Null) if !keep_nulls => continue,
                        _ => None,
                    };
                    if let (Some(x), Some(kv)) = (x, kv) {
                        let h = super::pghash::combine(std::slice::from_ref(kv), &ktypes, Some(&cat));
                        let tlen = lens.of(&r, &ttypes, &order, ctx);
                        hj.build_insert(r, h, tlen, ctx)?;
                        if hj.batched() {
                            prekeys = None;
                            preints = None;
                        } else {
                            ints.push(x);
                        }
                        continue;
                    }
                }
                // (A key that isn't an integer: the keys so far as the others are kept.)
                if let Some(ints) = preints.take()
                    && let Some(p) = &mut prekeys
                {
                    p.extend(ints.into_iter().map(|x| vec![Value::Int8(x)]));
                }
                let k = match (computed, tail) {
                    (Some(k), _) => k,
                    (None, Some(v)) => vec![v],
                    (None, None) => eval_all(&rkeys, &r, ctx)?,
                };
                if !keep_nulls && k.iter().any(Value::is_null) {
                    continue;
                }
                let h = super::pghash::combine(&k, &ktypes, Some(&cat));
                let tlen = lens.of(&r, &ttypes, &order, ctx);
                hj.build_insert(r, h, tlen, ctx)?;
                if hj.batched() {
                    prekeys = None;
                } else if let Some(p) = &mut prekeys {
                    p.push(k);
                }
            }
            Ok(())
        })?;
        if hj.batched() {
            prekeys = None;
            preints = None;
        }
        if let Some(st) = st {
            st.record(&self.right_plan, ctx);
        }
        hj.finish_build();
        let (places, compact) = match &narrow {
            Some((n, ..)) => (Some(n.places()), None),
            None => (None, cols),
        };
        let ocols = self.keep.as_ref().and_then(|k| {
            let mut o = k.get(..self.nleft)?.to_vec();
            self.lkeys.iter().all(|e| super::need::mark(e, &mut o)).then_some(o)
        });
        self.batching = Some(Box::new(Batching {
            hj,
            rkeys,
            places,
            compact,
            outer: None,
            ocols,
            otypes: Vec::new(),
            oktypes: key_types(&self.lkeys),
            olen: Default::default(),
            okept: Vec::new(),
            cat,
            prekeys,
            preints,
        }));
        self.load_batch(ctx)
    }

    /// The batch's table, of the rows PostgreSQL's table holds now.
    fn load_batch(&mut self, ctx: &ExecCtx) -> Result<()> {
        let b = self.batching.as_mut().unwrap();
        let (rows, table, decoded) = b.hj.take_batch();
        // (A batch's table of rows read back or moved: one integer key that is a column of
        // them, read there while every one is an integer.)
        let ints = b.preints.take().filter(|p| p.len() == rows.len()).or_else(|| match &b.rkeys[..] {
            [Expr::Col(c, _)] if decoded.is_none() && self.rnorm.first().is_none_or(|n| *n == super::pipe::Norm::Int) => rows
                .iter()
                .map(|r| match r.get(*c) {
                    Some(Value::Int4(x)) => Some(*x as i64),
                    Some(Value::Int8(x)) => Some(*x),
                    Some(Value::Int2(x)) => Some(*x as i64),
                    _ => None,
                })
                .collect::<Option<Vec<i64>>>(),
            _ => None,
        });
        let mut by_key = Vec::with_capacity(if ints.is_some() { 0 } else { rows.len() });
        match b.prekeys.take().filter(|p| p.len() == rows.len()) {
            // (The keys are `ints`.)
            _ if ints.is_some() => {}
            Some(pre) => {
                for (i, k) in pre.into_iter().enumerate() {
                    if !k.iter().any(Value::is_null) {
                        by_key.push((normed(k, &self.rnorm), i));
                    }
                }
            }
            None => {
                for (i, r) in rows.iter().enumerate() {
                    // (A row no outer row of the batch can match: not in the table's map.)
                    if decoded.as_ref().is_some_and(|d| !d[i]) {
                        continue;
                    }
                    let k = eval_all(&b.rkeys, r, ctx)?;
                    if !k.iter().any(Value::is_null) {
                        by_key.push((normed(k, &self.rnorm), i));
                    }
                }
            }
        }
        let mut built = match ints {
            Some(ints) => super::pipe::Built::of_ints(rows, ints, table),
            None => super::pipe::Built::new(rows, by_key, table, false),
        };
        if let Some(p) = &b.places {
            built.narrowed(p.clone());
        } else if let Some(c) = &b.compact {
            built.compact(c);
        }
        self.matched = Self::matched_rows(self.kind, built.rows.len());
        self.table = Some(Arc::new(built));
        if let Some(instr) = ctx.instr.borrow().clone() {
            let s = b.hj.stats();
            instr.update(Arc::as_ptr(&self.right_plan) as usize, |x| x.hashjoin = Some(super::HashStats::accum(x.hashjoin, s)));
        }
        Ok(())
    }

    /// The next outer row of the batch running (ExecHashJoinOuterGetTuple), those of later
    /// batches put in their outer files on the way.
    fn next_outer(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let Some(b) = self.batching.as_mut().filter(|b| b.hj.batched()) else {
            return match self.first.take() {
                Some(r) => Ok(Some(r)),
                None => self.left.next(ctx),
            };
        };
        let fill_outer = matches!(self.kind, JoinKind::Left | JoinKind::Full | JoinKind::Anti);
        loop {
            let (row, hash, tlen, keys) = if b.hj.curbatch == 0 {
                let r = match self.first.take() {
                    Some(r) => r,
                    None => match self.left.next(ctx)? {
                        Some(r) => r,
                        None => {
                            if let Some(t) = self.outer_tuples.take()
                                && let Some(instr) = ctx.instr.borrow().clone()
                            {
                                t.record(&self.left_plan, &instr);
                            }
                            return Ok(None);
                        }
                    },
                };
                // (One key that is a column: hashed where it is, no vector made for it. Others
                // evaluated once, here: the probe takes them, `okeys`.)
                let (h, keys) = match &self.lkeys[..] {
                    [Expr::Col(c, _)] if *c < r.len() => {
                        if let Some(t) = &mut self.outer_tuples {
                            t.push(std::slice::from_ref(&r[*c]), &r, ctx);
                        }
                        if !fill_outer && r[*c].is_null() {
                            continue;
                        }
                        (super::pghash::combine(std::slice::from_ref(&r[*c]), &b.oktypes, Some(&b.cat)), None)
                    }
                    _ => {
                        let k = eval_all(&self.lkeys, &r, ctx)?;
                        if let Some(t) = &mut self.outer_tuples {
                            t.push(&k, &r, ctx);
                        }
                        if !fill_outer && k.iter().any(Value::is_null) {
                            continue;
                        }
                        (super::pghash::combine(&k, &b.oktypes, Some(&b.cat)), Some(k))
                    }
                };
                (r, h, None, keys)
            } else {
                let Some(rd) = b.outer.as_mut() else { return Ok(None) };
                // (Into the vector of the outer row the probe finished, `spare`.)
                let mut r = std::mem::take(&mut self.spare);
                match b.hj.read_into(rd, &mut r)? {
                    Some((h, len)) => {
                        // (Its keys' values after its columns, when it was saved with them.)
                        let keys = (self.store_keys == Some(true)).then(|| r.split_off(r.len() - self.lkeys.len()));
                        (r, h, Some(len as i64), keys)
                    }
                    None => return Ok(None),
                }
            };
            let batch = b.hj.batch_of(hash);
            // (A skew bucket's outer rows are batch 0's, whatever their batch.)
            if batch == b.hj.curbatch || b.hj.skew_bucket(hash).is_some() {
                self.okeys = keys;
                return Ok(Some(row));
            }
            ctx.check()?;
            // (The columns nothing reads go as NULLs, in the row itself.)
            let mut row = row;
            if let Some(c) = &b.ocols {
                for (v, &k) in row.iter_mut().zip(c.iter()) {
                    if !k && !matches!(v, Value::Null) {
                        *v = Value::Null;
                    }
                }
            }
            let tlen = match tlen {
                Some(l) => l,
                None => match b.olen.get(&row) {
                    Some(l) => l,
                    None => {
                        if b.otypes.is_empty() {
                            b.otypes = crate::sql::paths::analyzejoins::col_types(&self.left_plan);
                            b.okept = (0..row.len()).filter(|&i| b.ocols.as_ref().is_none_or(|c| c.get(i).copied().unwrap_or(false))).collect();
                        }
                        let l = super::workmem::minimal_tuple_len_cols(&row, &b.otypes, b.ocols.as_deref(), ctx);
                        b.olen.learn(&row, &b.okept, l);
                        l
                    }
                },
            };
            // (Saved with its keys' values when some key isn't a column: ExecHashJoinSaveTuple
            // saves the hash value, and nothing evaluates the keys again.)
            let store = *self.store_keys.get_or_insert_with(|| self.lkeys.iter().any(|e| !matches!(e, Expr::Col(..))));
            if store && let Some(k) = keys {
                row.extend(k);
            }
            b.hj.save_outer(batch, hash, &row, tlen, ctx)?;
        }
    }

    /// The batch's outer rows are done: the next batch with work loaded (ExecHashJoinNewBatch),
    /// false when none is left.
    fn next_batch(&mut self, ctx: &ExecCtx) -> Result<bool> {
        let Some(b) = self.batching.as_mut().filter(|b| b.hj.batched()) else { return Ok(false) };
        let fill_outer = matches!(self.kind, JoinKind::Left | JoinKind::Full | JoinKind::Anti);
        let fill_inner = matches!(self.kind, JoinKind::Right | JoinKind::Full);
        b.outer = None;
        // (The batch's rows go before the next one's come.)
        self.table = Some(Arc::new(super::pipe::Built::new(Vec::new(), Vec::new(), super::pghash::JoinTable::flat(1, std::iter::empty()), false)));
        let Some(outer) = b.hj.new_batch(fill_outer, fill_inner, ctx)? else { return Ok(false) };
        b.outer = outer;
        self.cur = None;
        self.unmatched_right = None;
        self.load_batch(ctx)?;
        Ok(true)
    }

    /// No inner row at all (ExecHashJoin's totalTuples == 0).
    fn inner_empty(&self) -> bool {
        match &self.batching {
            Some(b) => b.hj.total_tuples == 0,
            None => self.table.as_ref().is_some_and(|t| t.rows.is_empty()),
        }
    }
}

impl HashJoinNode {
    /// This join's probe as a stage a parallel scan's workers run (`pipe`), when it can
    /// be one: a hash join (not a merge join's, not one returning unmatched inner rows)
    /// whose outer keys and condition compile to kernels. Builds the table.
    fn probe_stage(&mut self, ctx: &ExecCtx) -> Result<Option<Arc<super::pipe::Stage>>> {
        use super::kernel::compile;
        if self.merge
            || !matches!(
                self.kind,
                JoinKind::Inner | JoinKind::Left | JoinKind::Semi | JoinKind::Anti | JoinKind::Right | JoinKind::Full
            )
            || ctx.instrumented()
        {
            return Ok(None);
        }
        let Some(keys) = self
            .lkeys
            .iter()
            .zip(&self.lnorm)
            .map(|(e, n)| compile(e).map(|k| (k, *n)))
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(None);
        };
        // (A condition without a kernel: the rows with candidates are checked here.)
        let (cond, defer) = match &self.cond {
            Some(c) => match compile(c) {
                Some(k) => (Some(k), false),
                None => (None, true),
            },
            None => (None, false),
        };
        // (Unmatched inner rows need every outer row's matches seen.)
        if defer && matches!(self.kind, JoinKind::Right | JoinKind::Full) {
            return Ok(None);
        }
        self.build(ctx)?;
        // (A table in batches is probed here, a batch at a time.)
        if self.batching.as_ref().is_some_and(|b| b.hj.batched()) {
            return Ok(None);
        }
        let built = self.table.clone().unwrap();
        // (An empty table that leaves the outer side unread: `step` returns at once.)
        if built.rows.is_empty() && matches!(self.kind, JoinKind::Inner | JoinKind::Semi | JoinKind::Right) {
            return Ok(None);
        }
        let matched = matches!(self.kind, JoinKind::Right | JoinKind::Full).then(|| {
            (0..built.rows.len()).map(|_| std::sync::atomic::AtomicBool::new(false)).collect::<Arc<[_]>>()
        });
        self.shared_matched = matched.clone();
        Ok(Some(Arc::new(super::pipe::Stage::Hash(super::pipe::Probe {
            whole: self.whole_probe,
            built,
            keys,
            cond,
            defer,
            kind: self.kind,
            nright: self.nright,
            keep: self.keep.clone(),
            matched,
        }))))
    }

    /// `step`'s start: a merge right or full join's rows (all its steps); the outer side's first
    /// row, the probes' stage and the build; an empty table's end; the outer side's restriction.
    /// Once it has run through (`ready`) none of it does anything again: the table is never
    /// dropped (a batch's is replaced), the probes' stage and the restriction are tried once,
    /// and whether the inner side is empty is known at the build (its rows, or the batches'
    /// `total_tuples`) and asked first at the first step. Break: what `step` returns.
    #[cold]
    #[inline(never)]
    fn start(&mut self, ctx: &ExecCtx) -> Result<std::ops::ControlFlow<Option<super::pipe::Item>>> {
        use super::pipe::Item;
        use std::ops::ControlFlow::{Break, Continue};
        if self.merge && matches!(self.kind, JoinKind::Right | JoinKind::Full) {
            if self.unmatched_right.is_none() {
                let rows = self.merge_outer(ctx)?;
                self.merged = rows.into_iter();
                self.unmatched_right = Some(Vec::new().into_iter());
            }
            return Ok(Break(self.merged.next().map(|r| Item::Row(r, self.level))));
        }
        // ExecMergeJoin reads the outer side first: without rows, the inner side never
        // runs.
        if self.merge && self.table.is_none() {
            if !ctx.instrumented() {
                self.msim = None;
            }
            let Some(l) = self.left.next(ctx)? else {
                return Ok(Break(None));
            };
            self.first = Some(l);
        }
        // ExecHashJoin's first outer row before the build (`build_waits`); otherwise only
        // the build's failure asks whether the outer side has a row.
        let outer_first = self.table.is_none() && self.reads_outer_first();
        if outer_first && self.first.is_none() && self.build_waits(ctx) {
            match self.left.next(ctx)? {
                None => return Ok(Break(None)),
                Some(l) => self.first = Some(l),
            }
        }
        // (Its probes in the workers of a parallel scan below, when it has one.)
        if !self.tried && self.table.is_none() {
            self.tried = true;
            let p = match self.probe_stage(ctx) {
                Err(e) if outer_first && self.first.is_none() && !self.parallel_aware(ctx) => return self.outer_empty_or(e, ctx).map(Break),
                p => p?,
            };
            // (The stage built the table. An empty one that needs no NULL-extended outer row
            // ends the join below, before its outer side is read: its parallel scan isn't
            // started, and so not begun, as ExecHashJoin begins the probe side after the
            // build: `exec/scan.rs`'s `Phase`.)
            let ended = !self.merge && matches!(self.kind, JoinKind::Inner | JoinKind::Semi | JoinKind::Right) && self.inner_empty();
            if let Some(p) = p
                && !ended
                && let Some(l) = self.left.pipeline(vec![p], None, ctx)?
            {
                self.level = l + 1;
            }
        }
        match self.build(ctx) {
            Err(e) if outer_first && self.first.is_none() && !self.parallel_aware(ctx) => return self.outer_empty_or(e, ctx).map(Break),
            r => r?,
        }
        // An empty hash table: no outer row can match, and one that needs no NULL-extended
        // output isn't read (ExecHashJoin's totalTuples == 0).
        if !self.merge
            && self.cur.is_none()
            && self.unmatched_right.is_none()
            && matches!(self.kind, JoinKind::Inner | JoinKind::Semi | JoinKind::Right)
            && self.inner_empty()
        {
            return Ok(Break(None));
        }
        // An inner or semi join on one oid column: the outer side may leave out the rows of
        // keys the inner side lacks (a catalog scan reads the others through its hash).
        if !self.restricted {
            self.restricted = true;
            if !self.merge
                && matches!(self.kind, JoinKind::Inner | JoinKind::Semi)
                && self.level == super::pipe::ALL
                && !self.batching.as_ref().is_some_and(|b| b.hj.batched())
                && let [Expr::Col(k, _)] = &self.lkeys[..]
                && let [rkey] = &self.rkeys[..]
                && let Some(t) = &self.table
                && t.rows.len() <= RESTRICT_KEYS
            {
                let mut keys = Vec::with_capacity(t.rows.len());
                let mut oids = true;
                for j in 0..t.rows.len() {
                    match eval(rkey, &t.inner(j).to_row(), ctx)? {
                        Value::Oid(o) => keys.push(o),
                        Value::Null => {}
                        _ => oids = false,
                    }
                }
                if oids {
                    let k = *k;
                    self.left.restrict_keys(k, &keys, ctx)?;
                }
            }
        }
        // Preserve the outer buffer for batch file reads and leave merge
        // joins, join filters and unmatched rows on their ordinary paths.
        self.take_last = !self.none && !self.merge && self.kind == JoinKind::Inner
            && self.cond.is_none() && matches!(&*self.left_plan, Plan::Join { .. })
            && !self.batching.as_ref().is_some_and(|b| b.hj.batched());
        self.ready = true;
        Ok(Continue(()))
    }

    /// The next row (with its level) or part.
    fn step(&mut self, ctx: &ExecCtx) -> Result<Option<super::pipe::Item>> {
        use super::pipe::Item;
        // (Its start until that has run through, then one test a step: asking it at every step
        // was 1.2% of agent 361's chain of twelve joins' count.)
        if !self.ready
            && let std::ops::ControlFlow::Break(out) = self.start(ctx)?
        {
            return Ok(out);
        }
        let level = self.level;
        loop {
            if let Some(it) = self.unmatched_right.as_mut() {
                let t = self.table.as_ref().unwrap();
                for j in it.by_ref() {
                    if !self.matched[j] {
                        let mut out = vec![Value::Null; self.nleft];
                        out.extend(t.inner(j).to_row());
                        return Ok(Some(Item::Row(out, level)));
                    }
                }
                if self.next_batch(ctx)? {
                    continue;
                }
                return Ok(None);
            }
            if self.cur.is_none() {
                if self.probe_ended {
                    return Ok(None);
                }
                if self.msim.is_some() && self.table.is_none() {
                    self.msim = None;
                }
                let batched = self.batching.as_ref().is_some_and(|b| b.hj.batched());
                let next = match self.first.take() {
                    first if batched => {
                        self.first = first;
                        self.next_outer(ctx)?
                    }
                    Some(r) => Some(r),
                    None if level != super::pipe::ALL => match self.left.next_item(ctx)? {
                        None => None,
                        Some(Item::Part(p)) => return Ok(Some(Item::Part(p))),
                        // (Joined in the workers already.)
                        Some(Item::Row(r, l)) if l >= level => return Ok(Some(Item::Row(r, l))),
                        Some(Item::Row(r, _)) => Some(r),
                    },
                    None => self.left.next(ctx)?,
                };
                match next {
                    Some(l) => {
                        if l.len() != self.nleft {
                            return Err(misfit(l.len(), self.nleft));
                        }
                        ctx.check()?;
                        // (The probe's key in one vector for all rows: the values `next_outer`
                        // evaluated (`okeys`), else evaluated here, once.)
                        let mut k = std::mem::take(&mut self.kbuf);
                        k.clear();
                        match self.okeys.take() {
                            Some(raw) => k.extend(raw.into_iter().zip(&self.lnorm).map(|(v, n)| super::pipe::norm(v, *n))),
                            None if self.rare && !batched && self.outer_tuples.is_some() => {
                                let raw = eval_all(&self.lkeys, &l, ctx)?;
                                if let Some(t) = &mut self.outer_tuples {
                                    t.push(&raw, &l, ctx);
                                }
                                k.extend(raw.into_iter().zip(&self.lnorm).map(|(v, n)| super::pipe::norm(v, *n)));
                            }
                            None => {
                                for (e, n) in self.lkeys.iter().zip(&self.lnorm) {
                                    k.push(super::pipe::norm(eval(e, &l, ctx)?, *n));
                                }
                            }
                        }
                        // (EXPLAIN ANALYZE's per-row work, a merge join's walk (the outer rows'
                        // tuples are pushed above, or by `next_outer` when batched): one test a
                        // row otherwise.)
                        if self.rare && self.msim.is_some() {
                            self.merge_reads(Some(&k), Some(&l[..]), ctx)?;
                        }
                        if self.merge
                            && matches!(self.kind, JoinKind::Inner | JoinKind::Semi)
                            && self.merge_passed(&k, ctx)?
                        {
                            self.kbuf = k;
                            self.probe_ended = true;
                            return Ok(None);
                        }
                        let span = self.table.as_ref().unwrap().lookup(&k);
                        self.kbuf = k;
                        self.cur = Some((l, span, 0, false));
                    }
                    None => {
                        self.end_outer_tuples(ctx);
                        if matches!(self.kind, JoinKind::Right | JoinKind::Full) {
                            // (The rows the workers matched, with the ones matched here.)
                            if let Some(m) = self.shared_matched.take() {
                                for (a, b) in self.matched.iter_mut().zip(m.iter()) {
                                    *a |= b.load(std::sync::atomic::Ordering::Relaxed);
                                }
                            }
                            // ExecScanHashTableForUnmatched: bucket by bucket (a merge
                            // join: in the inner side's order).
                            let t = self.table.as_ref().unwrap();
                            let order: Vec<usize> = if self.merge {
                                (0..t.rows.len()).collect()
                            } else {
                                t.table.scan().collect()
                            };
                            self.unmatched_right = Some(order.into_iter());
                            continue;
                        }
                        if self.next_batch(ctx)? {
                            continue;
                        }
                        self.merge_reads(None, None, ctx)?;
                        return Ok(None);
                    }
                }
            }
            let (l, span, i, matched) = self.cur.as_mut().unwrap();
            let t = self.table.as_ref().unwrap();
            // (Read once: the loop writes `self.matched`, so a field read in it is read again for
            // each candidate.)
            let none = self.none;
            // (Only a right or full join reads which inner rows matched, for its NULL-extended
            // ones: a store a candidate otherwise, 0.8% of agent 361's chain of twelve joins.)
            let track = matches!(self.kind, JoinKind::Right | JoinKind::Full);
            // (A hash join's outer keys that run something: evaluated for each candidate, as
            // ExecScanHashBucket evaluates the hash clauses, `rerun`.)
            let rerun = !self.merge && !self.rerun.is_empty();
            while *i < span.1 {
                let j = t.cand(*span, *i);
                *i += 1;
                if rerun {
                    for &x in self.rerun.iter() {
                        eval(&self.lkeys[x], l, ctx)?;
                    }
                }
                if self.take_last && *i == span.1 {
                    let Some((mut outer, ..)) = self.cur.take() else { unreachable!() };
                    let r = t.inner(j);
                    // Avoid doubling a wide outer row just to append a few columns.
                    outer.reserve_exact(r.width());
                    return Ok(Some(Item::Row(super::pipe::joined_from(outer, r, self.keep.as_deref()), level)));
                }
                // (Nothing above reads the joined row: one of no columns, `reads_none`.)
                debug_assert_eq!(t.inner(j).width(), self.nright, "a hash join's inner row: {:?}", self.right_plan);
                let combined = match none {
                    true => Vec::new(),
                    false => super::pipe::joined(l, t.inner(j), self.keep.as_deref(), 0),
                };
                if let Some(c) = &self.cond
                    && !eval_bool(c, &combined, ctx)?
                {
                    // (ExecHashJoin / ExecMergeJoin: InstrCountFiltered1.)
                    if self.filter_key != 0 && !(*matched && self.single) {
                        ctx.filtered(self.filter_key);
                    }
                    continue;
                }
                *matched = true;
                if track {
                    self.matched[j] = true;
                }
                if let Some(r) = self.msim.as_mut().and_then(|m| m.run.as_mut()) {
                    let (keep, cond) = (self.keep.as_deref(), self.cond.as_ref());
                    r.joined(&mut |j| cond.map_or(Ok(true), |c| eval_bool(c, &super::pipe::joined(&l[..], t.inner(j), keep, 0), ctx)), ctx)?;
                }
                match self.kind {
                    JoinKind::Semi => {
                        let Some((l, ..)) = self.cur.take() else { unreachable!() };
                        return Ok(Some(Item::Row(l, level)));
                    }
                    JoinKind::Anti => {
                        self.cur = None;
                        break;
                    }
                    _ => return Ok(Some(Item::Row(combined, level))),
                }
            }
            let Some((l, _, _, matched)) = self.cur.take() else {
                continue;
            };
            // (A merge join's walk under EXPLAIN ANALYZE passes the pairs its filter left.)
            if self.cond.is_some()
                && let Some(r) = self.msim.as_mut().and_then(|m| m.run.as_mut())
                && let (Some(t), Some(c)) = (self.table.as_ref(), self.cond.as_ref())
            {
                let keep = self.keep.as_deref();
                r.rest(&mut |j| eval_bool(c, &super::pipe::joined(&l[..], t.inner(j), keep, 0), ctx), ctx)?;
            }
            if !matched {
                match self.kind {
                    JoinKind::Left | JoinKind::Full => {
                        let mut out = l;
                        out.extend(std::iter::repeat_n(Value::Null, self.nright));
                        return Ok(Some(Item::Row(out, level)));
                    }
                    JoinKind::Anti => return Ok(Some(Item::Row(l, level))),
                    _ => {}
                }
            }
            if self.batching.as_ref().is_some_and(|b| b.outer.is_some()) {
                self.spare = l;
            }
        }
    }
}

impl Node for HashJoinNode {
    /// A fully consumed hash join reads every probe once the build succeeds.
    /// Leave early outer reads and merge joins on the demand-driven path.
    fn read_whole_for(&mut self, agg: Option<&super::agg::AggNode>, ctx: &ExecCtx) {
        if self.merge || self.kind != JoinKind::Inner || ctx.instrumented() || self.build_waits(ctx) {
            return;
        }
        if matches!(&*self.left_plan, Plan::Scan(s) if matches!(s.access, crate::sql::plan::Access::Index { only: true, .. })) {
            self.whole_probe = self.cond.is_none() && self.lkeys.iter().all(|e| matches!(e, Expr::Col(..)))
                && agg.is_some_and(super::agg::AggNode::counts_columns);
        } else if matches!(&*self.left_plan, Plan::Join { .. }) {
            fn exact(e: &Expr) -> bool {
                use super::kernel::{compile, StoredCmps};
                match e {
                    Expr::Or(args) => args.iter().all(exact),
                    _ => compile(e).as_ref().and_then(StoredCmps::of).is_some_and(|c| c.exact()),
                }
            }
            let agg = agg.filter(|_| self.cond.as_ref().is_none_or(exact) && self.lkeys.iter().all(|e| matches!(e, Expr::Col(..))));
            self.left.read_whole_for(agg, ctx);
        }
    }

    /// A merge join's rows come in its outer side's order (the engine reads the outer side
    /// a row at a time and looks its matches up among the inner rows): an inner, left, semi
    /// or anti join run in one batch, before its first row.
    fn key_order(&self) -> Option<Vec<(usize, bool, bool)>> {
        if !self.merge
            || self.batching.is_some()
            || self.level != super::pipe::ALL
            || self.cur.is_some()
            || !matches!(self.kind, JoinKind::Inner | JoinKind::Left | JoinKind::Semi | JoinKind::Anti)
        {
            return None;
        }
        self.left.key_order()
    }

    /// An inner merge join's key columns are equal on its two sides in every row.
    fn equal_cols(&self) -> Vec<(usize, usize)> {
        if !self.merge || self.kind != JoinKind::Inner {
            return Vec::new();
        }
        self.lkeys
            .iter()
            .zip(&self.rkeys)
            .filter_map(|(l, r)| match (l, r) {
                (Expr::Col(i, _), Expr::Col(j, _)) => Some((*i, self.nleft + *j)),
                _ => None,
            })
            .collect()
    }

    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        match self.step(ctx)? {
            None => Ok(None),
            Some(super::pipe::Item::Row(r, _)) => Ok(Some(r)),
            Some(super::pipe::Item::Part(_)) => Err(crate::error::internal("parts from a join")),
        }
    }

    /// count(*) over the join: its rows counted as `step` makes them, so every join qual and
    /// filter is applied for each candidate pair, an outer join's unmatched rows counted, and its
    /// batches, scans and counters as for its rows; none of them is handed up through the nodes
    /// above (`AggNode::run`: a chain of twelve joins' count spent 41% of its instructions on its
    /// rows, the projection over them 7%). Not under EXPLAIN ANALYZE (each node's rows counted
    /// there), nor once it has started.
    fn count_rest(&mut self, ctx: &ExecCtx) -> Result<Option<u64>> {
        if ctx.instrumented() || self.tried || self.table.is_some() || self.cur.is_some() || self.first.is_some() {
            return Ok(None);
        }
        self.none = reads_none(self.keep.as_deref());
        let mut n = 0u64;
        while let Some(it) = self.step(ctx)? {
            match it {
                super::pipe::Item::Row(..) => n += 1,
                super::pipe::Item::Part(_) => return Err(crate::error::internal("parts from a join")),
            }
        }
        Ok(Some(n))
    }

    fn next_item(&mut self, ctx: &ExecCtx) -> Result<Option<super::pipe::Item>> {
        self.step(ctx)
    }

    fn pipeline(
        &mut self,
        above: Vec<Arc<super::pipe::Stage>>,
        spec: Option<Arc<super::partial::Spec>>,
        ctx: &ExecCtx,
    ) -> Result<Option<u8>> {
        // (A build that waits for the outer side's first row runs in `step`.)
        if self.tried || self.table.is_some() || self.build_waits(ctx) {
            return Ok(None);
        }
        let with_spec = spec.is_some();
        let stage = match self.probe_stage(ctx) {
            // As in start(), ExecHashJoin may read an outer row first.
            // If there is none, the build never ran. Remember the end
            // so the serial fallback cannot try the failed build again.
            Err(e) if self.reads_outer_first() && self.first.is_none() && !self.parallel_aware(ctx) => {
                self.outer_empty_or(e, ctx)?;
                self.tried = true;
                self.ready = true;
                self.probe_ended = true;
                return Ok(None);
            }
            stage => stage?,
        };
        let Some(p) = stage else {
            self.tried = !with_spec;
            return Ok(None);
        };
        let mut stages = vec![p];
        stages.extend(above);
        match self.left.pipeline(stages, spec, ctx)? {
            Some(l) => {
                self.tried = true;
                self.level = l + 1;
                Ok(Some(l + 1))
            }
            None => {
                // (Without the aggregation it may still start on its own.)
                self.tried = !with_spec;
                Ok(None)
            }
        }
    }
}

/// The right (probing) side's columns a Hash Right Semi / Anti Join reads: its keys' and
/// its condition's (over the left row then the right one). None: all.
fn semi_right_need(nleft: usize, rkeys: &[Expr], cond: Option<&Expr>) -> Option<Vec<bool>> {
    let mut out = super::need::of(rkeys)?;
    if let Some(c) = cond {
        let mut m = Vec::new();
        if !super::need::mark(c, &mut m) {
            return None;
        }
        for i in (nleft..m.len()).filter(|&i| m[i]) {
            if out.len() <= i - nleft {
                out.resize(i - nleft + 1, false);
            }
            out[i - nleft] = true;
        }
    }
    Some(out)
}

/// Hash Right Semi / Right Anti Join: the left rows hashed, the right rows probing. A
/// semi join puts a left row out at its first match, as the probes find it; an anti join
/// puts out the left rows nothing matched once the probes are done, bucket by bucket.
struct RightSemiNode {
    left: Arc<Plan>,
    right: Arc<Plan>,
    /// The columns of each side's rows the join reads, or returns (the left side's): the
    /// Hash's tuple and the outer side's batch files hold these (the plan's target lists).
    /// None: all.
    lneed: Option<Vec<bool>>,
    rneed: Option<Vec<bool>>,
    /// The left columns the join returns (None: all): the Hash's tuple has them first.
    lup: Option<Vec<bool>>,
    lkeys: Vec<Expr>,
    rkeys: Vec<Expr>,
    cond: Option<Expr>,
    out: Option<std::vec::IntoIter<Row>>,
    anti: bool,
    nbuckets: Option<u32>,
    /// The planner's estimate of the hashed (left) side: PostgreSQL's table, in batches
    /// past hash_mem (`hashjoin`).
    est: Option<(f64, u32)>,
    /// The join's plan: EXPLAIN ANALYZE's "Rows Removed by Join Filter" is counted under it.
    key: usize,
}

impl RightSemiNode {
    /// The join as ExecHashJoin runs it with PostgreSQL's table: the left rows hashed into
    /// batches, the right rows probing batch 0 as they come and the later batches from
    /// their files; a semi join's left row out at its first match, an anti join's
    /// unmatched ones after each batch, bucket by bucket.
    fn run_batched(&self, est: (f64, u32), ctx: &ExecCtx) -> Result<Vec<Row>> {
        let (lnorm, rnorm) = super::pipe::norms(&self.lkeys, &self.rkeys);
        let ltypes = crate::sql::paths::analyzejoins::col_types(&self.left);
        let (lk, rk) = (key_types(&self.lkeys), key_types(&self.rkeys));
        let cat = ctx.catalog();
        let useskew = skew_column(&self.rkeys).is_some_and(|c| crate::sql::explain::pwagg::origin(&self.right, c).is_some());
        let mut hj = super::hashjoin::HashTable::new(est.0, est.1, useskew, ctx);
        if useskew && hj.wants_skew() {
            hj.build_skew(&skew_mcvs(&self.right, &self.rkeys, ctx));
        }
        // (The Hash's tuple: the columns returned, then the others the join reads, its keys.)
        let order: Vec<usize> = {
            let has = |m: &Option<Vec<bool>>, c: usize| m.as_ref().is_none_or(|m| m.get(c).copied().unwrap_or(false));
            let n = ltypes.len();
            (0..n)
                .filter(|&c| has(&self.lneed, c) && has(&self.lup, c))
                .chain((0..n).filter(|&c| has(&self.lneed, c) && !has(&self.lup, c)))
                .collect()
        };
        ctx.statement(|| {
            let mut node = open_need(&self.left, self.lneed.clone(), ctx)?;
            while let Some(r) = node.next(ctx)? {
                let k = eval_all(&self.lkeys, &r, ctx)?;
                if !self.anti && k.iter().any(Value::is_null) {
                    continue;
                }
                let h = super::pghash::combine(&k, &lk, Some(&cat));
                let tlen = super::workmem::minimal_tuple_len_order(&r, &ltypes, &order, ctx);
                hj.build_insert(r, h, tlen, ctx)?;
            }
            Ok(())
        })?;
        hj.finish_build();
        let mut out = Vec::new();
        if hj.total_tuples == 0 {
            return Ok(out);
        }
        let mut right = open_need(&self.right, self.rneed.clone(), ctx)?;
        let mut rtypes = Vec::new();
        let mut probe: Option<super::hashjoin::BatchReader> = None;
        loop {
            let (rows, table, decoded) = hj.take_batch();
            let mut by_key = Vec::with_capacity(rows.len());
            for (i, r) in rows.iter().enumerate() {
                if decoded.as_ref().is_some_and(|d| !d[i]) {
                    continue;
                }
                let k = eval_all(&self.lkeys, r, ctx)?;
                if !k.iter().any(Value::is_null) {
                    by_key.push((normed(k, &lnorm), i));
                }
            }
            let built = super::pipe::Built::new(rows, by_key, table, false);
            // With a single batch the probes need no partition hash. Every
            // left row in a matching range goes out together, in chain order.
            if !self.anti && !hj.batched() && self.cond.is_none()
                && let [Expr::Col(col, _)] = self.rkeys.as_slice()
                && matches!(rnorm.as_slice(), [super::pipe::Norm::Int])
                && built.int_span(0).is_some()
                && let Some(matches) = right.semi_matches(*col, &built, ctx)?
            {
                for span in matches {
                    ctx.check()?;
                    for i in 0..span.1 {
                        out.push(built.rows[built.cand(span, i)].clone());
                    }
                }
                return Ok(out);
            }
            if let Some(instr) = ctx.instr.borrow().clone() {
                let s = hj.stats();
                instr.update(Arc::as_ptr(&self.left) as usize, |x| x.hashjoin = Some(super::HashStats::accum(x.hashjoin, s)));
            }
            let mut emitted = vec![false; built.rows.len()];
            loop {
                let (r, h) = if hj.curbatch == 0 {
                    let Some(r) = right.next(ctx)? else { break };
                    let k = eval_all(&self.rkeys, &r, ctx)?;
                    if k.iter().any(Value::is_null) {
                        continue;
                    }
                    (r, super::pghash::combine(&k, &rk, Some(&cat)))
                } else {
                    let Some(rd) = probe.as_mut() else { break };
                    match hj.read(rd)? {
                        Some((h, _, r)) => (r, h),
                        None => break,
                    }
                };
                ctx.check()?;
                let b = hj.batch_of(h);
                if b != hj.curbatch && hj.skew_bucket(h).is_none() {
                    if rtypes.is_empty() {
                        rtypes = crate::sql::paths::analyzejoins::col_types(&self.right);
                    }
                    let tlen = super::workmem::minimal_tuple_len_cols(&r, &rtypes, self.rneed.as_deref(), ctx);
                    hj.save_outer(b, h, &r, tlen, ctx)?;
                    continue;
                }
                self.probe(&built, &mut emitted, &r, &rnorm, &mut out, ctx)?;
            }
            if self.anti {
                for j in built.table.scan() {
                    if !emitted[j] {
                        out.push(built.rows[j].clone());
                    }
                }
            }
            drop(built);
            // ExecHashJoinNewBatch closes the previous outer file before loading another
            // inner batch, so its bytes no longer count against temp_file_limit.
            drop(probe.take());
            match hj.new_batch(false, self.anti, ctx)? {
                Some(p) => probe = p,
                None => return Ok(out),
            }
        }
    }

    /// A right row's matches among the hashed rows (`emitted`: matched already).
    fn probe(
        &self,
        built: &super::pipe::Built,
        emitted: &mut [bool],
        r: &[Value],
        rnorm: &[super::pipe::Norm],
        out: &mut Vec<Row>,
        ctx: &ExecCtx,
    ) -> Result<()> {
        let k = normed(eval_all(&self.rkeys, r, ctx)?, rnorm);
        let span = built.lookup(&k);
        for c in 0..span.1 {
            let j = built.cand(span, c);
            if emitted[j] {
                // (ExecHashJoin tries a right anti join's hashed row that matched before
                // again, a right semi join's not: under EXPLAIN ANALYZE its filter's
                // rejections of those pairs are counted with the others.)
                if self.anti
                    && ctx.instrumented()
                    && let Some(c) = &self.cond
                    && !eval_bool(c, &concat_rows(&built.rows[j], r), ctx)?
                {
                    ctx.filtered(self.key);
                }
                continue;
            }
            if let Some(c) = &self.cond
                && !eval_bool(c, &concat_rows(&built.rows[j], r), ctx)?
            {
                // (InstrCountFiltered1.)
                ctx.filtered(self.key);
                continue;
            }
            emitted[j] = true;
            if !self.anti {
                out.push(built.rows[j].clone());
            }
        }
        Ok(())
    }
    fn run(&self, ctx: &ExecCtx) -> Result<Vec<Row>> {
        if let Some(est) = self.est {
            return self.run_batched(est, ctx);
        }
        let rows = collect(&self.left, ctx, None)?;
        let (lnorm, rnorm) = super::pipe::norms(&self.lkeys, &self.rkeys);
        let built = build_hash(rows, &self.lkeys, &lnorm, self.nbuckets, self.anti, false, ctx)?;
        let mut emitted = vec![false; built.rows.len()];
        let mut out = Vec::new();
        let mut right = open_need(&self.right, self.rneed.clone(), ctx)?;
        while let Some(r) = right.next(ctx)? {
            ctx.check()?;
            self.probe(&built, &mut emitted, &r, &rnorm, &mut out, ctx)?;
        }
        if self.anti {
            for j in built.table.scan() {
                if !emitted[j] {
                    out.push(built.rows[j].clone());
                }
            }
        }
        Ok(out)
    }
}

impl Node for RightSemiNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.out.is_none() {
            self.out = Some(self.run(ctx)?.into_iter());
        }
        Ok(self.out.as_mut().and_then(Iterator::next))
    }
}

/// A CTE's rows, produced on demand and shared by its readers.
pub struct CteState {
    /// Rows not produced yet come from here; `None` once exhausted (or computed up front).
    node: Option<BoxNode>,
    /// The rows produced so far (the CTE's tuplestore: on disk past work_mem).
    store: super::tuplestore::Tuplestore,
    /// A data-modifying CTE not started yet.
    dml: Option<Arc<Plan>>,
    /// What it failed with: every reader's error past the rows it has given, not the end of them (a hash join asks its
    /// outer side again once its inner side has failed: `outer_empty_or`).
    failed: Option<crate::error::Error>,
}

impl CteState {
    /// The tuplestore of CTE `p`'s rows (ExecInitCteScan's leader makes it randomAccess,
    /// then sets its scan's flags, without EXEC_FLAG_BACKWARD, before a row is stored).
    fn store(p: &Plan, ctx: &ExecCtx) -> super::tuplestore::Tuplestore {
        super::tuplestore::Tuplestore::new(crate::sql::paths::analyzejoins::col_types(p), false, ctx)
    }

    pub(super) fn release(&mut self) {
        self.node.take();
    }

    /// Its next row, of those not stored yet.
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        // (Read on by a recheck, it is the statement's all the same.)
        if ctx.rechecks_now() {
            return ctx.as_statement(|| self.next(ctx));
        }
        let r = self.start(ctx).and_then(|()| self.node.as_mut().map_or(Ok(None), |n| n.next(ctx)));
        match &r {
            Ok(Some(_)) => {}
            Ok(None) => self.node = None,
            Err(e) => {
                self.failed = Some(e.clone());
                self.node = None;
            }
        }
        r
    }

    /// Start a data-modifying CTE's statement, if it hasn't been.
    fn start(&mut self, ctx: &ExecCtx) -> Result<()> {
        if let Some(p) = self.dml.take() {
            // (Not a member of an inheritance DML opening now.)
            let deferred = ctx.defer_after.replace(false);
            let capture = ctx.capture.replace(false);
            let node = open(&p, ctx);
            ctx.defer_after.set(deferred);
            ctx.capture.set(capture);
            self.node = Some(Box::new(Uncounted { input: node?, rechecks: None }));
        }
        Ok(())
    }
}

/// A CTE that reads rows outside it: those of where its WITH is. It runs as it is first read,
/// perhaps below a join that passes values in, or in a sub-select: under rows of theirs.
struct Framed {
    input: BoxNode,
    frames: Vec<Rc<Row>>,
}

impl Node for Framed {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        std::mem::swap(&mut self.frames, &mut *ctx.outer.borrow_mut());
        let r = self.input.next(ctx);
        std::mem::swap(&mut self.frames, &mut *ctx.outer.borrow_mut());
        r
    }
}

/// What a recheck reads as a sub-plan of its own (`ExecCtx::as_recheck_subplan`).
struct Reread {
    input: BoxNode,
}

impl Node for Reread {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        ctx.as_recheck_subplan(|| self.input.next(ctx))
    }
}

/// A data-modifying CTE's statement: its rows don't count toward the statement's tag.
struct Uncounted {
    input: BoxNode,
    /// What its rechecks keep (`ExecCtx::in_with`).
    rechecks: Option<Box<super::Run>>,
}

impl Node for Uncounted {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let processed = ctx.processed.get();
        let Uncounted { input, rechecks } = self;
        let r = ctx.in_with(rechecks, || input.next(ctx));
        ctx.processed.set(processed);
        r
    }
}

/// A statement with data-modifying CTEs: after its main query, those not run to their end
/// are (ExecPostprocessPlan).
struct WithNode {
    body: BoxNode,
    dml: Vec<Rc<RefCell<CteState>>>,
    /// It holds the statement's AFTER trigger events until its end.
    queues: bool,
}

impl WithNode {
    fn run(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(r) = self.body.next(ctx)? {
            return Ok(Some(r));
        }
        for st in std::mem::take(&mut self.dml).into_iter().rev() {
            let mut st = st.borrow_mut();
            while st.next(ctx)?.is_some() {
                ctx.check()?;
            }
        }
        Ok(None)
    }
}

impl Node for WithNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let r = self.run(ctx);
        if self.queues && !matches!(r, Ok(Some(_))) {
            self.queues = false;
            ctx.after_running.set(false);
            if let Err(e) = r.and_then(|_| super::dml::check_statement_rechecks(ctx)) {
                ctx.after_queue.borrow_mut().clear();
                return Err(e);
            }
            super::trigger::run_queue(ctx)?;
            return Ok(None);
        }
        r
    }

    fn end(&mut self, ctx: &ExecCtx, stmt: bool) -> Result<()> {
        self.body.end(ctx, stmt)
    }

    fn dml_table(&self) -> Option<Arc<crate::catalog::Table>> {
        self.body.dml_table()
    }

    fn captures(&self) -> bool {
        self.body.captures()
    }

    fn take_captured(&mut self) -> Vec<super::trigger::AfterRow> {
        self.body.take_captured()
    }

    fn add_captured(&mut self, rows: Vec<super::trigger::AfterRow>) {
        self.body.add_captured(rows)
    }
}

struct CteScanNode {
    state: Rc<RefCell<CteState>>,
    /// Its read pointer in the CTE's tuplestore.
    slot: usize,
    instr: Option<Rc<super::Instr>>,
    /// The CTE's id: its scans' Storage line is counted under `super::cte_key(id)`.
    id: usize,
}

impl Node for CteScanNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let mut st = self.state.borrow_mut();
        if let Some(r) = st.store.read(self.slot, ctx)? {
            return Ok(Some(r));
        }
        let next = st.next(ctx)?;
        if let Some(r) = &next {
            st.store.put(r.clone(), Some(self.slot), ctx)?;
        }
        Ok(next)
    }
}

impl Drop for CteScanNode {
    fn drop(&mut self) {
        let Ok(mut st) = self.state.try_borrow_mut() else { return };
        st.store.close_reader(self.slot);
        // (Every CTE Scan of it shows the store's figures as they are by now.)
        if let Some(instr) = &self.instr {
            let (disk, bytes) = st.store.stats();
            instr.update(super::cte_key(self.id), |s| {
                let (d0, b0) = s.material.unwrap_or_default();
                s.material = Some((d0 || disk, b0.max(bytes)));
            });
        }
    }
}

/// What makes equal values of the output columns of `plan` the same bytes: bpchar without
/// trailing spaces, a nondeterministic collation's, a type's own (`collation::for_type`). Empty
/// when every column's are.
fn output_norms(plan: &Plan, ctx: &ExecCtx) -> Vec<Option<super::agg::KeyNorm>> {
    use super::agg::KeyNorm;
    let types = crate::sql::paths::colls::run_types(plan, ctx);
    if !types.iter().any(|t| t.collatable() || t.own_order()) {
        return Vec::new();
    }
    let cat = ctx.catalog();
    let norms: Vec<_> = (types.iter().enumerate())
        .map(|(i, t)| {
            let c = match t.collatable() {
                true => super::agg::string_order(&cat, column_collation(plan, i, ctx).as_deref(), t),
                false => crate::types::collation::for_type(&cat, t),
            }
            .filter(|c| if matches!(t, crate::types::DataType::Bpchar(_)) { !c.exact() } else { !c.deterministic });
            match t {
                crate::types::DataType::Bpchar(_) => Some(KeyNorm::Bpchar(c)),
                _ => c.map(KeyNorm::Coll),
            }
        })
        .collect();
    if norms.iter().any(Option::is_some) { norms } else { Vec::new() }
}

/// WITH RECURSIVE: the base rows, then one iteration of the recursive term at a time over the
/// previous iteration's rows, until an iteration adds nothing.
struct RecursiveNode {
    id: usize,
    base: Option<BoxNode>,
    recursive: Arc<Plan>,
    all: bool,
    /// How the columns' equal values are made the same (`output_norms`); empty when they are.
    norms: Vec<Option<super::agg::KeyNorm>>,
    /// UNION (not ALL): rows already returned, as the columns' types compare them.
    seen: HashMap<Row, ()>,
    /// The next iteration's working table.
    working: Vec<Row>,
    /// The current iteration's recursive term, read a row at a time (so a LIMIT above stops
    /// even an iteration that never ends).
    produced: Option<BoxNode>,
    /// What conditions of the recursive term that no row changes answered in this iteration.
    gates: super::Gates,
    /// Under EXPLAIN ANALYZE: its two tuplestores as PostgreSQL's would hold them.
    acct: Option<Box<RecursiveAcct>>,
}

/// A Recursive Union's working and intermediate tables (nodeRecursiveunion.c), counted as
/// tuplestores (`workmem::StoreMem`): what EXPLAIN ANALYZE's "Storage" line shows.
struct RecursiveAcct {
    key: usize,
    instr: Rc<super::Instr>,
    types: Vec<crate::types::DataType>,
    /// The working table, then the intermediate one, and the t_lens of the rows each holds
    /// in memory.
    tables: [super::workmem::StoreMem; 2],
    held: [Vec<i64>; 2],
    /// The recursive term has started (the base rows are the first working table).
    started: bool,
}

impl RecursiveAcct {
    /// show_recursive_union_info: the bigger table's storage type, the two tables' bytes.
    fn record(&self) {
        let (wd, wb) = self.tables[0].stats();
        let (id, ib) = self.tables[1].stats();
        let disk = if wb > ib { wd } else { id };
        let bytes = (wb + ib) as u64;
        self.instr.update(self.key, |s| {
            let (d0, b0) = s.material.unwrap_or_default();
            s.material = Some((d0 || disk, b0.max(bytes)));
        });
    }
}

impl Drop for RecursiveNode {
    fn drop(&mut self) {
        if let Some(a) = &self.acct {
            a.record();
        }
    }
}

impl RecursiveNode {
    /// Keep a new row (UNION drops duplicates); it joins the next working table.
    fn keep(&mut self, r: Row, ctx: &ExecCtx) -> Option<Row> {
        if !self.all {
            if !self.norms.is_empty() {
                if self.seen.insert(super::agg::group_key(&r, &self.norms), ()).is_some() {
                    return None;
                }
            } else {
                if self.seen.contains_key(&r) {
                    return None;
                }
                self.seen.insert(r.clone(), ());
            }
        }
        if let Some(a) = self.acct.as_deref_mut() {
            let t = usize::from(a.started);
            let tlen = super::workmem::minimal_tuple_len(&r, &a.types, ctx);
            if a.tables[t].disk.is_none() {
                a.held[t].push(tlen);
            }
            if a.tables[t].put(tlen) {
                for l in a.held[t].drain(..) {
                    a.tables[t].dumped(l);
                }
            }
        }
        self.working.push(r.clone());
        Some(r)
    }
}

impl Node for RecursiveNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        loop {
            if let Some(base) = self.base.as_mut() {
                match base.next(ctx)? {
                    Some(r) => match self.keep(r, ctx) {
                        Some(r) => return Ok(Some(r)),
                        None => continue,
                    },
                    None => self.base = None,
                }
                continue;
            }
            if let Some(p) = self.produced.as_mut() {
                match ctx.again(|| ctx.with_gates(&mut self.gates, || p.next(ctx)))? {
                    Some(r) => match self.keep(r, ctx) {
                        Some(r) => return Ok(Some(r)),
                        None => continue,
                    },
                    None => self.produced = None,
                }
            }
            if self.working.is_empty() {
                ctx.work.borrow_mut().remove(&self.id);
                return Ok(None);
            }
            ctx.txn.borrow().check_cancel()?;
            if let Some(d) = ctx.deadline
                && std::time::Instant::now() > d
            {
                return Err(Error::new(
                    code::QUERY_CANCELED,
                    "canceling statement due to statement timeout",
                ));
            }
            // (The intermediate table becomes the working one; the old working table,
            // cleared, the next intermediate.)
            if let Some(a) = self.acct.as_deref_mut() {
                if a.started {
                    a.tables[0].clear();
                    a.held[0].clear();
                    a.tables.swap(0, 1);
                    a.held.swap(0, 1);
                }
                a.started = true;
            }
            ctx.work
                .borrow_mut()
                .insert(self.id, Rc::new(std::mem::take(&mut self.working)));
            self.gates.clear();
            self.produced = Some(ctx.again(|| ctx.with_gates(&mut self.gates, || open(&self.recursive, ctx)))?);
        }
    }
}

/// Runs its input inside a frame (`Plan::Context`).
struct ContextNode {
    input: BoxNode,
    frame: crate::error::Frame,
    /// The snapshot of a volatile function's statement.
    snap: Option<Rc<crate::txn::Snap>>,
    /// What the call's statement keeps, no other call's nor the calling statement's.
    run: Option<Box<super::Run>>,
    /// Postgres's stack its call holds while it runs (`sql_fn_frame`).
    pg_frame: usize,
    /// auto_explain's nested statement, logged when its rows are done.
    explain: Option<Box<NestedExplain>>,
    definer: Option<u32>,
    /// The statement runs to its end once its first row is asked for, its rows of these types kept: one that
    /// writes (init_execution_state's lazyEval is a SELECT's only), and any of a SETOF one in FROM
    /// (ExecMakeTableFunctionResult's tuplestore).
    whole: Option<Vec<crate::types::DataType>>,
    /// Its rows not given yet, once it ran.
    rest: Option<Rest>,
    /// What it failed with as it ran to its end: what it gives whenever it is asked again.
    failed: Option<crate::error::Error>,
}

enum Rest {
    Mem(std::vec::IntoIter<Row>),
    /// (Past work_mem.)
    Disk(Box<super::tuplestore::Tuplestore>, usize),
}

struct NestedExplain {
    run: crate::ext::auto_explain::Run,
    instr: Option<Rc<super::Instr>>,
    plan: Arc<Plan>,
    params: Vec<Option<String>>,
    query: Arc<str>,
    /// A scalar call's (its plan's LIMIT 1 is the call's, not the statement's).
    scalar: bool,
    started: std::time::Instant,
}

impl NestedExplain {
    fn log(self, ctx: &ExecCtx) {
        let secs = self.started.elapsed().as_secs_f64();
        if self.run.message(secs * 1000.0, "", "", &[]).is_none() {
            return;
        }
        let plan = crate::plpgsql::statement_plan(&self.plan, self.scalar);
        let text = crate::sql::explain::explain(plan, 0, &self.run.opts, ctx, &[], self.instr.as_deref(), 0.0, secs);
        if let Some(m) = self.run.message(secs * 1000.0, &text, &self.query, &self.params) {
            crate::ext::auto_explain::emit_nested(ctx, self.run.level, &m);
        }
    }
}

/// Postgres's stack a SQL function's call holds while its statement runs: fmgr_sql's, and
/// in FROM also the function scan's above it.
fn sql_fn_frame(scan: bool) -> usize {
    crate::stack::PG_SQL_FN_FRAME + if scan { crate::stack::PG_FUNCSCAN_FRAME } else { 0 }
}

/// A function's statement whose planning failed: the function's error once its first row is asked for, when it is called. (A
/// join that never reads it, a LIMIT 0, has none.)
struct FailedNode(crate::error::Error);

impl Node for FailedNode {
    fn next(&mut self, _: &ExecCtx) -> Result<Option<Row>> {
        Err(self.0.clone())
    }
}

impl Node for ContextNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        if let Some(types) = self.whole.take() {
            let ran = self.to_end(types, ctx);
            self.failed = ran.as_ref().err().cloned();
            self.rest = Some(ran?);
        }
        match &mut self.rest {
            None => self.step(ctx),
            Some(Rest::Mem(rows)) => Ok(rows.next()),
            Some(Rest::Disk(store, slot)) => store.read(*slot, ctx),
        }
    }
}

impl ContextNode {
    /// All the rows of the function's statement, of `types`.
    fn to_end(&mut self, types: Vec<crate::types::DataType>, ctx: &ExecCtx) -> Result<Rest> {
        let mut store = super::tuplestore::Tuplestore::new(types, false, ctx);
        while let Some(r) = self.step(ctx)? {
            store.put(r, None, ctx)?;
        }
        Ok(match store.take_rows() {
            Some(rows) => Rest::Mem(rows.into_iter()),
            None => {
                let slot = store.reader();
                Rest::Disk(Box::new(store), slot)
            }
        })
    }

    /// The next row of the function's statement, run as the function.
    fn step(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let _as_owner = crate::plpgsql::DefinerGuard::of(ctx, self.definer);
        let input = &mut self.input;
        let frame = &self.frame;
        let pg_frame = self.pg_frame;
        let mut run = || {
            let _caller = ctx.sess.still_uses();
            ctx.sess.framed(frame.clone(), |_| {
                let _frame = crate::stack::FnFrame::enter(pg_frame)?;
                input.next(ctx)
            })
        };
        // The rows a SQL function's statement writes aren't the calling statement's.
        let processed = ctx.processed.get();
        let snap = &self.snap;
        let r = ctx.in_run(&mut self.run, || match snap {
            Some(s) => ctx.with_snapshot(s.clone(), run),
            None => run(),
        });
        ctx.processed.set(processed);
        if matches!(r, Ok(None))
            && let Some(e) = self.explain.take()
        {
            e.log(ctx);
        }
        r
    }
}

/// `HashJoinNode::msim`.
struct MergeAsk {
    /// The join's inner side is unique for its clauses (single_match, no mark and restore).
    inner_unique: bool,
    /// The plan has a Materialize over the inner side.
    material: bool,
    /// The walk, from the first outer row probed on.
    run: Option<super::mergesim::Run>,
}
