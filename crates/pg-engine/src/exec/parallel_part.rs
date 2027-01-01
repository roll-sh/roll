//! The part of a plan below a Gather that PostgreSQL runs in parallel workers (EXPLAIN's
//! Gather and Gather Merge: the executor runs that part in the leader's thread). What a
//! worker holds ends with it: the heavyweight locks taken while the part runs (an advisory
//! lock a PARALLEL SAFE function takes, at transaction or session level) go once it has
//! returned its last row, as the workers' go when they exit at the Gather's end.
//!
//! Gather startup evaluates the independent initplan outputs the part reads before any
//! of its rows run, as ExecInitParallelPlan prepares parameters sent to workers.
//!
//! Lock release applies only when the workers alone run the part (parallel_leader_participation off, workers
//! launched): with the leader taking part, which rows it runs itself is up to timing, and
//! it running every one (keeping their locks) is one of PostgreSQL's schedules.

use super::{BoxNode, ExecCtx, Node, Row, trigger};
use crate::error::Result;
use crate::sql::plan::{Access, Plan};
use crate::sql::expr::{Expr, SubqueryKind, eval};
use std::cell::RefCell;
use std::sync::Arc;

thread_local! {
    /// While a worker part runs: the session-level advisory locks taken (their keys with
    /// the mode byte, as `SessionState::advisory` keeps them).
    static ADVISORY: RefCell<Option<Vec<Vec<u8>>>> = const { RefCell::new(None) };
}

/// A session-level advisory lock was taken (`pg_advisory_lock` and the like): a worker
/// part's, if one is running.
pub fn note_session_advisory(key: &[u8]) {
    ADVISORY.with(|a| {
        if let Some(v) = a.borrow_mut().as_mut() {
            v.push(key.to_vec());
        }
    });
}

/// Work owned by one Gather boundary in this execution.
pub struct Part {
    pub key: usize,
    pub initplans: Arc<[Expr]>,
    pub alone: bool,
}

/// A Gather part's startup work and, when exclusive, its worker lock ownership.
pub struct WorkerPart {
    inner: BoxNode,
    initplans: Option<Arc<[Expr]>>,
    alone: bool,
    /// The transaction-level locks it took (the transaction's lock keys).
    taken: Vec<crate::txn::HeldLock>,
    advisory: Vec<Vec<u8>>,
    done: bool,
}

impl WorkerPart {
    pub fn wrap(inner: BoxNode, initplans: Arc<[Expr]>, alone: bool) -> BoxNode {
        Box::new(WorkerPart { inner, initplans: Some(initplans), alone, taken: Vec::new(), advisory: Vec::new(), done: false })
    }

    fn start(&mut self, ctx: &ExecCtx) -> Result<()> {
        if let Some(initplans) = self.initplans.take() {
            for e in initplans.iter() {
                eval(e, &[], ctx)?;
            }
        }
        Ok(())
    }

    /// The workers exit: their locks go.
    fn finish(&mut self, ctx: &ExecCtx) {
        if self.done {
            return;
        }
        self.done = true;
        ctx.txn.borrow_mut().release_held(std::mem::take(&mut self.taken));
        for k in std::mem::take(&mut self.advisory) {
            crate::sql::func::system::release_session_advisory(ctx, &k);
        }
    }
}

impl Node for WorkerPart {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.done {
            return Ok(None);
        }
        self.start(ctx)?;
        if !self.alone {
            return self.inner.next(ctx);
        }
        let mark = ctx.txn.borrow().lock_mark();
        let outer = ADVISORY.with(|a| a.replace(Some(Vec::new())));
        let r = self.inner.next(ctx);
        if let Some(mut v) = ADVISORY.with(|a| a.replace(outer)) {
            self.advisory.append(&mut v);
        }
        let mut taken = ctx.txn.borrow_mut().take_locks_since(mark);
        self.taken.append(&mut taken);
        if matches!(r, Ok(None)) {
            self.finish(ctx);
        }
        r
    }

    fn end(&mut self, ctx: &ExecCtx, stmt: bool) -> Result<()> {
        self.finish(ctx);
        self.inner.end(ctx, stmt)
    }

    fn dml_table(&self) -> Option<Arc<crate::catalog::Table>> {
        self.inner.dml_table()
    }

    fn captures(&self) -> bool {
        self.inner.captures()
    }

    fn take_captured(&mut self) -> Vec<trigger::AfterRow> {
        self.inner.take_captured()
    }

    fn add_captured(&mut self, rows: Vec<trigger::AfterRow>) {
        self.inner.add_captured(rows)
    }

    fn next_item(&mut self, ctx: &ExecCtx) -> Result<Option<super::pipe::Item>> {
        if self.alone {
            return Ok(self.next(ctx)?.map(|r| super::pipe::Item::Row(r, super::pipe::ALL)));
        }
        self.start(ctx)?;
        self.inner.next_item(ctx)
    }

    fn pipeline(&mut self, above: Vec<Arc<super::pipe::Stage>>, spec: Option<Arc<super::partial::Spec>>, ctx: &ExecCtx) -> Result<Option<u8>> {
        if self.alone {
            return Ok(None);
        }
        self.start(ctx)?;
        self.inner.pipeline(above, spec, ctx)
    }

    fn pipeline_projected(&mut self, spec: Arc<super::partial::Spec>, ctx: &ExecCtx) -> Result<Option<u8>> {
        if self.alone {
            return Ok(None);
        }
        self.start(ctx)?;
        self.inner.pipeline_projected(spec, ctx)
    }

    fn compute_in_workers(&mut self, c: super::Computed, ctx: &ExecCtx) -> Result<Option<usize>> {
        if self.alone {
            return Ok(None);
        }
        self.start(ctx)?;
        self.inner.compute_in_workers(c, ctx)
    }

    fn projection(&self) -> Option<&[Expr]> { self.inner.projection() }
    fn topk_below(&mut self, t: super::TopWish) -> bool { self.inner.topk_below(t) }
    fn take_skipped(&mut self) -> usize { self.inner.take_skipped() }
    fn restrict_keys(&mut self, col: usize, keys: &[u32], ctx: &ExecCtx) -> Result<()> { self.inner.restrict_keys(col, keys, ctx) }
    fn prefetch(&mut self, ctx: &ExecCtx) -> Result<()> { self.start(ctx)?; self.inner.prefetch(ctx) }

    fn key_order(&self) -> Option<Vec<(usize, bool, bool)>> {
        self.inner.key_order()
    }

    fn equal_cols(&self) -> Vec<(usize, usize)> {
        self.inner.equal_cols()
    }

    fn output_order(&self, ctx: &ExecCtx) -> Option<Vec<(usize, bool, bool)>> {
        self.inner.output_order(ctx)
    }
}

/// The plan nodes the workers run (each Gather's child), when only they run them: none
/// with the leader taking part or no workers launched.
pub fn worker_parts(gathers: &[Gather], launched: Option<&Launched>, ctx: &ExecCtx) -> Vec<usize> {
    if launched.is_none_or(|l| l.pids.is_empty()) || crate::sql::paths::parallel::ParCfg::read(ctx).leader {
        return Vec::new();
    }
    gathers.iter().filter(|g| g.workers > 0).filter_map(|g| g.part).collect()
}

/// A Gather of the running statement, as EXPLAIN places it: the part its workers run (the
/// plan node under it), the workers it plans and the relations the part opens.
#[derive(Debug)]
pub struct Gather {
    pub part: Option<usize>,
    pub workers: usize,
    pub rels: Arc<[u32]>,
    pub initplans: Arc<[Expr]>,
    /// The part's Parallel Hash Joins (their tables sized as PostgreSQL's shared ones).
    pub parallel_hashes: Arc<[crate::sql::explain::ParallelHash]>,
    /// The part's Merge Joins EXPLAIN plans as Parallel Hash Joins, which nothing above
    /// reads in their order (`merge_hashes`).
    pub merge_hashes: Arc<[usize]>,
    /// The part's sequential scans each process running it starts (`explain::SeqScanAt`),
    /// by their tables: (the table, `whole`, whether the table's rows read may be counted
    /// for each process: every sequential scan of it in the statement is such a `whole`
    /// one, so the rows the statement reads of it are theirs).
    pub seq_scans: Arc<[(u32, bool, bool)]>,
}

/// Whether the running statement's scans may have helper threads.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Help {
    /// Its Gathers weren't asked for: a function's statement, a cursor's.
    #[default]
    Unasked,
    No,
    Yes,
}

static ALWAYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// For tests of what the threads do: every scan that can have them has them, whatever it costs and however busy the server is.
pub fn always_help(on: bool) {
    ALWAYS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The threads a scan starts of the `workers` it could have: all, or none (it reads the same way on its own). None where the
/// statement's plan has no workers, whose scans threads cost up to three times the CPU for little time; and none where the
/// statements that run now need the CPUs: with eight clients on eight, each query takes up to twice as long with them.
pub fn helpers(workers: usize, ctx: &ExecCtx) -> usize {
    if workers == 0 || ALWAYS.load(std::sync::atomic::Ordering::Relaxed) {
        return workers;
    }
    // (The statement's own thread only waits for them, as other statements' do.)
    let free = || super::parscan::busy_beside(ctx.sess.cluster.statements_running()) + workers <= crate::catalog::pmap::cores();
    if ctx.help.get() != Help::No && free() { workers } else { 0 }
}

/// The statement's Gathers (none for a plan no Gather can be part of: `may_gather`'s
/// bound over the relations it reads, `rels`, saves building its EXPLAIN tree).
pub fn gathers(plan: &Arc<Plan>, rels: &[(u32, crate::txn::locks::LockMode)], ctx: &ExecCtx) -> Vec<Gather> {
    if !crate::sql::paths::parallel::may_gather(plan, rels, ctx) {
        return Vec::new();
    }
    of_explain(plan, crate::sql::explain::gathers(plan, ctx), ctx)
}

/// The Gathers `explain::gathers` found in `plan`, with the relations each part opens.
pub fn of_explain(plan: &Arc<Plan>, found: Vec<crate::sql::explain::GatherAt>, ctx: &ExecCtx) -> Vec<Gather> {
    found
        .into_iter()
        .map(|crate::sql::explain::GatherAt { part, workers, parallel_hashes, seq_scans }| {
            // (A table's rows may be counted for each process when every scan of it in the
            // statement's plan is one of the part's `whole` scans.)
            let seq_scans: Vec<(u32, bool, bool)> = seq_scans
                .iter()
                .map(|s| {
                    let whole = seq_scans.iter().filter(|o| o.whole && o.rel == s.rel).count();
                    (s.rel, s.whole, s.whole && whole == scans_of(plan, s.rel))
                })
                .collect();
            let mut rels = Vec::new();
            if let Some(p) = part.and_then(|k| find(plan, k)) {
                part_rels(p, &mut rels);
            }
            let mut initplans = Vec::new();
            if let Some(p) = part.and_then(|k| find(plan, k)) {
                part_initplans(p, &mut initplans);
            }
            let mut merge = Vec::new();
            if !parallel_hashes.is_empty()
                && let Some(p) = part.and_then(|k| find(plan, k))
            {
                merge_hashes(p, false, &parallel_hashes, ctx, &mut merge);
            }
            Gather {
                part,
                workers,
                rels: rels.into(),
                initplans: initplans.into(),
                parallel_hashes: parallel_hashes.into(),
                merge_hashes: merge.into(),
                seq_scans: seq_scans.into(),
            }
        })
        .collect()
}

/// How many scans of table `oid` the plan `p` has (of any kind).
fn scans_of(p: &Arc<Plan>, oid: u32) -> usize {
    usize::from(matches!(&**p, Plan::Scan(s) if s.table.oid == oid)) + inputs(p).into_iter().map(|c| scans_of(c, oid)).sum::<usize>()
}

/// A merge join's input without the Sort the merge put on it.
pub fn unsorted(p: &Arc<Plan>) -> &Arc<Plan> {
    match &**p {
        Plan::Sort { input, .. } => input,
        _ => p,
    }
}

/// The inner Merge Joins of `p` (a Gather's part) that EXPLAIN plans as Parallel Hash Joins
/// of the same sides (`ph`: the hash on the merge's unsorted inner input, the outer one
/// outside) and whose order nothing above reads (`free`: below a Sort, or a sorted grouping
/// whose results don't depend on its rows' order, through projections and filters): run by
/// hashing, their rows come out in no order.
fn merge_hashes(p: &Arc<Plan>, free: bool, ph: &[crate::sql::explain::ParallelHash], ctx: &ExecCtx, out: &mut Vec<usize>) {
    match &**p {
        // (An Incremental Sort reads the order of what is below it.)
        Plan::Sort { input, .. } => merge_hashes(input, super::pghash::presorted_keys(p, ctx) == 0, ph, ctx, out),
        Plan::Agg { input, groups, sets: None, aggs } => {
            // (count, exact sums and averages, min / max: the same whatever order the rows
            // come in; groups put out sorted on their keys, distinct, a GroupAggregate's.)
            let exact = aggs.iter().all(|a| {
                a.user.is_none()
                    && a.order_by.is_empty()
                    && a.direct.is_empty()
                    && matches!(a.def.sig.name, "count" | "sum" | "avg" | "min" | "max")
                    && !a.arg_types.iter().any(|t| matches!(t, crate::types::DataType::Float4 | crate::types::DataType::Float8))
            });
            let free = free || (exact && (groups.is_empty() || super::pghash::agg_estimate(p, ctx).sorted.is_some()));
            merge_hashes(input, free, ph, ctx, out)
        }
        Plan::Project { input, .. } | Plan::Filter { input, .. } => merge_hashes(input, free, ph, ctx, out),
        Plan::Join { kind: crate::sql::plan::JoinKind::Inner, left, right, hash: Some(_), params, meta, .. }
            if free
                && params.is_empty()
                && !meta.swapped
                && meta.method == Some(crate::sql::plan::JoinMethod::Merge)
                && ph.iter().any(|h| {
                    h.inner == Arc::as_ptr(unsorted(right)) as usize && h.outer == Some(Arc::as_ptr(unsorted(left)) as usize)
                }) =>
        {
            out.push(Arc::as_ptr(p) as usize);
            merge_hashes(left, false, ph, ctx, out);
            merge_hashes(right, false, ph, ctx, out);
        }
        _ => inputs(p).into_iter().for_each(|c| merge_hashes(c, false, ph, ctx, out)),
    }
}

/// The plan's inputs (what `Plan::writes` looks through).
fn inputs(p: &Plan) -> Vec<&Arc<Plan>> {
    match p {
        Plan::With { ctes, body, .. } => ctes.iter().map(|(_, p)| p).chain(std::iter::once(body)).collect(),
        Plan::Filter { input, .. }
        | Plan::Project { input, .. }
        | Plan::ProjectSet { input, .. }
        | Plan::Agg { input, .. }
        | Plan::Window { input, .. }
        | Plan::Sort { input, .. }
        | Plan::Limit { input, .. }
        | Plan::Distinct { input, .. }
        | Plan::LockRows { input, .. }
        | Plan::Barrier { input, .. }
        | Plan::Context { input, .. } => vec![input],
        Plan::SetOp { left, right, .. } | Plan::Join { left, right, .. } => vec![left, right],
        Plan::Append { inputs, .. } => inputs.iter().collect(),
        Plan::Recursive { base, recursive, .. } => vec![base, recursive],
        _ => Vec::new(),
    }
}

fn find(p: &Arc<Plan>, key: usize) -> Option<&Arc<Plan>> {
    if Arc::as_ptr(p) as usize == key {
        return Some(p);
    }
    inputs(p).into_iter().find_map(|c| find(c, key))
}

/// Independent initplan outputs the Gather must send to its workers. Do not evaluate
/// the row expressions containing them, or descend into another query level's plans.
fn part_initplans(p: &Plan, out: &mut Vec<Expr>) {
    let mut exprs = Vec::new();
    crate::sql::explain::node_exprs(p, &mut exprs);
    for e in exprs {
        e.walk(&mut |x| {
            if let Expr::Subquery(s) = x
                && s.params.is_empty() && s.func.is_none()
                && matches!(s.kind, SubqueryKind::Scalar | SubqueryKind::Exists | SubqueryKind::Array { .. })
                && !super::reads_enclosing(&s.plan, 0)
                && !out.iter().any(|e| matches!(e, Expr::Subquery(t) if t.id == s.id))
            {
                out.push(x.clone());
            }
        });
    }
    if !matches!(p, Plan::Context { .. } | Plan::Barrier { .. } | Plan::With { .. }) {
        for c in inputs(p) {
            part_initplans(c, out);
        }
    }
}

/// The relations (tables, and the indexes they're read through) a part opens.
fn part_rels(p: &Plan, out: &mut Vec<u32>) {
    if let Plan::Scan(s) = p {
        out.push(s.table.oid);
        if let (Some((ix, _)), Access::Index { .. } | Access::Unplanned) = (&s.index, &s.access) {
            out.push(ix.oid);
        }
    }
    for c in inputs(p) {
        part_rels(c, out);
    }
}

/// A statement's Gathers start (out of the statement's frame, which deep expressions have on
/// their stack): their workers launched, pg_stat_statements' count of them in `counted`
/// (when `count`), the parts only the workers run noted (`alone`: the leader doesn't
/// take part). `rels`: the relations the statement reads (`Perms::locks`).
#[inline(never)]
pub fn start<'a>(
    plan: &Arc<Plan>,
    rels: &[(u32, crate::txn::locks::LockMode)],
    ctx: &ExecCtx<'a>,
    count: bool,
    alone: bool,
    counted: &mut i64,
    found: &std::sync::OnceLock<(Arc<Plan>, Arc<[Gather]>)>,
    explained: &std::sync::OnceLock<(Arc<Plan>, Arc<[crate::sql::explain::GatherAt]>, crate::sql::explain::KeptSlot)>,
) -> Option<Launched<'a>> {
    // (Found once per plan: `BoundQuery::gathers`; from the EXPLAIN tree built as the plan was
    // bound, where one was, `BoundQuery::found`: none for a plan no Gather can be part of,
    // as `gathers` has it.)
    let first = || match explained.get() {
        Some((p, at, kept)) if Arc::ptr_eq(p, plan) => {
            kept.hand_over(ctx);
            match crate::sql::paths::parallel::may_gather(plan, rels, ctx) {
                true => of_explain(plan, at.to_vec(), ctx),
                false => Vec::new(),
            }
        }
        _ => gathers(plan, rels, ctx),
    };
    let own;
    let gathers: &[Gather] = match found.get_or_init(|| (plan.clone(), first().into())) {
        (p, g) if Arc::ptr_eq(p, plan) => g,
        _ => {
            own = gathers(plan, rels, ctx);
            &own
        }
    };
    if count {
        *counted = gathers.iter().map(|g| g.workers as i64).sum();
    }
    let launched = launch(gathers, ctx);
    ctx.help.set(if launched.as_ref().is_some_and(|l| l.any) { Help::Yes } else { Help::No });
    let exclusive = if alone && !plan.writes() { worker_parts(gathers, launched.as_ref(), ctx) } else { Vec::new() };
    prepare(gathers, &exclusive, ctx);
    launched
}

/// Attach each concrete Gather boundary's startup work to this execution. EXPLAIN
/// ANALYZE uses it too, without changing its separate worker instrumentation.
pub fn prepare(gathers: &[Gather], exclusive: &[usize], ctx: &ExecCtx) {
    *ctx.worker_parts.borrow_mut() = gathers.iter().filter(|g| g.workers > 0).filter_map(|g| {
        let key = g.part?;
        let alone = exclusive.contains(&key);
        (alone || !g.initplans.is_empty()).then(|| Part { key, initplans: g.initplans.clone(), alone })
    }).collect();
    *ctx.parallel_hashes.borrow_mut() = gathers.iter().filter(|g| g.workers > 0).flat_map(|g| g.parallel_hashes.iter().copied()).collect();
    *ctx.merge_hashes.borrow_mut() = gathers.iter().filter(|g| g.workers > 0).flat_map(|g| g.merge_hashes.iter().copied()).collect();
}

/// The workers a statement's Gathers launch as other backends see them (pg_stat_activity's
/// parallel worker rows, their locks in pg_locks), until they exit at the statement's end;
/// counted in pg_stat_database's parallel_workers_to_launch / _launched.
pub struct Launched<'a> {
    cluster: Arc<dyn crate::session::state::Cluster>,
    leader: i32,
    pids: Vec<i32>,
    /// Whether a Gather got any.
    any: bool,
    /// The workers' counts of the parts' sequential scans, until they exit (`count_scans`).
    _scans: WorkerScans<'a>,
}

/// What the processes of a statement's Gathers count for the sequential scans of their
/// parts beside the leader's own counts, as pg_stat_*_tables shows them (`launched`: the
/// workers each Gather of `gathers` that plans any got, in order):
/// - a Parallel Seq Scan: a scan for each worker (ExecSeqScanInitializeWorker begins it),
///   in the shared statistics from now (PostgreSQL's workers report at their exit, before
///   the leader's statement ends). The leader's own scan is the one the executor counts
///   (ExecSeqScanInitializeDSM begins it, also when the leader takes no part);
/// - a plain Seq Scan below a Hash that isn't parallel: every process running the part
///   reads it whole, so a scan for each worker, and (`pgstat::Whole`) the rows the
///   executor's one scan reads counted for each of them too, or for them alone when the
///   leader takes no part.
///
/// The value ends the workers' counting when dropped (their exit): the rows counted for them
/// go to the shared statistics then.
pub fn count_scans<'a>(gathers: &[Gather], launched: &[usize], ctx: &ExecCtx<'a>) -> WorkerScans<'a> {
    let participating = ctx.sess.settings.borrow().get_str("parallel_leader_participation").is_none_or(|v| v != "off");
    let mut whole = Vec::new();
    for (g, &n) in gathers.iter().filter(|g| g.workers > 0).zip(launched) {
        // (No worker: the leader runs the part alone, as a serial plan's.)
        if n == 0 {
            continue;
        }
        for &(rel, is_whole, rows) in g.seq_scans.iter() {
            super::pgstat::count_worker_scans(ctx, rel, n as i64);
            if is_whole && rows {
                whole.push(super::pgstat::Whole { rel, leader: participating, workers: n as i64 });
            }
        }
    }
    let keep = super::pgstat::begin_whole(ctx.sess, whole);
    WorkerScans { sess: ctx.sess, keep }
}

/// `count_scans` for EXPLAIN ANALYZE, which shows every planned worker launched.
pub fn count_scans_planned<'a>(gathers: &[Gather], ctx: &ExecCtx<'a>) -> WorkerScans<'a> {
    let planned: Vec<usize> = gathers.iter().filter(|g| g.workers > 0).map(|g| g.workers).collect();
    count_scans(gathers, &planned, ctx)
}

/// `count_scans`'s scope.
pub struct WorkerScans<'a> {
    sess: &'a crate::session::state::SessionState,
    /// The tables read whole a statement around this one had (`pgstat::begin_whole`).
    keep: usize,
}

impl Drop for WorkerScans<'_> {
    fn drop(&mut self) {
        super::pgstat::end_whole(self.sess, self.keep);
    }
}

pub fn launch<'a>(gathers: &[Gather], ctx: &ExecCtx<'a>) -> Option<Launched<'a>> {
    let planned: usize = gathers.iter().map(|g| g.workers).sum();
    if planned == 0 {
        return None;
    }
    let (max_workers, participating) = {
        let s = ctx.sess.settings.borrow();
        let max = s.get_raw("max_parallel_workers").and_then(|v| v.parse::<usize>().ok()).unwrap_or(8);
        (max, s.get_str("parallel_leader_participation").is_none_or(|v| v != "off"))
    };
    let cluster = ctx.sess.cluster.clone();
    let mut pids = Vec::new();
    // (The workers each Gather got. A session without a backend of its own has no worker
    // processes to show, but its plan's parts run as planned and EXPLAIN ANALYZE says so:
    // its Gathers count the workers planned that max_parallel_workers allows.)
    let shown = cluster.has_backend(ctx.sess.pid);
    let mut each = Vec::new();
    for g in gathers.iter().filter(|g| g.workers > 0) {
        let n = pids.len();
        pids.extend(cluster.start_parallel_workers(ctx.sess.pid, g.workers, max_workers, participating, g.rels.clone()));
        each.push(match shown {
            true => pids.len() - n,
            false => g.workers.min(max_workers.saturating_sub(each.iter().sum())),
        });
    }
    super::pgstat::count_parallel_workers(ctx, planned as i64, pids.len() as i64);
    let scans = count_scans(gathers, &each, ctx);
    Some(Launched { cluster, leader: ctx.sess.pid, pids, any: each.iter().any(|n| *n > 0), _scans: scans })
}

impl Drop for Launched<'_> {
    fn drop(&mut self) {
        self.cluster.end_parallel_workers(self.leader, &self.pids);
    }
}
