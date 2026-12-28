//! SELECT ... FOR UPDATE / SHARE: the rows a query level returns are locked once, at the
//! level's top (grouping_planner's LockRows, under its LIMIT), after its joins and quals,
//! not as its scans read them. Every table of the level gets a row mark
//! (preprocess_rowmarks): the locked ones take their lock, the others are ROW_MARK_REFERENCE,
//! re-read only to recheck a row a concurrent update changed (EvalPlanQual). Each scan of the
//! level returns its row's storage key (its ctid) up the plan for it.

use crate::catalog::Table;
use crate::sql::expr::Expr;
use crate::sql::plan::{JoinKind, LockMark, Plan, RowMark, ScanPlan, SortKey, Wait};
use crate::types::DataType;
use std::sync::Arc;

/// One row mark while the keys go up.
struct Key {
    /// The key's position in the row.
    col: usize,
    /// The tables it covers (an inheritance tree's members).
    tables: Vec<Arc<Table>>,
    lock: Option<(RowMark, Wait)>,
    /// The relation's place in the range table (its first member's).
    rti: usize,
    /// A locked relation's place in the level's locks (`ScanPlan::lock_order`).
    order: u32,
    /// `Adds::Copies`: where the source's columns are, and the flags of the outer joins' nullable sides it is on.
    copy: Vec<usize>,
    flags: Vec<usize>,
    /// Its scan returned its key before.
    keyed: bool,
}

impl Key {
    /// The key of a source's rows as a projection carries it: its columns added to `out` (those there already
    /// aren't), of a row of `types`.
    fn carried(self, out: &mut Vec<Expr>, types: &[DataType]) -> Key {
        let mut add = |c: usize| {
            let there = out.iter().position(|e| matches!(e, Expr::Col(i, _) if *i == c));
            there.unwrap_or_else(|| {
                out.push(Expr::Col(c, types.get(c).cloned().unwrap_or(DataType::Unknown)));
                out.len() - 1
            })
        };
        Key { copy: self.copy.iter().map(|&c| add(c)).collect(), flags: self.flags.iter().map(|&c| add(c)).collect(), ..self }
    }

    fn shifted(self, by: usize) -> Key {
        let all = |v: Vec<usize>| v.into_iter().map(|c| c + by).collect();
        Key { col: by + self.col, copy: all(self.copy), flags: all(self.flags), ..self }
    }
}

thread_local! {
    /// While `with_copies` makes a plan: its nodes, each with the one it was made of.
    static MADE: std::cell::RefCell<Option<Vec<(usize, usize)>>> = const { std::cell::RefCell::new(None) };
}

/// Node `new`, made of `was`.
fn made(was: &Arc<Plan>, new: Plan) -> Arc<Plan> {
    let new = Arc::new(new);
    MADE.with_borrow_mut(|m| {
        let Some(m) = m else { return };
        m.push((Arc::as_ptr(&new) as usize, Arc::as_ptr(was) as usize));
        // (What a scan's filter removes is counted by its `ScanPlan`.)
        if let (Plan::Scan(n), Plan::Scan(w)) = (&*new, &**was) {
            m.push((&**n as *const ScanPlan as usize, &**w as *const ScanPlan as usize));
        }
    });
    new
}

/// What `key` takes up a level's plan.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Adds {
    /// Each table's row's key (its row mark).
    #[default]
    Keys,
    /// The whole row of each source of no table's rows (ROW_MARK_COPY), for EvalPlanQual: `with_copies`.
    Copies,
    /// Both, and those of its semi joins' inner sides too: `with_rows`.
    Rows,
}

/// A UNION ALL, in FROM or of an IN: PostgreSQL merges its arms into the query without a mark (pull_up_simple_union_all), and a recheck
/// reads them again whole.
fn union_all(p: &Plan) -> bool {
    match p {
        Plan::Append { inh: None, pw: None, .. } => true,
        Plan::SetOp { kind, all, .. } => *all && *kind == crate::sql::plan::SetOpKind::Union,
        Plan::Barrier { input, secure: false, .. } | Plan::Project { input, .. } => union_all(input),
        _ => false,
    }
}

/// Whether `p` is a source of no table's rows to a level `key` goes through with `adds`: it isn't looked into.
fn opaque(p: &Plan, adds: Adds) -> bool {
    match p {
        p if adds == Adds::Rows && union_all(p) => false,
        Plan::Values { .. }
        | Plan::FunctionScan { .. }
        | Plan::PlCall { .. }
        | Plan::SysScan { .. }
        | Plan::Barrier { .. }
        | Plan::CteScan { .. }
        | Plan::WorkScan { .. }
        | Plan::EnrScan { .. } => true,
        // (UNION, INTERSECT, EXCEPT: a subquery. A UNION ALL is merged into the query: `union_all`.)
        Plan::SetOp { kind, all, .. } => !(*all && *kind == crate::sql::plan::SetOpKind::Union),
        Plan::One
        | Plan::Empty { .. }
        | Plan::Scan(_)
        | Plan::Filter { .. }
        | Plan::Project { .. }
        | Plan::ProjectSet { .. }
        | Plan::Sort { .. }
        | Plan::Limit { .. }
        | Plan::Context { .. }
        | Plan::With { .. }
        | Plan::Append { inh: Some(_), .. }
        | Plan::Join { .. }
        | Plan::Foreign(_) => false,
        // (A semi join's inner side made unique, a UNION ALL pulled up, ...)
        _ => adds == Adds::Rows,
    }
}

/// A plan with its relations' keys added: the plan, its old output positions' new ones, and
/// the keys (in the level's order: left to right).
type Keyed = (Plan, Vec<usize>, Vec<Key>);

thread_local! {
    /// Planning a query level whose only lock is one pushed down from the level above
    /// (no hasForUpdate): its row marks are that level's (pulled up) or locked when that
    /// level plans it as a subquery apart, not here.
    pub(crate) static PUSHED_LEVEL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Planning a query level with a locking clause of its own (hasForUpdate): it has row
    /// marks however its locks went (into FROM subqueries planned apart, whose whole rows it
    /// then marks), so it gets a LockRows (grouping_planner's `if (parse->rowMarks)`).
    pub(crate) static OWN_LOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Planning a sub-select whose tables and conditions a level with row marks takes in (an UPDATE's, DELETE's or MERGE's,
    /// or one that locks rows): its relations are marked as that level's, before it is planned with them.
    pub(crate) static MARKED_LEVEL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The level's plan with a LockRows at its top (below its LIMITs) when its scans have row
/// marks and the plan's shape lets the keys go up; else as it is (each locked scan then
/// locks the rows it returns).
pub(super) fn hoist(plan: &mut Plan) {
    hoist_with(plan, OWN_LOCK.get());
}

fn hoist_with(plan: &mut Plan, own: bool) {
    if PUSHED_LEVEL.get() {
        return;
    }
    // (A subquery planned apart, locked by its own clause or one pushed into it, is a level
    // of its own: its LockRows at its top, under the Subquery Scan.)
    // (Only down to such a subquery: the nodes on the way are made the plan's own.)
    fn wants(p: &Plan) -> bool {
        match p {
            Plan::Barrier { input, .. } => has_marks(input) || wants(input),
            Plan::LockRows { .. } => false,
            _ => crate::sql::explain::plan_inputs(p).into_iter().any(|c| wants(c)),
        }
    }
    fn apart(p: &mut Plan) {
        match p {
            Plan::Barrier { input, .. } => hoist_with(Arc::make_mut(input), false),
            _ => {
                for c in crate::sql::explain::plan_inputs_mut(p) {
                    if wants(c) {
                        apart(Arc::make_mut(c));
                    }
                }
            }
        }
    }
    if wants(plan) {
        apart(plan);
    }
    hoist_level(plan, own);
}

/// `own`: the level has a locking clause of its own (`OWN_LOCK`).
fn hoist_level(plan: &mut Plan, own: bool) {
    if let Plan::Limit { input, .. } = plan {
        return hoist_level(Arc::make_mut(input), own);
    }
    // (The projection dropping the resjunk columns the level carries, its sort keys, isn't
    // a plan node: the LockRows below it returns them too.)
    if let Plan::Project { input, exprs } = plan
        && exprs.len() < crate::sql::binder::plan_width(input)
        && exprs.iter().enumerate().all(|(i, e)| matches!(e, Expr::Col(j, _) if *j == i))
    {
        return hoist_level(Arc::make_mut(input), own);
    }
    // (A level locking only FROM subqueries planned apart, which lock their own rows: its
    // LockRows locks nothing, its marks those subqueries' whole rows and its tables' ctids,
    // preprocess_rowmarks's ROW_MARK_COPY / ROW_MARK_REFERENCE.)
    let copies = own && {
        let (mut semi, mut copies) = (Vec::new(), Vec::new());
        crate::sql::explain::level_marks(plan, false, false, &mut semi, &mut copies);
        copies.iter().any(|(_, c)| matches!(c, Plan::Barrier { .. }))
    };
    if !has_marks(plan) && !copies {
        return;
    }
    let Some((keyed, map, keys)) = key(plan, Adds::Keys) else {
        return;
    };
    if keys.iter().all(|k| k.lock.is_none()) && !copies {
        return;
    }
    let w = crate::sql::binder::plan_width(plan);
    // The row marks' columns as preprocess_rowmarks orders them (the target list's resjunk
    // ctids): the locked relations' in the order the locking clauses name them (the
    // query's own, then a pulled-up subquery's, whose rowMarks pull_up_simple_subquery
    // appends), then the others' in range table order.
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.sort_by_key(|&j| {
        let k = &keys[j];
        let locked = k.lock.map(|_| (k.rti >> 40, k.order));
        (k.lock.is_none(), locked, k.rti)
    });
    // (The level's columns, then the keys in that order.)
    let out: Vec<usize> = (0..w)
        .map(|i| map.get(i).copied().unwrap_or(i))
        .chain(order.iter().map(|&j| keys[j].col))
        .collect();
    let n = crate::sql::binder::plan_width(&keyed);
    let input = if n == out.len() && out.iter().enumerate().all(|(i, c)| *c == i) {
        keyed
    } else if let Plan::Project { input, exprs } = keyed {
        // (The projection computing the level's target list computes them so.)
        Plan::Project {
            input,
            exprs: out.iter().map(|&c| exprs[c].clone()).collect(),
        }
    } else {
        let types = super::analyzejoins::col_types(&keyed);
        Plan::Project {
            input: Arc::new(keyed),
            exprs: out
                .iter()
                .map(|&c| Expr::Col(c, types.get(c).cloned().unwrap_or(DataType::Unknown)))
                .collect(),
        }
    };
    let marks = keys
        .into_iter()
        .enumerate()
        .map(|(j, k)| LockMark {
            col: w + order.iter().position(|&o| o == j).unwrap_or(j),
            tables: k.tables,
            lock: k.lock,
            rti: crate::sql::plan::Rti(k.rti),
        })
        .collect();
    *plan = Plan::LockRows {
        input: Arc::new(input),
        marks: Arc::new(marks),
        width: w,
    };
}

/// `f` of each query level under `p` that is planned apart: what a level's planner drops of a plan it drops in those too,
/// so it has to know their marks.
fn nested_levels(p: &Plan, f: &mut dyn FnMut(&Plan)) {
    if let Plan::With { ctes, .. } = p {
        ctes.iter().for_each(|(_, c)| nested_levels(c, f));
    }
    for c in crate::sql::explain::plan_inputs(p) {
        if matches!(p, Plan::Barrier { .. }) {
            f(c);
        }
        nested_levels(c, f);
    }
}

/// The range table indexes of the scans whose rows a row mark will re-read by key
/// (ROW_MARK_REFERENCE, preprocess_rowmarks): an UPDATE / DELETE / MERGE's relations other
/// than its target, and a locking level's relations it doesn't lock. They return their ctid,
/// so no index-only scan reads them.
pub(super) fn referenced(plan: &Plan) -> std::collections::HashSet<usize> {
    // (A level's scans, not a subquery's planned apart.)
    fn level(p: &Plan, out: &mut std::collections::HashSet<usize>) {
        match p {
            Plan::Scan(s) => {
                if !s.with_key && s.mark.is_none() && s.rti.0 != 0 {
                    out.insert(s.rti.0);
                }
            }
            Plan::Barrier { .. } | Plan::With { .. } | Plan::CteScan { .. } | Plan::LockRows { .. } => {}
            p => crate::sql::explain::plan_inputs(p).into_iter().for_each(|c| level(c, out)),
        }
    }
    fn go(p: &Plan, out: &mut std::collections::HashSet<usize>) {
        match p {
            Plan::Update(u) => level(&u.source, out),
            Plan::Delete(d) => level(&d.source, out),
            Plan::Merge(m) => level(&m.source, out),
            Plan::With { ctes, body, .. } => {
                ctes.iter().for_each(|(_, c)| go(c, out));
                go(body, out);
            }
            Plan::Append { inputs, inh: None, .. } => inputs.iter().for_each(|i| go(i, out)),
            Plan::Limit { input, .. } | Plan::Project { input, .. } | Plan::Context { input, .. } => go(input, out),
            Plan::LockRows { input, .. } => level(input, out),
            p if has_marks(p) => level(p, out),
            _ => {}
        }
    }
    let mut out = std::collections::HashSet::new();
    if MARKED_LEVEL.get() {
        level(plan, &mut out);
    }
    go(plan, &mut out);
    nested_levels(plan, &mut |p| go(p, &mut out));
    out
}

/// The range table indexes of the level's sources of no table's rows that get a whole-row
/// mark (ROW_MARK_COPY, preprocess_rowmarks): a FROM subquery planned apart, a function,
/// VALUES, a CTE, of an UPDATE / DELETE / MERGE (not a subquery holding the target: a view
/// written through) or a locking level. Their whole row
/// goes up the plan (preprocess_targetlist), so the paths count its width
/// (set_rel_width) and a subquery's scan of it is no trivial one.
pub(super) fn copied(plan: &Plan) -> std::collections::HashSet<usize> {
    fn level(p: &Plan, dml: bool, out: &mut std::collections::HashSet<usize>) {
        match p {
            Plan::Barrier { rti, alias, .. } => {
                let holds_target = dml && crate::sql::explain::plan_inputs(p).into_iter().any(|c| has_key(c));
                if rti.0 != 0 && !alias.is_empty() && !holds_target {
                    out.insert(rti.0);
                }
            }
            Plan::FunctionScan { rti, .. } | Plan::Values { rti, .. } | Plan::CteScan { rti, .. } => {
                if rti.0 != 0 {
                    out.insert(rti.0);
                }
            }
            Plan::Scan(_) | Plan::LockRows { .. } => {}
            // (A pulled-up sublink's relations are in the join tree, get_relids_in_jointree: marked too.)
            p => crate::sql::explain::plan_inputs(p).into_iter().for_each(|c| level(c, dml, out)),
        }
    }
    fn has_key(p: &Plan) -> bool {
        match p {
            Plan::Scan(s) => s.with_key,
            // (The keys of a locking level of its own are for its locks: the target isn't there.)
            Plan::LockRows { .. } => false,
            p => crate::sql::explain::plan_inputs(p).into_iter().any(|c| has_key(c)),
        }
    }
    fn go(p: &Plan, top: bool, out: &mut std::collections::HashSet<usize>) {
        match p {
            Plan::Update(u) if !matches!(&*u.source, Plan::Scan(_)) => level(&u.source, true, out),
            Plan::Delete(d) if !matches!(&*d.source, Plan::Scan(_)) => level(&d.source, true, out),
            Plan::Merge(m) => level(&m.source, true, out),
            Plan::With { ctes, body, .. } => {
                ctes.iter().for_each(|(_, c)| go(c, top, out));
                go(body, top, out);
            }
            Plan::Append { inputs, inh: None, .. } => inputs.iter().for_each(|i| go(i, top, out)),
            Plan::Limit { input, .. } | Plan::Project { input, .. } | Plan::Context { input, .. } => go(input, top, out),
            // (A level whose LockRows was placed before.)
            Plan::LockRows { input, .. } => level(input, false, out),
            // (The flags are of the level being planned.)
            p if !(top && PUSHED_LEVEL.get()) && (top && OWN_LOCK.get() || has_marks(p)) => level(p, false, out),
            _ => {}
        }
    }
    let mut out = std::collections::HashSet::new();
    if MARKED_LEVEL.get() {
        level(plan, true, &mut out);
    }
    go(plan, true, &mut out);
    nested_levels(plan, &mut |p| go(p, false, &mut out));
    out
}

/// One source of a level that is no table: where its row is in the level's.
struct RowCopy {
    cols: Vec<usize>,
    flags: Vec<usize>,
}

/// A level's sources that are no tables (`with_copies`, `with_rows`).
#[derive(Default)]
pub struct Copies {
    rows: Vec<RowCopy>,
    adds: Adds,
    /// The plan's nodes, each with the one of the plan it was made of: EXPLAIN ANALYZE counts it as that.
    pub nodes: Vec<(usize, usize)>,
}

/// The plans `with_copies` made last in a session, with those they were made of: a prepared statement's is made once.
#[derive(Default)]
pub struct KeptCopies(Vec<(Arc<Plan>, Arc<Plan>, Arc<Copies>)>);

impl KeptCopies {
    /// `input` with its copies. None: it is run as it is.
    pub fn of(&mut self, input: &Arc<Plan>) -> Option<(Arc<Plan>, Arc<Copies>)> {
        if !copies_any(input) {
            return None;
        }
        // (The plan itself: held here, so that no other is where it was.)
        if let Some((_, p, c)) = self.0.iter().find(|k| Arc::ptr_eq(&k.0, input)) {
            return Some((p.clone(), c.clone()));
        }
        let (p, c) = with_copies(input)?;
        let c = Arc::new(c);
        if self.0.len() >= 8 {
            self.0.remove(0);
        }
        self.0.push((input.clone(), p.clone(), c.clone()));
        Some((p, c))
    }
}

/// Whether the level has a source that is no table, whose rows `with_copies` carries. (Looked at each time the plan is
/// opened: nothing is made.)
fn copies_any(p: &Plan) -> bool {
    match p {
        p if opaque(p, Adds::Copies) => crate::sql::binder::plan_width(p) > 0,
        Plan::Join { kind, left, right, .. } => copies_any(left) || !matches!(kind, JoinKind::Semi | JoinKind::Anti) && copies_any(right),
        Plan::Filter { input, .. }
        | Plan::Project { input, .. }
        | Plan::ProjectSet { input, .. }
        | Plan::Sort { input, .. }
        | Plan::Limit { input, .. }
        | Plan::Context { input, .. }
        | Plan::With { body: input, .. } => copies_any(input),
        _ => false,
    }
}

/// Where a plan's own columns, and the rows it joined, are in the row it gives `with_rows`.
pub struct RowMarks {
    /// Its own columns.
    map: Vec<usize>,
    /// Each table's row's key, in the order of `level_scans`; whether it had one before (its row is given).
    tables: Vec<(usize, bool)>,
    pub copies: Copies,
}

impl RowMarks {
    pub fn column(&self, c: usize) -> Option<usize> {
        self.map.get(c).copied()
    }

    /// A test for each table: the next of `own` for one that had its key before, else `of` its key's column.
    pub fn tests(&self, own: &[crate::exec::epq::Test], of: impl Fn(usize) -> crate::exec::epq::Test) -> Vec<crate::exec::epq::Test> {
        let mut own = own.iter();
        self.tables.iter().map(|&(col, had)| had.then(|| own.next().cloned()).flatten().unwrap_or_else(|| of(col))).collect()
    }
}

/// `plan` returning the key of every table's row it joins and the whole rows of the other sources, for EvalPlanQual:
/// those of its semi joins' inner sides too (which may find several: a row for each). None: a node of it isn't one they
/// go up through.
pub fn with_rows(plan: &Plan) -> Option<(Plan, RowMarks)> {
    let (p, map, keys) = key(plan, Adds::Rows)?;
    let (copies, tables): (Vec<Key>, Vec<Key>) = keys.into_iter().partition(|k| !k.copy.is_empty());
    let rows = copies.into_iter().map(|k| RowCopy { cols: k.copy, flags: k.flags }).collect();
    let marks = RowMarks { map, tables: tables.into_iter().map(|k| (k.col, k.keyed)).collect(), copies: Copies { rows, adds: Adds::Rows, nodes: Vec::new() } };
    Some((p, marks))
}

/// Whether a sub-select of the level's WHERE clause was made a join of it (pull_up_sublinks).
pub fn pulled_up(source: &Plan) -> bool {
    fn unique(p: &Plan) -> bool {
        matches!(p, Plan::Distinct { .. }) || matches!(p, Plan::Project { input, .. } if unique(input))
    }
    match source {
        Plan::Join { kind: JoinKind::Semi, .. } => true,
        Plan::Join { left, right, .. } => [left, right].into_iter().any(|p| unique(p) || pulled_up(p)),
        Plan::Filter { input, .. } | Plan::Project { input, .. } | Plan::Sort { input, .. } | Plan::Context { input, .. } => pulled_up(input),
        Plan::With { body, .. } => pulled_up(body),
        _ => false,
    }
}

/// Whether a plan locks the rows it reads (FOR UPDATE / SHARE), at any level.
pub fn locks_rows(p: &Plan) -> bool {
    matches!(p, Plan::LockRows { .. }) || matches!(p, Plan::Scan(s) if s.mark.is_some()) || crate::sql::explain::plan_inputs(p).into_iter().any(|c| locks_rows(c))
}

/// The input of a LockRows with the rows of the level's sources that are no tables (VALUES, a function, a CTE, a
/// subquery planned apart) after its own columns: PostgreSQL's ROW_MARK_COPY, which EvalPlanQual joins a changed
/// row with again (`pinned`). Made when the plan is opened, so that the plan shown is the plan. None: there is no
/// such source, or the keys didn't go up either.
fn with_copies(input: &Arc<Plan>) -> Option<(Arc<Plan>, Copies)> {
    MADE.set(Some(Vec::new()));
    let r = copied_up(input);
    let nodes = MADE.take().unwrap_or_default();
    r.map(|(p, c)| (p, Copies { nodes, ..c }))
}

fn copied_up(input: &Arc<Plan>) -> Option<(Arc<Plan>, Copies)> {
    let w = crate::sql::binder::plan_width(input);
    let (p, map, keys) = key(input, Adds::Copies)?;
    if keys.is_empty() {
        return None;
    }
    let types = super::analyzejoins::col_types(&p);
    let mut exprs: Vec<Expr> = (map.iter().take(w)).map(|&c| Expr::Col(c, types.get(c).cloned().unwrap_or(DataType::Unknown))).collect();
    let rows = keys.into_iter().map(|k| k.carried(&mut exprs, &types)).map(|k| RowCopy { cols: k.copy, flags: k.flags }).collect();
    let p = match p {
        p if exprs.len() == types.len() && exprs.iter().enumerate().all(|(i, e)| matches!(e, Expr::Col(c, _) if *c == i)) => made(input, p),
        // (One projection, not two.)
        Plan::Project { input: under, exprs: below } => {
            let of = |e: &Expr| match e {
                Expr::Col(c, _) => below[*c].clone(),
                e => e.clone(),
            };
            made(input, Plan::Project { input: under, exprs: exprs.iter().map(of).collect() })
        }
        p => Arc::new(Plan::Project { input: made(input, p), exprs }),
    };
    Some((p, Copies { rows, adds: Adds::Copies, nodes: Vec::new() }))
}

/// `plan` (of `with_copies` or `with_rows`) with each of those sources giving the one row it gave for `row`, or none. The level's
/// CTEs are those running: a WITH isn't run again.
pub fn pinned(plan: &Plan, copies: &Copies, row: &[crate::types::Value]) -> Plan {
    fn go(p: &Plan, adds: Adds, copies: &mut std::slice::Iter<'_, RowCopy>, row: &[crate::types::Value]) -> Plan {
        match p {
            p if adds == Adds::Rows && union_all(p) => p.clone(),
            p if opaque(p, adds) => {
                let ncols = crate::sql::binder::plan_width(p);
                let Some(c) = (ncols > 0).then(|| copies.next()).flatten() else { return p.clone() };
                let there = c.flags.iter().all(|&f| row[f] == crate::types::Value::Bool(true));
                if !there {
                    return Plan::Empty { ncols, cols: None, info: None };
                }
                let types = super::analyzejoins::col_types(p);
                let one = c.cols.iter().zip(types).map(|(&c, t)| Expr::Const(row[c].clone(), t)).collect();
                Plan::Values { rows: vec![one], ncols, rti: Default::default() }
            }
            Plan::With { body, .. } => go(body, adds, copies, row),
            Plan::Join { kind, left, right, .. } => {
                let l = go(left, adds, copies, row);
                let r = (!matches!(kind, JoinKind::Semi | JoinKind::Anti)).then(|| go(right, adds, copies, row));
                let mut p = p.clone();
                if let Plan::Join { left, right, .. } = &mut p {
                    *left = Arc::new(l);
                    if let Some(r) = r {
                        *right = Arc::new(r);
                    }
                }
                p
            }
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::ProjectSet { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Limit { input, .. }
            | Plan::Context { input, .. } => {
                let i = go(input, adds, copies, row);
                let mut p = p.clone();
                if let Some(c) = crate::sql::explain::plan_inputs_mut(&mut p).into_iter().next() {
                    *c = Arc::new(i);
                }
                p
            }
            p => p.clone(),
        }
    }
    go(plan, copies.adds, &mut copies.rows.iter(), row)
}

/// Whether a scan of this query level (not of a subquery planned apart) has a row mark.
/// An IN's sub-select over a UNION ALL of its FROM: a level of its own here (`ANY_subquery`), in PostgreSQL pulled up, so that the
/// UNION ALL is one of the statement's relations.
pub(super) fn taken_in(p: &Plan) -> bool {
    fn union_all(p: &Plan) -> bool {
        match p {
            Plan::Project { input, .. } | Plan::Filter { input, .. } => union_all(input),
            Plan::Append { inh: None, pw: None, alias: Some(a), .. } => !a.starts_with("*SELECT*"),
            _ => false,
        }
    }
    matches!(p, Plan::Barrier { input, alias, secure: false, .. } if alias == "ANY_subquery" && union_all(input))
}

/// Whether the relations of the query level `p` have row marks (preprocess_rowmarks), as `referenced` and `copied` find them.
/// `top`: it is the level being planned, which the flags are of.
pub(super) fn level_marked(p: &Plan, top: bool) -> bool {
    match p {
        Plan::Update(_) | Plan::Delete(_) | Plan::Merge(_) | Plan::LockRows { .. } => true,
        Plan::Limit { input, .. } | Plan::Project { input, .. } | Plan::Context { input, .. } | Plan::With { body: input, .. } => {
            level_marked(input, top)
        }
        p => top && (MARKED_LEVEL.get() || OWN_LOCK.get() && !PUSHED_LEVEL.get()) || !(top && PUSHED_LEVEL.get()) && has_marks(p),
    }
}

fn has_marks(p: &Plan) -> bool {
    match p {
        Plan::Scan(s) => s.mark.is_some(),
        Plan::Filter { input, .. }
        | Plan::Project { input, .. }
        | Plan::ProjectSet { input, .. }
        | Plan::Sort { input, .. }
        | Plan::Limit { input, .. }
        | Plan::Context { input, .. }
        | Plan::With { body: input, .. } => has_marks(input),
        Plan::Join { left, right, .. } => has_marks(left) || has_marks(right),
        Plan::Foreign(f) => f.outer.is_some() && f.scans.iter().any(|s| has_marks(s)),
        Plan::Append { inputs, inh: Some(_), .. } => inputs.iter().any(|i| has_marks(i)),
        _ => false,
    }
}

/// The level's table scans whose keys a LockRows reads, grouped by row mark (an inheritance
/// tree's members together), in the order `hoist` put their keys: what EvalPlanQual
/// substitutes its test rows into.
pub fn level_scans(p: &Plan) -> Vec<Vec<&ScanPlan>> {
    fn go<'p>(p: &'p Plan, out: &mut Vec<Vec<&'p ScanPlan>>) {
        match p {
            Plan::Scan(s) => {
                if s.with_key {
                    out.push(vec![s]);
                }
            }
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::ProjectSet { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Limit { input, .. }
            | Plan::Context { input, .. }
            | Plan::With { body: input, .. } => go(input, out),
            Plan::Join {
                kind, left, right, ..
            } => {
                go(left, out);
                if !matches!(kind, JoinKind::Semi | JoinKind::Anti) {
                    go(right, out);
                }
            }
            Plan::Append { inputs, inh: Some(_), .. } => {
                let mut members = Vec::new();
                for i in inputs {
                    let mut one = Vec::new();
                    go(i, &mut one);
                    members.extend(one.into_iter().flatten());
                }
                if !members.is_empty() {
                    out.push(members);
                }
            }
            // (A foreign join's marks are its bases' copies, in their order; a recheck runs
            // its outer plan, whose scans take them.)
            Plan::Foreign(f) => {
                if let Some(o) = &f.outer {
                    let mut inner = Vec::new();
                    go(o, &mut inner);
                    for s in &f.scans {
                        if let Plan::Scan(b) = &**s
                            && let Some(g) = inner.iter().find(|g| g.iter().any(|x| x.rti == b.rti))
                        {
                            out.push(g.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    go(p, &mut out);
    out
}

fn ident(n: usize) -> Vec<usize> {
    (0..n).collect()
}

fn remap(e: &Expr, map: &[usize]) -> Expr {
    e.clone().remap_cols(&|c| map.get(c).copied().unwrap_or(c))
}

fn remap_keys(keys: &[SortKey], map: &[usize]) -> Vec<SortKey> {
    keys.iter()
        .map(|k| SortKey {
            expr: remap(&k.expr, map),
            ..k.clone()
        })
        .collect()
}

/// Scan `s`, given its row's key just now: that goes before the system columns, which the scan's own expressions read
/// there too. And where its old output (`w` columns) is.
fn key_first(s: Box<ScanPlan>, w: usize) -> (Plan, Vec<usize>) {
    let (n, sys) = (s.table.columns.len(), s.sys);
    let map: Vec<usize> = (0..w).map(|c| if c >= n { c + 1 } else { c }).collect();
    let mut p = Plan::Scan(s);
    if sys {
        crate::sql::nodeexprs::node_exprs_mut(&mut p, &mut |e| *e = remap(e, &map));
    }
    (p, map)
}

/// `p` with every table scan of the level returning its row's key: None when some node's
/// shape isn't one the keys can go up through.
fn key(p: &Plan, adds: Adds) -> Option<Keyed> {
    let w = crate::sql::binder::plan_width(p);
    Some(match p {
        Plan::Scan(_) if adds == Adds::Copies => (p.clone(), ident(w), Vec::new()),
        Plan::Scan(s) if adds == Adds::Rows => {
            if s.current_of.is_some() || s.limit.is_some() {
                return None;
            }
            let n = s.table.columns.len();
            let keyed = s.with_key;
            let mut s = s.clone();
            s.with_key = true;
            if s.table.foreign.is_some() && !keyed {
                let mut f = s.fdw.as_deref().cloned().unwrap_or_default();
                f.copy_mark = true;
                s.fdw = Some(Arc::new(f));
            }
            let key = Key { col: n, tables: vec![s.table.clone()], lock: None, rti: s.rti.0, order: 0, copy: Vec::new(), flags: Vec::new(), keyed };
            if keyed {
                return Some((Plan::Scan(s), ident(w), vec![key]));
            }
            let (p, map) = key_first(s, w);
            (p, map, vec![key])
        }
        Plan::Scan(s) => {
            if s.with_key || s.current_of.is_some() || s.limit.is_some() {
                return None;
            }
            let mut s = s.clone();
            s.with_key = true;
            // (A foreign table's rows are locked by its remote query's locking clause
            // (postgres_fdw's deparseLockingClause): its scan keeps the lock too. Its row mark
            // is a copy of the whole row (ROW_MARK_COPY: no wrapper here chooses another), the
            // key column `exec::scan::copy_key`'s, which EvalPlanQual returns again.)
            let lock = if s.table.foreign.is_some() {
                let mut f = s.fdw.as_deref().cloned().unwrap_or_default();
                f.copy_mark = true;
                s.fdw = Some(Arc::new(f));
                s.mark
            } else {
                s.mark.take()
            };
            let n = s.table.columns.len();
            let key = Key {
                col: n,
                tables: vec![s.table.clone()],
                lock,
                rti: s.rti.0,
                order: s.lock_order,
                copy: Vec::new(),
                flags: Vec::new(),
                keyed: false,
            };
            let (p, map) = key_first(s, w);
            (p, map, vec![key])
        }
        Plan::One | Plan::Empty { .. } => (p.clone(), ident(w), Vec::new()),
        p if adds == Adds::Rows && union_all(p) => (p.clone(), ident(w), Vec::new()),
        // Sources of no table's rows (a subquery planned apart, a function, VALUES, a CTE): nothing to lock or
        // re-read; their rows as they were joined, to recheck a locked row beside.
        p if opaque(p, adds) => {
            let copy = Key { col: 0, tables: Vec::new(), lock: None, rti: 0, order: 0, copy: ident(w), flags: Vec::new(), keyed: false };
            (p.clone(), ident(w), if adds != Adds::Keys && w > 0 { vec![copy] } else { Vec::new() })
        }
        // A semi join's inner side unique-ified (create_unique_path; no DISTINCT of the level
        // itself takes a lock): like a semi join's inner side, its relations' reference marks
        // are nothing to lock (Postgres's HashAggregate carries their ctids through
        // ungrouped, for EvalPlanQual), so the level's rows are locked above the join.
        // (Grouped on some of its columns too, the inner side a join: the others are passed through.)
        Plan::Distinct { input, .. } if !has_marks(input) => (p.clone(), ident(w), Vec::new()),
        // A UNION ALL of FROM: nothing of it is locked (no locking clause may name it), so the level's rows are locked above its
        // join, only those joined. (A recheck reads it again whole: `union_all`.)
        Plan::Append { inputs, inh: None, pw: None, .. } if !inputs.iter().any(|i| has_marks(i)) => (p.clone(), ident(w), Vec::new()),
        Plan::SetOp { all: true, kind: crate::sql::plan::SetOpKind::Union, .. } => (p.clone(), ident(w), Vec::new()),
        Plan::Filter { input, pred } => {
            let (i, map, keys) = key(input, adds)?;
            let pred = remap(pred, &map);
            (Plan::Filter { input: made(input, i), pred }, map, keys)
        }
        Plan::Context {
            input,
            frame,
            perms,
            volatile,
            scan,
            definer,
            folds,
            ..
        } => {
            let (i, map, keys) = key(input, adds)?;
            (
                // (Its rows now carry marks a plan bound again wouldn't: always this one.)
                Plan::Context {
                    input: made(input, i),
                    frame: frame.clone(),
                    perms: perms.clone(),
                    volatile: *volatile,
                    scan: *scan,
                    custom: None,
                    definer: *definer,
                    folds: folds.clone(),
                },
                map,
                keys,
            )
        }
        Plan::Project { input, exprs } => {
            let (i, map, keys) = key(input, adds)?;
            let mut out: Vec<Expr> = exprs.iter().map(|e| remap(e, &map)).collect();
            let n = out.len();
            let mut nkeys = Vec::with_capacity(keys.len());
            let types = if keys.iter().any(|k| !k.copy.is_empty()) { super::analyzejoins::col_types(&i) } else { Vec::new() };
            for k in keys {
                if !k.copy.is_empty() {
                    nkeys.push(k.carried(&mut out, &types));
                    continue;
                }
                out.push(Expr::Col(k.col, DataType::Bytea));
                nkeys.push(Key { col: out.len() - 1, ..k });
            }
            (
                Plan::Project {
                    input: made(input, i),
                    exprs: out,
                },
                ident(n),
                nkeys,
            )
        }
        Plan::ProjectSet { input, exprs, srfs } => {
            let (i, mut map, keys) = key(input, adds)?;
            // (What the functions return comes after the input's columns.)
            let (was, now) = (crate::sql::binder::plan_width(input), crate::sql::binder::plan_width(&i));
            map.extend(map.len()..was);
            map.extend((0..srfs.len()).map(|j| now + j));
            let mut out: Vec<Expr> = exprs.iter().map(|e| remap(e, &map)).collect();
            let srfs = srfs
                .iter()
                .map(|c| {
                    let mut c = c.clone();
                    c.args = c.args.iter().map(|a| remap(a, &map)).collect();
                    c
                })
                .collect();
            let n = out.len();
            let mut nkeys = Vec::with_capacity(keys.len());
            let types = if keys.iter().any(|k| !k.copy.is_empty()) { super::analyzejoins::col_types(&i) } else { Vec::new() };
            for k in keys {
                if !k.copy.is_empty() {
                    nkeys.push(k.carried(&mut out, &types));
                    continue;
                }
                out.push(Expr::Col(k.col, DataType::Bytea));
                nkeys.push(Key { col: out.len() - 1, ..k });
            }
            (
                Plan::ProjectSet {
                    input: made(input, i),
                    exprs: out,
                    srfs,
                },
                ident(n),
                nkeys,
            )
        }
        Plan::Sort { input, keys: sk } => {
            let (i, map, keys) = key(input, adds)?;
            (
                Plan::Sort {
                    input: made(input, i),
                    keys: remap_keys(sk, &map),
                },
                map,
                keys,
            )
        }
        Plan::Limit {
            input,
            limit,
            offset,
            with_ties,
            sorted,
        } => {
            let (i, map, keys) = key(input, adds)?;
            (
                Plan::Limit {
                    input: made(input, i),
                    limit: limit.clone(),
                    offset: offset.clone(),
                    with_ties: with_ties.as_ref().map(|k| remap_keys(k, &map)),
                    sorted: *sorted,
                },
                map,
                keys,
            )
        }
        // (The level's CTEs are those running.)
        Plan::With { body, .. } if adds == Adds::Rows => key(body, adds)?,
        Plan::With { ctes, body, names } => {
            let (b, map, keys) = key(body, adds)?;
            (
                Plan::With {
                    ctes: ctes.clone(),
                    body: made(body, b),
                    names: names.clone(),
                },
                map,
                keys,
            )
        }
        // An inheritance tree's scans: one row mark, each member keyed alike (a key names
        // its own table).
        Plan::Append { inh: Some(_), .. } if adds == Adds::Copies => (p.clone(), ident(w), Vec::new()),
        Plan::Append {
            inputs,
            inh: inh @ Some(_),
            ..
        } => {
            let mut members = Vec::with_capacity(inputs.len());
            for i in inputs {
                let (p, map, mut keys) = key(i, adds)?;
                if keys.len() != 1 {
                    return None;
                }
                members.push((i, p, map, keys.pop().unwrap()));
            }
            // (One row for them all: a parent's own scan has its key before the system columns read, a child's, behind the
            // projection to the parent's columns, after them. The columns as they were, then the key.)
            let same = members.windows(2).all(|m| m[0].2 == m[1].2 && m[0].3.col == m[1].3.col);
            let mut out = Vec::with_capacity(inputs.len());
            let mut first: Option<(Vec<usize>, Key)> = None;
            for (i, mut p, mut map, mut k) in members {
                if !same {
                    let types = super::analyzejoins::col_types(&p);
                    let mut exprs: Vec<Expr> = map.iter().take(w).map(|&c| Expr::Col(c, types.get(c).cloned().unwrap_or(DataType::Unknown))).collect();
                    exprs.push(Expr::Col(k.col, DataType::Bytea));
                    (map, k.col) = (ident(w), w);
                    p = Plan::Project { input: Arc::new(p), exprs };
                }
                match &mut first {
                    Some((m, f)) if *m != map || f.col != k.col || f.lock != k.lock => return None,
                    Some((_, f)) => {
                        f.tables.extend(k.tables);
                        f.rti = f.rti.min(k.rti);
                    }
                    None => first = Some((map, k)),
                }
                out.push(made(i, p));
            }
            let (map, k) = first?;
            (
                Plan::Append {
                    inputs: out,
                    inh: inh.clone(),
                    alias: None,
                    pw: None,
                    tree: None,
                },
                map,
                vec![k],
            )
        }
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
            // (The row a semi join finds has a mark as well. One that compares nothing with its other side, an EXISTS that reads the
            // statement's row alone, is a sub-plan in PostgreSQL: asked again.)
            let tied = cond.is_some() || hash.is_some() || !params.is_empty();
            let found = adds == Adds::Rows && *kind == JoinKind::Semi && tied;
            let semi = matches!(kind, JoinKind::Semi | JoinKind::Anti) && !found;
            let (l, lmap, lkeys) = key(left, adds)?;
            // (A semi / anti join returns no row of its inner side.)
            let (r, rmap, rkeys) = if semi {
                let n = crate::sql::binder::plan_width(right);
                ((**right).clone(), ident(n), Vec::new())
            } else {
                key(right, adds)?
            };
            // (Whether an outer join's nullable side was there: a column of it that is NULL doesn't say.)
            let flagged = |was: &Arc<Plan>, p: Plan, mut keys: Vec<Key>, nullable: bool| {
                if !nullable || keys.is_empty() || adds == Adds::Keys {
                    return (made(was, p), keys);
                }
                let types = super::analyzejoins::col_types(&p);
                let mut exprs: Vec<Expr> = types.into_iter().enumerate().map(|(i, t)| Expr::Col(i, t)).collect();
                keys.iter_mut().for_each(|k| k.flags.push(exprs.len()));
                exprs.push(Expr::bool(true));
                (Arc::new(Plan::Project { input: made(was, p), exprs }), keys)
            };
            let (l, lkeys) = flagged(left, l, lkeys, matches!(kind, JoinKind::Right | JoinKind::Full));
            let (r, rkeys) = flagged(right, r, rkeys, matches!(kind, JoinKind::Left | JoinKind::Full));
            let wl = crate::sql::binder::plan_width(&l);
            let wr = crate::sql::binder::plan_width(&r);
            let (nl, nr) = (*nleft, *nright);
            let comb: Vec<usize> = (0..nl + nr)
                .map(|c| {
                    if c < nl {
                        lmap.get(c).copied().unwrap_or(c)
                    } else {
                        wl + rmap.get(c - nl).copied().unwrap_or(c - nl)
                    }
                })
                .collect();
            let cond = cond.as_ref().map(|e| remap(e, &comb));
            let hash = hash.as_ref().map(|(a, b)| {
                (
                    a.iter().map(|e| remap(e, &lmap)).collect(),
                    b.iter().map(|e| remap(e, &rmap)).collect(),
                )
            });
            let params = params.iter().map(|e| remap(e, &lmap)).collect();
            let mut meta = meta.clone();
            meta.kept = meta.kept.iter().map(|c| comb.get(*c).copied().unwrap_or(*c)).collect();
            meta.pushed = meta.pushed.iter().map(|c| comb.get(*c).copied().unwrap_or(*c)).collect();
            if let Some(m) = &mut meta.memoize {
                m.keys = m.keys.iter().map(|e| remap(e, &lmap)).collect();
            }
            if found {
                (meta.semi, meta.swapped, meta.inner_unique) = (None, false, false);
            }
            let map: Vec<usize> = comb[..nl + if semi || found { 0 } else { nr }].to_vec();
            let mut keys = lkeys;
            keys.extend(rkeys.into_iter().map(|k| k.shifted(wl)));
            (
                Plan::Join {
                    kind: if found { JoinKind::Inner } else { *kind },
                    left: l,
                    right: r,
                    cond,
                    hash,
                    params,
                    nleft: wl,
                    nright: wr,
                    meta,
                },
                map,
                keys,
            )
        }
        // A foreign join with an outer plan (a level locking local relations too): every
        // base's whole row comes back as its mark's copy (ROW_MARK_COPY), placed by the
        // wrapper; the outer plan returns them alike, for EvalPlanQual.
        Plan::Foreign(_) if adds == Adds::Copies => (p.clone(), ident(w), Vec::new()),
        Plan::Foreign(_) if adds == Adds::Rows => return None,
        Plan::Foreign(f) if f.outer.is_some() => return key_foreign(f),
        _ => return None,
    })
}

#[inline(never)]
fn key_foreign(f: &crate::sql::plan::ForeignRel) -> Option<Keyed> {
    use crate::sql::plan::FDW_MARK_COL;
    let (private, out) = f.private.0.with_copy_marks(f)?;
    let (op, omap, okeys) = key(f.outer.as_deref()?, Adds::Keys)?;
    let types = super::analyzejoins::col_types(&op);
    let base = |k: usize| match f.scans.get(k).map(|s| &**s) {
        Some(Plan::Scan(s)) => Some(s),
        _ => None,
    };
    let mut keys = Vec::with_capacity(f.scans.len());
    let mut exprs = Vec::with_capacity(out.len());
    for (j, &g) in out.iter().enumerate() {
        if let Some(k) = g.checked_sub(FDW_MARK_COL).filter(|&k| k < f.scans.len()) {
            let s = base(k)?;
            let ok = okeys.iter().find(|x| x.rti == s.rti.0)?;
            exprs.push(Expr::Col(ok.col, DataType::Bytea));
            keys.push(Key {
                col: j,
                tables: vec![s.table.clone()],
                lock: s.mark,
                rti: s.rti.0,
                order: s.lock_order,
                copy: Vec::new(),
                flags: Vec::new(),
                keyed: false,
            });
        } else {
            let i = omap[f.out.iter().position(|&x| x == g)?];
            exprs.push(Expr::Col(i, types.get(i).cloned().unwrap_or(DataType::Unknown)));
        }
    }
    let map = f.out.iter().map(|g| out.iter().position(|x| x == g).unwrap_or(0)).collect();
    let mut fr = f.clone();
    fr.private = crate::sql::plan::FdwPrivate(private);
    fr.out = out;
    fr.outer = Some(Arc::new(Plan::Project { input: Arc::new(op), exprs }));
    Some((Plan::Foreign(Box::new(fr)), map, keys))
}

/// The lock of the first locked scan of the level under `p` (through its joins, appends and
/// FROM subqueries; not a semi or anti join's inner side, a sub-select's).
fn first_mark(p: &Plan) -> Option<RowMark> {
    match p {
        Plan::Scan(s) => s.mark.map(|m| m.0),
        Plan::Filter { input, .. }
        | Plan::Project { input, .. }
        | Plan::ProjectSet { input, .. }
        | Plan::Sort { input, .. }
        | Plan::Limit { input, .. }
        | Plan::Context { input, .. }
        | Plan::Barrier { input, .. }
        | Plan::With { body: input, .. } => first_mark(input),
        Plan::Join { kind, left, right, .. } => first_mark(left).or_else(|| {
            if matches!(kind, JoinKind::Semi | JoinKind::Anti) {
                None
            } else {
                first_mark(right)
            }
        }),
        Plan::Append { inputs, .. } => inputs.iter().find_map(|i| first_mark(i)),
        _ => None,
    }
}

/// make_outerjoininfo: the lock of a locked relation on the nullable side of one of the
/// level's outer joins (the plan as reduce_outer_joins leaves it), lower joins first.
pub(super) fn nullable_mark(p: &Plan) -> Option<RowMark> {
    match p {
        Plan::Filter { input, .. }
        | Plan::Project { input, .. }
        | Plan::ProjectSet { input, .. }
        | Plan::Sort { input, .. }
        | Plan::Limit { input, .. }
        | Plan::Context { input, .. }
        | Plan::Barrier { input, .. }
        | Plan::With { body: input, .. } => nullable_mark(input),
        Plan::Join { kind, left, right, .. } => {
            let inner = !matches!(kind, JoinKind::Semi | JoinKind::Anti);
            if let Some(m) = nullable_mark(left).or_else(|| inner.then(|| nullable_mark(right)).flatten()) {
                return Some(m);
            }
            match kind {
                JoinKind::Left => first_mark(right),
                JoinKind::Right => first_mark(left),
                JoinKind::Full => first_mark(left).or_else(|| first_mark(right)),
                _ => None,
            }
        }
        Plan::Append { inputs, .. } => inputs.iter().find_map(|i| nullable_mark(i)),
        _ => None,
    }
}
