//! Parallel query, as far as plans show it (allpaths.c's partial paths, costsize.c's
//! parallel divisor, clauses.c's parallel safety): how many workers a scan of a relation
//! gets (compute_parallel_worker), the cheapest partial path of a table scan
//! (create_plain_partial_paths, partial index and bitmap paths) and what may run in a
//! worker. The rows still come from one process: a Gather above runs its plan itself.

use super::*;
use crate::catalog::Catalog;

thread_local! {
    /// Planning a query that may not run in workers: a DECLAREd cursor's (standard_planner
    /// without CURSOR_OPT_PARALLEL_OK).
    pub static SERIAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The parallel query settings.
#[derive(Clone, Debug)]
pub struct ParCfg {
    pub setup_cost: f64,
    pub tuple_cost: f64,
    /// min_parallel_table_scan_size / min_parallel_index_scan_size, in pages.
    pub min_table_pages: f64,
    pub min_index_pages: f64,
    /// max_parallel_workers_per_gather.
    pub max_workers: usize,
    pub leader: bool,
    pub append: bool,
    pub hash: bool,
    pub gather_merge: bool,
}

impl ParCfg {
    pub fn read(ctx: &ExecCtx) -> ParCfg {
        let s = ctx.sess.settings.borrow();
        let (g, p) = s.planner(super::Gucs::read_both);
        // (Planning starts: its sorts' memory, `costs::work_mem`.)
        crate::sql::costs::set_work_mem(g.work_mem);
        let mut p = p.clone();
        // (`SERIAL`, read here and not with the settings: those are read once for all the
        // statements run under them, whichever comes first. Read there, a cursor declared
        // first left every later statement without workers, and one declared later had them.)
        if SERIAL.get() {
            p.max_workers = 0;
        }
        p
    }

    pub(super) fn from_settings(s: &crate::session::settings::Settings) -> ParCfg {
        let on = |n: &str| s.get_str(n).is_none_or(|v| v != "off" && v != "false");
        let num = |n: &str, d: f64| {
            s.get_str(n)
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(d)
        };
        ParCfg {
            setup_cost: num("parallel_setup_cost", 1000.0),
            tuple_cost: num("parallel_tuple_cost", 0.1),
            min_table_pages: num("min_parallel_table_scan_size", 1024.0),
            min_index_pages: num("min_parallel_index_scan_size", 64.0),
            max_workers: num("max_parallel_workers_per_gather", 2.0).max(0.0) as usize,
            leader: on("parallel_leader_participation"),
            append: on("enable_parallel_append"),
            hash: on("enable_parallel_hash"),
            gather_merge: on("enable_gathermerge"),
        }
    }

    /// The settings, when plans can have workers at all.
    pub fn enabled(self) -> Option<ParCfg> {
        (self.max_workers > 0).then_some(self)
    }

    /// get_parallel_divisor: the processes a partial path's rows are spread over.
    pub fn divisor(&self, workers: usize) -> f64 {
        let w = workers as f64;
        let mut d = w;
        if self.leader {
            let lead = 1.0 - 0.3 * w;
            if lead > 0.0 {
                d += lead;
            }
        }
        d
    }
}

/// Whether debug_parallel_query is on (a Gather over any plan that may have one).
pub fn debug_parallel_query(ctx: &ExecCtx) -> bool {
    ctx.sess
        .settings
        .borrow()
        .get_raw("debug_parallel_query")
        .is_some_and(|v| !matches!(v.as_str(), "off" | "false" | "no" | "0"))
}

/// Whether a plan over these relations (a statement's `Perms::locks`: what it reads, its
/// appendrel members and their indexes) can show a Gather at all: some relation may get a
/// partial path. compute_workers gives none to a scan reading fewer pages than
/// min_parallel_table_scan_size (an index scan's heap pages are at most the table's) unless
/// the table sets parallel_workers or is an appendrel member; temporary and foreign tables get
/// none. A UNION ALL's or an inheritance tree's Append makes its members appendrel members
/// of any size. A cheap bound to check before building the plan's EXPLAIN tree to count its
/// workers (pg_stat_statements' parallel_workers_to_launch) on every execution.
pub fn may_gather(plan: &Plan, rels: &[(u32, crate::txn::locks::LockMode)], ctx: &ExecCtx) -> bool {
    fn has_append(p: &Plan) -> bool {
        if matches!(p, Plan::Append { .. }) {
            return true;
        }
        let mut exprs = Vec::new();
        crate::sql::explain::node_exprs(p, &mut exprs);
        let mut found = false;
        for e in exprs {
            e.walk(&mut |x| {
                if let Expr::Subquery(s) = x {
                    found = found || has_append(&s.plan);
                }
            });
        }
        found || crate::sql::explain::plan_inputs(p).into_iter().any(|c| has_append(c))
    }
    // (A statement that writes has no parallel plan, standard_planner: the tree's own first
    // test, `explain::tree_total_gathers`, whatever debug_parallel_query says.)
    if matches!(plan, Plan::Insert(_) | Plan::Update(_) | Plan::Delete(_) | Plan::Merge(_)) {
        return false;
    }
    if debug_parallel_query(ctx) {
        return true;
    }
    let cfg = ParCfg::read(ctx);
    if cfg.max_workers == 0 {
        return false;
    }
    if serial_by_shape(plan, &cfg, ctx) {
        return false;
    }
    if has_append(plan) {
        return true;
    }
    let cat = ctx.catalog();
    rels.iter().any(|&(oid, _)| {
        if let Some(t) = cat.tables.get(&oid) {
            if t.temporary || t.is_foreign() {
                return false;
            }
            rel_parallel_workers(t).is_some()
                || !t.inherits.is_empty()
                || t.partkey.is_some()
                || costs::rel_size(t, ctx).pages >= cfg.min_table_pages
        } else if let Some(st) = crate::catalog::system::SysTable::by_oid(oid) {
            syscat::sys_size(st, ctx).pages >= cfg.min_table_pages
        } else {
            false
        }
    })
}

/// Whether `plan` is one row read through a unique index and cheap enough that no Gather can
/// be part of it, by its shape alone: projections over an index scan with `=` on every key
/// column of a valid unique btree index, no sub-select in its expressions. A Gather or Gather
/// Merge costs at least parallel_setup_cost, so a plan whose every node costs less serially
/// has none (`explain::tree_total_gathers`' serial bound, which builds the serial tree to
/// know); here the node costs are bounded from the shape: the index's and the heap's page
/// (a random page each, taken four times over), the descent and the row's CPU, and the
/// expressions' own cost (`costs::qual_cost`, taken four times over) for the one row. The point selects and
/// single-row lookups a statement bound afresh would otherwise build its EXPLAIN tree for.
fn serial_by_shape(plan: &Plan, cfg: &ParCfg, ctx: &ExecCtx) -> bool {
    fn cheap(e: &Expr, cost: &mut f64) -> bool {
        let mut sub = false;
        e.walk(&mut |x| sub |= matches!(x, Expr::Subquery(_)));
        *cost += costs::qual_cost(e);
        !sub
    }
    let mut exprs = 0.0;
    let mut p = plan;
    let scan = loop {
        match p {
            Plan::Project { input, exprs: es } => {
                if !es.iter().all(|e| cheap(e, &mut exprs)) {
                    return false;
                }
                p = input;
            }
            Plan::Scan(s) => break s,
            _ => return false,
        }
    };
    let (Some((ix, b)), Access::Index { quals, .. }) = (&scan.index, &scan.access) else {
        return false;
    };
    // (`=` itself on every key column: btcostestimate takes one index tuple for it. Not IS
    // NULL, which a unique index holds any number of.)
    if quals.len() != ix.columns.len()
        || !quals.iter().all(|q| !q.lossy && matches!(&q.expr, Expr::Call(d, ..) if d.name == "="))
    {
        return false;
    }
    if ix.method != "btree"
        || !ix.unique
        || !ix.valid
        || ix.not_ready
        || ix.predicate.is_some()
        || b.eq.len() != ix.columns.len()
        || b.any.is_some()
        || b.skip.is_some()
        || b.lower.is_some()
        || b.upper.is_some()
        || scan.mark.is_some()
        || scan.current_of.is_some()
        || scan.sample.is_some()
        || !b.eq.iter().chain(scan.filter.iter()).all(|e| cheap(e, &mut exprs))
    {
        return false;
    }
    // (A page at the dearest of what any costing charges for one: the settings the planner's
    // paths read, and the constants the EXPLAIN tree's index costing has, `costs::index_scan_cost`.)
    let g = Gucs::read(ctx);
    let page = g.random_page_cost.max(g.seq_page_cost).max(costs::RANDOM_PAGE_COST).max(costs::SEQ_PAGE_COST);
    let pages = 4.0 * page;
    let bound = pages + 2.0 + 4.0 * exprs;
    let serial = bound * 1.02 < cfg.setup_cost;
    // (Checked builds: the tree with partial paths considered has no Gather.)
    #[cfg(debug_assertions)]
    if serial {
        let found = crate::sql::explain::gathers(&Arc::new(plan.clone()), ctx);
        assert!(found.is_empty(), "serial by shape, with a Gather: {plan:?}");
    }
    serial
}

/// A table's `parallel_workers` storage parameter.
pub fn rel_parallel_workers(t: &Table) -> Option<usize> {
    t.options.iter().find_map(|o| {
        let (k, v) = o.split_once('=')?;
        (k.trim().eq_ignore_ascii_case("parallel_workers"))
            .then(|| v.trim().trim_matches('\'').parse::<usize>().ok())
            .flatten()
    })
}

/// compute_parallel_worker: the workers a scan reading `heap_pages` of the table and
/// `index_pages` of an index (-1: none) gets. `member`: an appendrel member (an
/// inheritance child or partition), which no minimum size keeps serial.
pub fn compute_workers(
    t: &Table,
    heap_pages: f64,
    index_pages: f64,
    cfg: &ParCfg,
    member: bool,
) -> usize {
    let mut workers = 0usize;
    if let Some(n) = rel_parallel_workers(t) {
        workers = n;
    } else {
        // (Pages are BlockNumbers.)
        let heap = (heap_pages >= 0.0).then(|| heap_pages.floor());
        let index = (index_pages >= 0.0).then(|| index_pages.floor());
        if !member
            && (heap.is_some_and(|h| h < cfg.min_table_pages)
                || index.is_some_and(|i| i < cfg.min_index_pages))
        {
            return 0;
        }
        let grow = |pages: f64, min: f64| {
            let mut threshold = min.max(1.0);
            let mut n = 1usize;
            while pages >= threshold * 3.0 {
                n += 1;
                threshold *= 3.0;
                if threshold > (i32::MAX / 3) as f64 {
                    break;
                }
            }
            n
        };
        if let Some(h) = heap {
            workers = grow(h, cfg.min_table_pages);
        }
        if let Some(i) = index {
            let n = grow(i, cfg.min_index_pages);
            workers = if workers > 0 { workers.min(n) } else { n };
        }
    }
    workers.min(cfg.max_workers)
}

/// pg_proc.proparallel of the built-in functions.
fn builtin_parallel(oid: u32) -> char {
    static MAP: std::sync::OnceLock<std::collections::HashMap<u32, char>> =
        std::sync::OnceLock::new();
    let m = MAP.get_or_init(|| {
        include_str!("../../catalog/pg_proc.tsv")
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                let oid = f.first()?.parse::<u32>().ok()?;
                let p = f.get(14)?.chars().next()?;
                Some((oid, p))
            })
            .collect()
    });
    m.get(&oid).copied().unwrap_or('s')
}

/// A function's parallel safety ('s' safe, 'r' restricted, 'u' unsafe).
pub fn func_parallel(cat: &Catalog, oid: u32) -> char {
    match cat.functions.get(&oid) {
        Some(f) => f.parallel,
        None => builtin_parallel(oid),
    }
}

/// max_parallel_hazard of an expression: the worst function in it ('s', 'r' or 'u').
pub fn hazard(e: &Expr, cat: &Catalog) -> char {
    hazard_at(e, cat, 0)
}

/// `hazard` of an expression `bound` parameterized nested loops deep in the plan being
/// checked: an `Outer` reference to their values is a nested loop parameter (a PARAM_EXEC
/// set inside the same process), not an enclosing query's value.
fn hazard_at(e: &Expr, cat: &Catalog, bound: usize) -> char {
    let mut worst = 's';
    let mut note = |c: char| {
        worst = match (worst, c) {
            (_, 'u') | ('u', _) => 'u',
            (_, 'r') | ('r', _) => 'r',
            _ => 's',
        }
    };
    e.walk(&mut |x| match x {
        Expr::Call(d, ..) => note(func_parallel(cat, d.oid)),
        Expr::Subquery(s) => {
            if let Some(c) = &s.call {
                note(func_parallel(cat, c.def.oid));
            } else if !s.params.is_empty() {
                // A correlated SubPlan isn't parallel safe: its plan reads the outer
                // query's values as Params, which workers don't get.
                note('r');
            } else {
                note(plan_hazard_at(&s.plan, cat, bound));
            }
        }
        // (So does a reference to an enclosing query's value.)
        Expr::Outer(l, ..) if *l <= bound => {}
        Expr::Outer(..) | Expr::Window(..) => note('r'),
        _ => {}
    });
    worst
}

/// The worst parallel hazard in a plan's expressions and nodes.
pub fn plan_hazard(p: &Plan, cat: &Catalog) -> char {
    plan_hazard_at(p, cat, 0)
}

/// `plan_hazard` `bound` parameterized nested loops deep: a nested loop's inner side reads
/// its parameters as `Outer(1, ..)` (the outer row's values pushed for it), which are no
/// hazard (a path's parallel safety doesn't depend on the nested loop parameters it is
/// given; max_parallel_hazard restricts only the PARAM_EXEC Params set outside the plan).
fn plan_hazard_at(p: &Plan, cat: &Catalog, bound: usize) -> char {
    let mut exprs = Vec::new();
    crate::sql::explain::node_exprs(p, &mut exprs);
    let mut worst = 's';
    let mut note = |c: char| {
        worst = match (worst, c) {
            (_, 'u') | ('u', _) => 'u',
            (_, 'r') | ('r', _) => 'r',
            _ => 's',
        }
    };
    for e in exprs {
        note(hazard_at(e, cat, bound));
    }
    match p {
        Plan::Scan(s) if s.table.temporary => note('r'),
        Plan::PlCall { func, .. } => note(func.parallel),
        Plan::CteScan { .. } | Plan::WorkScan { .. } | Plan::With { .. } => note('r'),
        Plan::Insert(_) | Plan::Update(_) | Plan::Delete(_) | Plan::Merge(_) => note('u'),
        Plan::LockRows { .. } => note('u'),
        _ => {}
    }
    if let Plan::Join { left, right, params, .. } = p
        && !params.is_empty()
    {
        note(plan_hazard_at(left, cat, bound));
        note(plan_hazard_at(right, cat, bound + 1));
        return worst;
    }
    for c in crate::sql::explain::plan_inputs(p) {
        note(plan_hazard_at(c, cat, bound));
    }
    worst
}

/// A table scan's cheapest partial path: the scan with that access path, its EXPLAIN
/// view (the partial path's estimates), and the workers it gets.
pub struct PartialScan {
    pub scan: ScanPlan,
    pub desc: ScanDesc,
    pub workers: usize,
}

/// set_plain_rel_pathlist's partial paths for a scan whose output columns `needed` are
/// used above (empty: all). `member`: an appendrel member. The cheapest partial path, and
/// the others add_partial_path keeps because they come in an order (parallel index scans),
/// each as the cheapest is given, in total-cost order: one look at the relation for both.
/// None: the scan isn't parallel safe; Some(None): it is, but no scan of it gets workers.
pub fn partial_scans(
    ctx: &ExecCtx,
    s: &ScanPlan,
    needed: &[bool],
    member: bool,
) -> Option<Option<(PartialScan, Vec<PartialScan>)>> {
    let cfg = ParCfg::read(ctx);
    if cfg.max_workers == 0
        || s.table.temporary
        || s.sample.is_some()
        || s.current_of.is_some()
        || s.mark.is_some()
        || s.table.is_foreign()
    {
        return None;
    }
    let p = Planner::rederiving(ctx, s);
    if let Some(f) = &s.filter
        && hazard(f, &p.cat) != 's'
    {
        return None;
    }
    let Some(rel) = p.rel(s, needed) else {
        return Some(None);
    };
    let paths = p.partial_paths(&rel, &cfg, member, &s.useful);
    let mut best: Option<&(Path, usize)> = None;
    for cand in &paths {
        let (path, _) = cand;
        let better = match best {
            None => true,
            Some((b, _)) => {
                (path.disabled, path.total) < (b.disabled, b.total)
                    || (path.disabled == b.disabled
                        && path.total == b.total
                        && path.startup < b.startup)
            }
        };
        if better {
            best = Some(cand);
        }
    }
    let Some((path, workers)) = best else {
        return Some(None);
    };
    let Some(cheapest) = partial_of(ctx, &rel, &cfg, s, path, *workers) else {
        return Some(None);
    };
    let mut list: Vec<(Path, usize)> = Vec::new();
    for path in paths {
        add_partial_path(&mut list, path);
    }
    let others = list
        .iter()
        .filter(|(path, _)| !path.keys.is_empty())
        .filter_map(|(path, w)| partial_of(ctx, &rel, &cfg, s, path, *w))
        .collect();
    Some(Some((cheapest, others)))
}

fn partial_of(
    ctx: &ExecCtx,
    rel: &Rel,
    cfg: &ParCfg,
    s: &ScanPlan,
    path: &Path,
    workers: usize,
) -> Option<PartialScan> {
    let mut scan = s.clone();
    apply(rel, &mut scan, path);
    let desc = describe_with(ctx, &scan, Some((workers, cfg.divisor(workers))))?;
    Some(PartialScan {
        scan,
        desc,
        workers,
    })
}

/// add_partial_path: keep `new` in `list` unless a path of compatible pathkeys
/// dominates it (fewer disabled nodes, or fuzzily cheaper in total cost with keys at
/// least as good), dropping the ones it dominates; the list stays in total-cost order.
fn add_partial_path(list: &mut Vec<(Path, usize)>, new: (Path, usize)) {
    let mut accept = true;
    let mut insert_at = 0;
    let mut i = 0;
    while i < list.len() {
        let old = &list[i].0;
        let mut remove_old = false;
        let kc = cmp_keys(&new.0.keys, &old.keys);
        if kc != KeysCmp::Different {
            if new.0.disabled != old.disabled {
                if new.0.disabled > old.disabled {
                    accept = false;
                } else {
                    remove_old = true;
                }
            } else if new.0.total > old.total * FUZZ {
                if kc != KeysCmp::Better1 {
                    accept = false;
                }
            } else if old.total > new.0.total * FUZZ {
                if kc != KeysCmp::Better2 {
                    remove_old = true;
                }
            } else if kc == KeysCmp::Better1 {
                remove_old = true;
            } else if kc == KeysCmp::Better2 {
                accept = false;
            } else if old.total > new.0.total * 1.000_000_000_1 {
                remove_old = true;
            } else {
                accept = false;
            }
        }
        if remove_old {
            list.remove(i);
        } else {
            if new.0.total >= list[i].0.total {
                insert_at = i + 1;
            }
            i += 1;
        }
        if !accept {
            return;
        }
    }
    list.insert(insert_at, new);
}

impl Planner<'_, '_> {
    /// The partial (parallel-aware) paths of a base relation: a parallel sequential scan,
    /// parallel index scans and a parallel bitmap heap scan, each with its workers.
    pub(super) fn partial_paths(
        &self,
        rel: &Rel,
        cfg: &ParCfg,
        member: bool,
        useful: &crate::sql::plan::ScanUseful,
    ) -> Vec<(Path, usize)> {
        let out = self.partial_seq(rel, cfg, member);
        // Partial index scans (btree), and the bitmap heap scan: build_index_paths makes
        // them along with the plain ones, for the orderings found useful.
        let want = match &useful.0 {
            Some(u) => Want {
                merge_coll: Vec::new(),
                keys: u.0.clone(),
                limit: None,
                merge: u.1.clone(),
                group: false,
            },
            None => Want::default(),
        };
        let serial = self.paths(rel, &want);
        self.partial_paths_of(rel, cfg, member, &serial, out)
    }

    /// create_plain_partial_paths: the parallel sequential scan, when it gets workers.
    pub(super) fn partial_seq(&self, rel: &Rel, cfg: &ParCfg, member: bool) -> Vec<(Path, usize)> {
        let mut out = Vec::new();
        let w = compute_workers(&rel.table, rel.size.pages, -1.0, cfg, member);
        if w > 0 {
            let div = cfg.divisor(w);
            let cpu = (CPU_TUPLE_COST + rel.qual_cost) * rel.size.tuples;
            out.push((
                Path {
                    kind: PathKind::Seq,
                    startup: rel.qual_startup,
                    total: rel.qual_startup + self.g.seq_page_cost * rel.size.pages + cpu / div,
                    rows: costs::clamp_rows(rel.rows / div),
                    keys: Vec::new(),
                    disabled: (!self.g.seqscan) as u32,
                },
                w,
            ));
        }
        out
    }

    /// `partial_paths` from the relation's serial paths already made (the join search's,
    /// for its orderings): the partial index and bitmap paths made along with them, after
    /// the parallel sequential scan in `out`.
    pub(super) fn partial_paths_of(
        &self,
        rel: &Rel,
        cfg: &ParCfg,
        member: bool,
        serial: &[Path],
        mut out: Vec<(Path, usize)>,
    ) -> Vec<(Path, usize)> {
        let t = &rel.table;
        for path in serial {
            match &path.kind {
                PathKind::Index(ip) if rel.indexes[ip.ix].am == Am::Btree => {
                    let w = compute_workers(t, ip.rand_pages, ip.index_pages, cfg, member);
                    if w == 0 {
                        continue;
                    }
                    let div = cfg.divisor(w);
                    let mut p = path.clone();
                    p.total -= ip.cpu_run - ip.cpu_run / div;
                    p.rows = costs::clamp_rows(rel.rows / div);
                    out.push((p, w));
                }
                PathKind::Bitmap(b) => {
                    let (st, tot, pages, tuples) = self.bitmap_heap(rel, b);
                    let w = compute_workers(t, pages, -1.0, cfg, member);
                    if w == 0 {
                        continue;
                    }
                    let div = cfg.divisor(w);
                    let cpu = (CPU_TUPLE_COST + rel.qual_cost) * tuples;
                    let mut p = path.clone();
                    p.startup = st;
                    p.total = tot - cpu + cpu / div;
                    p.rows = costs::clamp_rows(rel.rows / div);
                    out.push((p, w));
                }
                _ => {}
            }
        }
        out
    }
}

/// Whether an aggregate can run partially in workers and be combined (it has a combine
/// function, and a serialization function for an internal state): pg_aggregate.
pub fn agg_partial_ok(oid: u32) -> bool {
    static MAP: std::sync::OnceLock<std::collections::HashMap<u32, bool>> =
        std::sync::OnceLock::new();
    let m = MAP.get_or_init(|| {
        include_str!("../../catalog/data/pg_aggregate.tsv")
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                let oid = f.first()?.parse::<u32>().ok()?;
                let combine = f.get(5)?.parse::<u32>().unwrap_or(0);
                let serial = f.get(6)?.parse::<u32>().unwrap_or(0);
                let trans_type = f.get(16)?.parse::<u32>().unwrap_or(0);
                Some((oid, combine != 0 && (trans_type != 2281 || serial != 0)))
            })
            .collect()
    });
    m.get(&oid).copied().unwrap_or(false)
}

/// Whether an aggregate's transition state is `internal` (pg_aggregate.aggtranstype).
pub fn agg_internal_state(oid: u32) -> bool {
    static MAP: std::sync::OnceLock<std::collections::HashMap<u32, bool>> =
        std::sync::OnceLock::new();
    let m = MAP.get_or_init(|| {
        include_str!("../../catalog/data/pg_aggregate.tsv")
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                let oid = f.first()?.parse::<u32>().ok()?;
                let trans_type = f.get(16)?.parse::<u32>().unwrap_or(0);
                Some((oid, trans_type == 2281))
            })
            .collect()
    });
    m.get(&oid).copied().unwrap_or(false)
}

/// An aggregate's transition function and whether its final function may modify the state
/// (aggfinalmodify 'w': a state it can't share): pg_aggregate.
fn agg_transfn(oid: u32) -> Option<(u32, bool)> {
    static MAP: std::sync::OnceLock<std::collections::HashMap<u32, (u32, bool)>> =
        std::sync::OnceLock::new();
    let m = MAP.get_or_init(|| {
        include_str!("../../catalog/data/pg_aggregate.tsv")
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                let oid = f.first()?.parse::<u32>().ok()?;
                let trans = f.get(3)?.parse::<u32>().unwrap_or(0);
                Some((oid, (trans, f.get(13).is_some_and(|m| *m == "w"))))
            })
            .collect()
    });
    m.get(&oid).copied()
}

/// The transition state a call keeps, as find_compatible_trans shares them: its transition
/// function with the inputs (and a user aggregate's initial value); None: one of its own.
fn state_key(a: &crate::sql::plan::AggCall, inputs: String) -> Option<(u32, String)> {
    match &a.user {
        Some(u) if u.trans_fn != 0 => Some((u.trans_fn, format!("{inputs}|{:?}", u.init))),
        Some(_) => None,
        None => match agg_transfn(a.def.sig.oid) {
            Some((t, false)) if t != 0 => Some((t, inputs)),
            _ => None,
        },
    }
}

/// The transition states a level's aggregates keep (preprocess_aggrefs: equal calls share
/// one, and so do calls of one transition function over the same inputs, unless a final
/// function writes its state) and their transition space (get_agg_clause_costs, per state).
pub fn agg_transitions(aggs: &[crate::sql::plan::AggCall]) -> (usize, f64) {
    // (Calls seen: the aggregate and its inputs; states: a transition function and inputs.)
    let mut calls: Vec<(u32, String)> = Vec::new();
    let mut states: Vec<(u32, String)> = Vec::new();
    let (mut n, mut space) = (0, 0.0);
    for a in aggs {
        let inputs = format!("{:?}|{:?}|{}|{:?}|{:?}", a.args, a.filter, a.distinct, a.order_by, a.direct);
        let oid = a.def.sig.oid;
        let call = (oid, inputs.clone());
        if calls.contains(&call) {
            continue;
        }
        calls.push(call);
        if let Some(k) = state_key(a, inputs) {
            if states.contains(&k) {
                continue;
            }
            states.push(k);
        }
        n += 1;
        space += agg_call_space(a);
    }
    (n, space)
}

/// What a group's by-reference transition states allocate when the group starts, as
/// aset.c chunks (with their headers): the states `agg_transitions` counts, each as its
/// transition function makes it (makeNumericAggState and its sum accumulators' digit
/// arrays, an Int128AggState, the initial value's copied array, initArrayResult's
/// ArrayBuildState, makeStringInfo). What grows afterwards with the values isn't counted.
pub fn agg_state_chunks(aggs: &[crate::sql::plan::AggCall]) -> Vec<i64> {
    agg_state_chunks_but(aggs, &[])
}

/// The aggregates whose transition state is a by-reference value of their input itself
/// (min, max: the larger / smaller argument returned, copied into the aggregate's context
/// when it is the new one), each once (PostgreSQL keeps one state for equal calls): whether
/// the value comes packed as a tuple has it (a column of the input), or as an expression
/// made it.
pub fn agg_held_values(aggs: &[crate::sql::plan::AggCall]) -> Vec<Option<bool>> {
    let mut calls: Vec<String> = Vec::new();
    aggs.iter()
        .map(|a| {
            let held = matches!(a.def.sig.name, "min" | "max")
                && a.user.is_none()
                && !a.distinct
                && a.order_by.is_empty()
                && a.args.len() == 1
                && a.arg_types.first().is_some_and(|t| !t.by_value());
            if !held {
                return None;
            }
            let call = format!("{}|{:?}|{:?}", a.def.sig.oid, a.args, a.filter);
            if calls.contains(&call) {
                return None;
            }
            calls.push(call);
            Some(matches!(a.args[0], crate::sql::expr::Expr::Col(..)))
        })
        .collect()
}

/// `agg_state_chunks` without the aggregates `held` names (`agg_held_values`: counted as
/// their values come).
pub fn agg_state_chunks_but(aggs: &[crate::sql::plan::AggCall], held: &[Option<bool>]) -> Vec<i64> {
    let mut calls: Vec<(u32, String)> = Vec::new();
    let mut states: Vec<(u32, String)> = Vec::new();
    let mut out = Vec::new();
    for (i, a) in aggs.iter().enumerate() {
        let inputs = format!("{:?}|{:?}|{}|{:?}|{:?}", a.args, a.filter, a.distinct, a.order_by, a.direct);
        let oid = a.def.sig.oid;
        if calls.contains(&(oid, inputs.clone())) {
            continue;
        }
        calls.push((oid, inputs.clone()));
        if held.get(i).is_some_and(Option::is_some) {
            continue;
        }
        let trans = if a.user.is_none() { agg_transfn(oid) } else { None };
        if let Some((t, false)) = trans
            && t != 0
        {
            if states.contains(&(t, inputs.clone())) {
                continue;
            }
            states.push((t, inputs));
        }
        // (A NumericAggState is 144 bytes; each sum accumulator holds a positive and a
        // negative digit array, a few NBASE digits for everyday values.)
        let digits = 2 * (16 + 8);
        match trans.map(|(t, _)| t) {
            // numeric_avg_accum (sum, avg of numeric).
            Some(2858) => out.extend([256 + 8, digits]),
            // numeric_accum, int8_accum (stddev, variance): sumX and sumX2.
            Some(1833 | 1836) => out.extend([256 + 8, digits, digits]),
            // int8_avg_accum, int2_accum, int4_accum (an Int128AggState), interval_avg_accum,
            // int2/int4_avg_accum's {0,0} and float4/float8_accum's {0,0,0} copied.
            Some(2746 | 1834 | 1835 | 1843 | 1962 | 1963 | 208 | 222) => out.push(64 + 8),
            // float8_regr_accum's {0,0,0,0,0,0}.
            Some(2806) => out.push(128 + 8),
            // array_agg: its ArrayBuildState with 8 values' and nulls' room.
            Some(2333 | 4051) => out.extend([64 + 8, 64 + 8, 8 + 8]),
            // string_agg, json(b)_agg and the like: a StringInfo of 1 kB.
            Some(3535 | 3543 | 3173 | 3180 | 6275 | 6277 | 6278 | 6279) => out.extend([32 + 8, 1024 + 8]),
            _ => {
                let s = agg_trans_space(oid);
                if s > 0.0 {
                    out.push(crate::exec::workmem::aset_chunk(s as i64));
                }
            }
        }
    }
    out
}

/// Which part of the aggregation a node does (AggSplit): all of it, the workers' partial
/// states (serialized for the Gather), or the states combined and finalized.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AggSplit {
    Simple,
    Partial,
    Final,
}

/// pg_aggregate's support functions of a built-in aggregate: (aggfinalfn, aggcombinefn,
/// aggserialfn, aggdeserialfn), 0 for none.
fn agg_support(oid: u32) -> Option<[u32; 4]> {
    static MAP: std::sync::OnceLock<std::collections::HashMap<u32, [u32; 4]>> = std::sync::OnceLock::new();
    let m = MAP.get_or_init(|| {
        include_str!("../../catalog/data/pg_aggregate.tsv")
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                let oid = f.first()?.parse::<u32>().ok()?;
                let n = |i: usize| f.get(i).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
                Some((oid, [n(4), n(5), n(6), n(7)]))
            })
            .collect()
    });
    m.get(&oid).copied()
}

/// get_agg_clause_costs for a level's aggregates as `split` runs them: (per input row, per
/// group). Per row, each transition state's transition function (combine function and
/// deserialization when finalizing) and, at the first level, its inputs and FILTER; per
/// group, each distinct call's final function (none for partial states, which pay their
/// serialization function instead) and its direct arguments. Equal calls are one, and
/// calls of one transition function over the same inputs share a state
/// (preprocess_aggrefs), as `agg_transitions` counts them. Functions cost cpu_operator_cost
/// each (procost 1, as every built-in support function has).
pub fn agg_clause_costs(aggs: &[crate::sql::plan::AggCall], split: AggSplit) -> (f64, f64) {
    use crate::sql::costs::{CPU_OPERATOR_COST, qual_cost};
    let mut calls: Vec<(u32, String)> = Vec::new();
    let mut states: Vec<(u32, String)> = Vec::new();
    let (mut per_row, mut per_group) = (0.0, 0.0);
    for a in aggs {
        let inputs = format!("{:?}|{:?}|{}|{:?}|{:?}", a.args, a.filter, a.distinct, a.order_by, a.direct);
        let oid = a.def.sig.oid;
        let call = (oid, inputs.clone());
        if calls.contains(&call) {
            continue;
        }
        calls.push(call);
        let support = if a.user.is_none() { agg_support(oid) } else { None };
        let [finalfn, _, serialfn, deserialfn] = support.unwrap_or_default();
        let has_final = match &a.user {
            Some(u) => u.final_.is_some(),
            None => finalfn != 0,
        };
        // (get_func_cost of the final and transition functions: a user aggregate's are its
        // functions' procost, 100 for a SQL or PL one.)
        if split != AggSplit::Partial && has_final {
            per_group += match &a.user {
                Some(u) => u.final_cost,
                None => CPU_OPERATOR_COST,
            };
        }
        per_group += a.direct.iter().map(qual_cost).sum::<f64>();
        // (The transition state, unless an earlier call's is shared: find_compatible_trans,
        // the same transition function, initial value and inputs.)
        if let Some(k) = state_key(a, inputs) {
            if states.contains(&k) {
                continue;
            }
            states.push(k);
        }
        per_row += match &a.user {
            Some(u) => u.trans_cost,
            None => CPU_OPERATOR_COST,
        };
        match split {
            AggSplit::Final => {
                if deserialfn != 0 {
                    per_row += CPU_OPERATOR_COST;
                }
            }
            _ => {
                per_row += a.args.iter().map(qual_cost).sum::<f64>();
                per_row += a.filter.as_ref().map_or(0.0, qual_cost);
                if split == AggSplit::Partial && serialfn != 0 {
                    per_group += CPU_OPERATOR_COST;
                }
            }
        }
    }
    (per_row, per_group)
}

/// get_agg_clause_costs' transition space of an aggregate call: nothing for a state passed
/// by value; an internal state's declared size (ALLOCSET_DEFAULT_INITSIZE without one);
/// any other by-reference state's average width (the declared one, else get_typavgwidth
/// of the state type, with the argument's type modifier when the state is of the
/// argument's type, as min and max are), MAXALIGNed, and two pointers of palloc overhead.
pub fn agg_call_space(a: &crate::sql::plan::AggCall) -> f64 {
    let oid = a.def.sig.oid;
    let Some(&(trans_type, declared)) = agg_trans_types().get(&oid).filter(|_| a.user.is_none()) else {
        return agg_trans_space(oid);
    };
    // (A polymorphic state type is the argument's. exprTypmod reads the argument's
    // expression: a relabeling to the aggregate's declared type over it has dropped the
    // modifier.)
    let mut written = a.args.first();
    while let Some(crate::sql::expr::Expr::Cast(x, from, to, _)) = written
        && from.same_base(to)
        && to.typmod() < 0
    {
        written = Some(x);
    }
    let written = written.map(|e| e.ty());
    let arg = match (&written, a.arg_types.first()) {
        (Some(w), Some(t)) if w.same_base(t) && w.typmod() >= 0 => Some(w),
        (_, t) => t,
    };
    let of_arg = arg.filter(|t| {
        t.oid() == trans_type || matches!(trans_type, 2276 | 2277 | 2283 | 2776 | 3500 | 3831 | 4537 | 5077 | 5078 | 5079 | 5080 | 4538)
    });
    if trans_type == 2281 || of_arg.is_none() && agg_trans_space(oid) == 0.0 {
        return agg_trans_space(oid);
    }
    let width = match of_arg {
        Some(t) if t.by_value() => return 0.0,
        _ if declared > 0.0 => declared,
        Some(t) => crate::sql::costs::type_width(t) as f64,
        None => agg_trans_space(oid),
    };
    (width / 8.0).ceil() * 8.0 + 16.0
}

/// pg_aggregate's aggtranstype and aggtransspace by aggregate.
/// The width of a built-in aggregate's partial state as a Partial Aggregate returns it, where
/// the state is an array or an internal one serialized to bytea (get_typavgwidth's 32 for a
/// varlena without statistics); None: a state of its own fixed type.
pub(crate) fn partial_state_width(a: &crate::sql::plan::AggCall) -> Option<u32> {
    if a.user.is_some() {
        return None;
    }
    let (ty, _) = agg_trans_types().get(&a.def.sig.oid)?;
    // (internal; the float8, int8, numeric and interval arrays the averages keep.)
    matches!(*ty, 2281 | 1022 | 1016 | 1231 | 1187).then_some(32)
}

fn agg_trans_types() -> &'static std::collections::HashMap<u32, (u32, f64)> {
    static MAP: std::sync::OnceLock<std::collections::HashMap<u32, (u32, f64)>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        include_str!("../../catalog/data/pg_aggregate.tsv")
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                let oid = f.first()?.parse::<u32>().ok()?;
                Some((oid, (f.get(16)?.parse::<u32>().unwrap_or(0), f.get(17)?.parse::<f64>().unwrap_or(0.0))))
            })
            .collect()
    })
}

/// A transition state's width as `agg_call_space` counts it, by the aggregate alone (the
/// state type's own width, without the palloc overhead): what a state of an aggregate not
/// modelled otherwise is taken to allocate (`agg_state_chunks`).
pub fn agg_trans_space(oid: u32) -> f64 {
    static MAP: std::sync::OnceLock<std::collections::HashMap<u32, f64>> =
        std::sync::OnceLock::new();
    let m = MAP.get_or_init(|| {
        include_str!("../../catalog/data/pg_aggregate.tsv")
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                let oid = f.first()?.parse::<u32>().ok()?;
                let trans_type = f.get(16)?.parse::<u32>().unwrap_or(0);
                let space = f.get(17)?.parse::<f64>().unwrap_or(0.0);
                // Pass-by-value state types: bool, "char", int8, int2, int4, oid, float4,
                // float8, money, date, time, timestamp, timestamptz.
                let byval = matches!(
                    trans_type,
                    16 | 18 | 20 | 21 | 23 | 26 | 700 | 701 | 790 | 1082 | 1083 | 1114 | 1184
                );
                let width = if byval {
                    0.0
                } else if space > 0.0 {
                    space
                } else if trans_type == 2281 {
                    8192.0
                } else {
                    match trans_type {
                        // Fixed-size by-reference types: name, interval, timetz, uuid…
                        19 => 64.0,
                        1186 => 16.0,
                        1266 => 12.0,
                        2950 => 16.0,
                        600 => 16.0,
                        _ => 32.0,
                    }
                };
                Some((oid, (width / 8.0_f64).ceil() * 8.0))
            })
            .collect()
    });
    m.get(&oid).copied().unwrap_or(0.0)
}
