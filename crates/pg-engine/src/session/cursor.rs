//! Cursors (portals): a query's executor and a position, as PostgreSQL's portals have. DECLARE
//! and PL/pgSQL OPEN only start the query: it runs as FETCH / MOVE pass over its rows, and
//! moving back over a row (SCROLL) evaluates its target list again, as PostgreSQL's executor
//! does. A query that writes runs to completion at the first FETCH, its rows then read from
//! a store; so do a holdable cursor's at COMMIT. They live in the session state so SQL
//! (DECLARE / FETCH / MOVE / CLOSE), PL/pgSQL (OPEN / FETCH / FOR over a cursor) and
//! `WHERE CURRENT OF` all see the same ones.

use crate::error::{Error, Result, code};
use crate::exec::{ExecCtx, Row};
use crate::sql::expr::Expr;
use crate::sql::plan::{OutCol, Plan};
use crate::types::{DataType, Value};
use pg_query::protobuf as pb;
use std::rc::Rc;
use std::sync::Arc;

/// FETCH ALL's count.
const FETCH_ALL: i64 = i64::MAX;

pub struct Cursor {
    pub cols: Arc<[OutCol]>,
    /// The rows the query produced so far: as returned, or (when its target list is
    /// evaluated each time a row is passed: `Lazy::project`) the rows under it. A cursor that
    /// streams (`streams`) keeps none it has passed: `rows[0]` is row `base` + 1.
    pub rows: Vec<Row>,
    /// How many of the query's first rows `rows` no longer has (`streams`).
    base: usize,
    /// An immutable plain scan may restart once to reach discarded rows. After that
    /// restart it keeps rows, so backward fetches never rescan each prefix.
    rerun: bool,
    /// Its rows are the query's as returned, not under a target list or qual evaluated as
    /// rows are passed, and it runs no writing query to completion: it may stream.
    plain: bool,
    /// A simply updatable cursor: its table and each row's storage key (`WHERE CURRENT OF`).
    pub keys: Option<(u32, Vec<Arc<[u8]>>)>,
    /// A streamed cursor keeps only the key at its current position.
    current_key: Option<Arc<[u8]>>,
    /// The executor's position: 0 = before the first row, k = on row k, rows.len()+1 = after
    /// the last (once the query is known to be done).
    pub pos: usize,
    /// The portal's row number (portalPos), and whether it is at the start / the end.
    portal_pos: u64,
    at_start: bool,
    at_end: bool,
    pub hold: bool,
    /// A holdable one whose transaction committed: later ones, and their rollbacks, leave it
    /// (its createSubid is invalid).
    pub held: bool,
    /// Read by a PL/pgSQL FOR loop: survives a COMMIT inside the loop.
    pub pinned: bool,
    pub scroll: bool,
    /// Its query is running (a FETCH, a COMMIT storing its rows): what the session has in its
    /// place meanwhile (`taken`).
    pub active: bool,
    /// It reads only (PORTAL_ONE_SELECT): not one a query writes for, nor a utility's.
    pub select: bool,
    /// The statement's text and when it was opened (pg_cursors).
    pub text: Rc<str>,
    pub created: i64,
    /// The query's executor, while it can still produce or re-evaluate rows (None: the
    /// rows are a store).
    pub lazy: Option<Box<Lazy>>,
    /// Read ahead: how many rows the query is asked for the next time one is wanted (0: only
    /// those wanted), and the error it raised for a row after those it has.
    ahead: usize,
    late: Option<Error>,
    /// The plan of its query for the log, once it is done (`auto_explain`).
    explained: Option<Box<Explained>>,
    /// What stood for it the last time its query ran, to do so again (`taken`).
    spare: Option<Box<Cursor>>,
    /// `rows` are under the target list, which is evaluated as rows are passed.
    projected: bool,
    /// The row the executor last returned.
    last: Option<Row>,
    /// Running the query failed: the portal can't run any more.
    pub failed: bool,
    /// With a re-evaluated qual under a LIMIT (`Lazy::qual`), the Limit node's state: the
    /// position of the row it is on (counting OFFSET's), and whether it has yet to start, has
    /// nothing to return, or stepped off the window's end, its start, or its input's end
    /// (ExecLimit's LIMIT_INITIAL, LIMIT_EMPTY, LIMIT_WINDOWEND, LIMIT_WINDOWSTART,
    /// LIMIT_SUBPLANEOF).
    lim_pos: u64,
    lim_state: LimState,
    /// The savepoint level it was declared at (0: the transaction itself): rolling back
    /// to a savepoint drops the cursors opened since (AtSubAbort_Portals).
    pub subxact: usize,
    /// The relations its query reads (its executor keeps them open while it runs).
    pub rels: Rc<[u32]>,
    /// Its query locks rows (FOR UPDATE / SHARE).
    pub row_marks: bool,
    /// Without row locks: the tables `WHERE CURRENT OF` finds a row of, once per scan (search_plan_tree): `direct_scans`,
    /// or by the plan as PostgreSQL builds it where that decides (a sort, an Append: `explain::cursor_plan`).
    pub simple: Option<Vec<u32>>,
    /// `marked_tables` of its plan.
    marks: Vec<u32>,
    /// `rows` are in the order a btree scan started afresh backward from the end reads them
    /// (`restart_scan`), reversed.
    turned: bool,
    /// A scroll cursor over a btree index scan that has turned: where its rows are in the
    /// index, page by page (`Paged`).
    paged: Option<Box<Paged>>,
}

/// The leaf pages of a scroll cursor's btree index scan, as PostgreSQL's scan reads them:
/// a page's matching items are loaded at once in the direction the scan is moving
/// (_bt_readpage), and moving back over them returns them in exactly the reverse order;
/// leaving the page, the next one is read afresh in the direction moved. Read in the scan's
/// own direction, a posting list's TIDs come ascending; read against it, a backward page
/// read saves them ascending too, so in the cursor's order each posting list of a page
/// entered against the scan comes reversed. `rows` keep each page's rows in the order the
/// page was last read in, whose places these are.
struct Paged {
    /// Each kept row's place (as `rows`): its leaf page, its index tuple there, and its
    /// place in the scan's own order.
    at: Vec<(u32, u32, u32)>,
    /// The places of the rows the query has yet to return, in order.
    ahead: std::collections::VecDeque<(u32, u32, u32)>,
    /// The page the scan is on (currPos): None once it ran off an end or was rewound.
    cur: Option<u32>,
}

/// auto_explain's part of a loop's query (auto_explain.log_nested_statements).
struct Explained {
    run: crate::ext::auto_explain::Run,
    instr: Option<Rc<crate::exec::Instr>>,
    secs: f64,
}

#[derive(Clone, Copy, PartialEq)]
enum LimState {
    Initial,
    Empty,
    InWindow,
    WindowEnd,
    WindowStart,
    SubplanEof,
}

/// A cursor's query, run as its rows are fetched: opening only starts it, so what the query
/// does (functions it calls, errors it raises) happens at the FETCH that reaches the row.
pub struct Lazy {
    plan: Arc<Plan>,
    node: Option<crate::exec::BoxNode>,
    /// It has produced all its rows.
    done: bool,
    /// The target list, evaluated anew each time the executor passes a row (`plan` is what
    /// it is over).
    project: Option<Vec<Expr>>,
    /// The LIMIT count under `project`: backing up from the end of its window re-returns the
    /// row it last returned, as PostgreSQL's Limit node does.
    window: Option<Expr>,
    /// The observable WHERE qual of the scan under the target list: evaluated anew
    /// each time the scan passes a row, back and forth (ExecScan), so the rows kept are the
    /// scan's; rows failing it are passed over.
    qual: Option<Expr>,
    /// The LIMIT over such a scan (its count and offset), applied as rows qualify.
    qual_limit: Option<(Option<Expr>, Option<Expr>)>,
    /// It writes: it runs to completion at the first FETCH or MOVE (PORTAL_ONE_MOD_WITH).
    fill: bool,
    /// Its parameters ($n).
    params: Vec<Value>,
    /// The PL/pgSQL variables it reads, as of OPEN.
    outer: Rc<Row>,
    /// Casts of its columns to the cursor's.
    coerce: Option<Vec<Expr>>,
    kept: crate::exec::Kept,
    temp_cleanup: Rc<crate::exec::spill::TempCleanup>,
    /// The transaction as of OPEN: the query doesn't see later writes.
    snap: Rc<crate::txn::Snap>,
}

impl Lazy {
    /// EndForeignScan of its foreign scans at the cursor's CLOSE (their remote cursors).
    pub(crate) fn end_foreign_scans(&self, ctx: &ExecCtx) -> Result<()> {
        crate::ext::postgres_fdw::scan::end_scans(&self.plan, ctx)
    }

    pub(crate) fn close(&mut self) -> Result<()> {
        self.node.take();
        self.kept = Default::default();
        self.done = true;
        self.temp_cleanup.finish()
    }

    /// Its plan sorts and it hasn't finished: a tuplesort is alive under the portal
    /// (pg_backend_memory_contexts shows its contexts).
    pub fn sorting(&self) -> bool {
        !self.done && format!("{:?}", self.plan).contains("Sort {")
    }

    /// `kept`: what the opening context had for the query (its ephemeral relations).
    pub fn new(
        ctx: &ExecCtx,
        plan: Arc<Plan>,
        outer: Rc<Row>,
        coerce: Option<Vec<Expr>>,
        mut kept: crate::exec::Kept,
    ) -> Box<Lazy> {
        kept.closed_asked = ctx.closed_asked.borrow().clone();
        Box::new(Lazy {
            plan,
            node: None,
            done: false,
            project: None,
            window: None,
            qual: None,
            qual_limit: None,
            fill: false,
            params: Vec::new(),
            outer,
            coerce,
            kept,
            temp_cleanup: crate::exec::spill::TempCleanup::portal(),
            snap: ctx.cursor_snapshot(),
        })
    }

    /// Opened by a routine: with a snapshot of its own (`ExecCtx::routine_command`).
    pub fn in_routine(mut self: Box<Self>, ctx: &ExecCtx) -> Result<Box<Lazy>> {
        self.snap = ctx.routine_command(|| Ok(ctx.cursor_snapshot()))?;
        Ok(self)
    }

    /// Its rights were asked for in another context.
    pub fn allowed(mut self: Box<Self>, perms: &crate::sql::binder::perms::Perms) -> Box<Lazy> {
        self.kept.closed_asked.extend(perms.closed());
        self
    }

    /// With parameters ($n) for the query.
    pub fn with_params(mut self: Box<Self>, params: Vec<Value>) -> Box<Lazy> {
        self.params = params;
        self
    }

    /// Evaluating the query's target list each time a row is passed (as the executor does
    /// scanning back and forth); a query that writes runs to completion at the first fetch
    /// instead.
    pub fn for_cursor(mut self: Box<Self>, ctx: &ExecCtx, scroll: bool) -> Result<Box<Lazy>> {
        if self.plan.modifies() {
            self.fill = true;
        } else if scroll && !matches!(&*self.plan, Plan::Project { input, .. } if matches!(**input, Plan::One)) {
            // (A Result with nothing below can't go back: a Material over it keeps its row.)
            let (plan, exprs) = match split_target(&self.plan) {
                Some((plan, exprs)) => (plan, Some(exprs)),
                None => ((*self.plan).clone(), None),
            };
            if let Some((scan, qual, limit)) = split_qual(&plan, false, ctx) {
                self.qual = Some(qual);
                self.qual_limit = limit;
                self.project = exprs;
                self.plan = Arc::new(scan);
            } else if let Some(exprs) = exprs
                // (A volatile LIMIT stays in one place: it runs once.)
                && !matches!(&plan, Plan::Limit { limit: Some(l), .. } if crate::sql::paths::expr_volatile_deep(l))
            {
                if let Plan::Limit { limit, .. } = &plan {
                    self.window = limit.clone();
                }
                self.project = Some(exprs);
                self.plan = Arc::new(plan);
            }
        }
        // Foreign scans remember their connections by plan address. Initialize after
        // splitting the target and qual, which can clone the scan retained for FETCH.
        if !ctx.catalog().servers.is_empty() {
            crate::ext::postgres_fdw::scan::begin_scans(&self.plan, ctx)?;
        }
        Ok(self)
    }

    /// The query's next rows, at most `n` (0: the rest), appended to `out` as they are made
    /// (what a protocol portal's Execute returns: PortalRunSelect); true once it has none
    /// left.
    pub fn next_rows(&mut self, ctx: &ExecCtx, n: usize, out: &mut Vec<Row>) -> Result<bool> {
        self.each_row(ctx, n, |r, _| {
            out.push(r);
            Ok(())
        })
    }

    /// `next_rows`, each row handed to `f` as the executor returns it (with the context the
    /// query runs in).
    pub fn each_row(
        &mut self,
        ctx: &ExecCtx,
        n: usize,
        mut f: impl FnMut(Row, &ExecCtx) -> Result<()>,
    ) -> Result<bool> {
        self.within(ctx, |ex, ctx| {
            let mut got = 0;
            while n == 0 || got < n {
                match ex.pull(ctx)? {
                    Some(r) => {
                        f(ex.coerce(r, ctx)?, ctx)?;
                        got += 1;
                    }
                    None => break,
                }
            }
            Ok(*ex.done)
        })
    }

    /// Run `f` in the query's context: its snapshot, parameters, variables and caches.
    fn within<T>(
        &mut self,
        ctx: &ExecCtx,
        f: impl FnOnce(&mut Exec<'_>, &ExecCtx) -> Result<T>,
    ) -> Result<T> {
        let Lazy {
            plan,
            node,
            done,
            project,
            window,
            qual,
            qual_limit,
            fill,
            params,
            outer,
            coerce,
            kept,
            temp_cleanup,
            snap,
        } = self;
        let mut child = ctx.child(params);
        child.temp_cleanup = temp_cleanup.clone();
        child.lend(kept);
        let mut ex = Exec {
            plan: &*plan,
            node,
            done,
            project: project.as_deref(),
            window: window.as_ref(),
            qual: qual.as_ref(),
            qual_limit: qual_limit.as_ref(),
            fill: *fill,
            coerce: coerce.as_deref(),
        };
        let r = child.with_snapshot(snap.clone(), || {
            child.with_outer(outer.clone(), || f(&mut ex, &child))
        });
        if r.is_err() {
            ex.node.take();
            *ex.done = true;
            child.take_back(kept);
            *kept = Default::default();
            temp_cleanup.abort();
        } else {
            child.take_back(kept);
        }
        ctx.notices
            .borrow_mut()
            .extend(child.notices.borrow_mut().drain(..));
        r
    }
}

/// The query's target list apart from what it is over (`Lazy::project`). Volatile target
/// entries the ORDER BY doesn't use are evaluated after the sort (and above a LIMIT's input),
/// as PostgreSQL's planner postpones them.
fn split_target(plan: &Plan) -> Option<(Plan, Vec<Expr>)> {
    fn go(p: &Plan) -> Option<(Plan, Vec<Expr>)> {
        match p {
            Plan::Project { input, exprs } if exprs.iter().any(|e| e.is_volatile()) => {
                Some(((**input).clone(), exprs.clone()))
            }
            Plan::Sort { input, keys } => {
                let Plan::Project { input, exprs } = &**input else {
                    return None;
                };
                let used = keys.iter().flat_map(|k| k.expr.columns());
                if !exprs.iter().any(|e| e.is_volatile())
                    || used.into_iter().any(|i| exprs.get(i).is_none_or(|e| e.is_volatile()))
                {
                    return None;
                }
                let keys = keys
                    .iter()
                    .map(|k| {
                        let mut k = k.clone();
                        k.expr = k
                            .expr
                            .transform(&mut |e| {
                                Ok(match e {
                                    Expr::Col(i, _) => exprs[i].clone(),
                                    e => e,
                                })
                            })
                            .ok()?;
                        Some(k)
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some((
                    Plan::Sort {
                        input: input.clone(),
                        keys,
                    },
                    exprs.clone(),
                ))
            }
            Plan::Limit {
                input,
                limit,
                offset,
                with_ties,
                sorted,
            } if with_ties.is_none() => {
                let (inner, exprs) = go(input)?;
                Some((
                    Plan::Limit {
                        input: Arc::new(inner),
                        limit: limit.clone(),
                        offset: offset.clone(),
                        with_ties: None,
                        sorted: *sorted,
                    },
                    exprs,
                ))
            }
            _ => None,
        }
    }
    match plan {
        Plan::Project { input, exprs } => Some(((**input).clone(), exprs.clone())),
        p => go(p),
    }
}

/// The scan under a cursor's target list and its observable WHERE qual, which a scan node
/// evaluates as it passes rows in either direction (a sequential or index scan, a function
/// or VALUES scan); with the count and offset of a LIMIT over it.
#[allow(clippy::type_complexity)]
fn split_qual(
    plan: &Plan,
    under_limit: bool,
    #[cfg_attr(not(debug_assertions), allow(unused))] ctx: &ExecCtx,
) -> Option<(Plan, Expr, Option<(Option<Expr>, Option<Expr>)>)> {
    let leaf = |p: &Plan| {
        matches!(p, Plan::FunctionScan { .. } | Plan::Values { .. })
            || matches!(p, Plan::Scan(s) if s.mark.is_none() && s.limit.is_none() && s.sample.is_none())
    };
    match plan {
        Plan::Scan(s)
            if s.filter.as_ref().is_some_and(|f| !replayable_expr(f))
                && s.mark.is_none()
                && s.sample.is_none()
                && (s.limit.is_none() || under_limit) =>
        {
            #[cfg(debug_assertions)]
            crate::sql::binder::optimize::check_security_order(&ctx.catalog(), s).ok()?;
            let mut s = s.clone();
            // (Asked over the scan, in its order: the scan has no conditions left, a policy's neither.)
            let qual = s.filter.take()?;
            s.secured = None;
            s.limit = None;
            Some((Plan::Scan(s), qual, None))
        }
        Plan::Filter { input, pred } if !replayable_expr(pred) && leaf(input) => {
            Some(((**input).clone(), pred.clone(), None))
        }
        Plan::Limit {
            input,
            limit,
            offset,
            with_ties: None,
            sorted: _,
        } if !under_limit => {
            let (scan, qual, _) = split_qual(input, true, ctx)?;
            Some((scan, qual, Some((limit.clone(), offset.clone()))))
        }
        _ => None,
    }
}

/// A cursor's executor while it runs (see `Lazy::within`).
struct Exec<'l> {
    plan: &'l Arc<Plan>,
    node: &'l mut Option<crate::exec::BoxNode>,
    done: &'l mut bool,
    project: Option<&'l [Expr]>,
    window: Option<&'l Expr>,
    qual: Option<&'l Expr>,
    qual_limit: Option<&'l (Option<Expr>, Option<Expr>)>,
    fill: bool,
    coerce: Option<&'l [Expr]>,
}

impl Exec<'_> {
    /// The query's next row (under the target list, when that is evaluated apart); None:
    /// it is done.
    fn pull(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if *self.done {
            return Ok(None);
        }
        if self.node.is_none() {
            // (A query without FROM: its row, no node made for it but to be counted.)
            if let Plan::Project { input, exprs } = &**self.plan
                && matches!(**input, Plan::One)
                && ctx.instr.borrow().is_none()
            {
                ctx.check()?;
                *self.done = true;
                return crate::exec::eval_all(exprs, &[], ctx).map(Some);
            }
            *self.node = Some(crate::exec::nodes::open_need(self.plan, self.scan_need(), ctx)?);
        }
        ctx.check()?;
        let node = self.node.as_mut().expect("opened");
        match node.next(ctx)? {
            Some(r) => Ok(Some(r)),
            None => {
                *self.done = true;
                Ok(None)
            }
        }
    }

    /// The columns of a plain scan's rows something reads, when the target list (and a
    /// qual) run apart over it: the rest needn't be decoded. None: all of them.
    fn scan_need(&self) -> Option<Vec<bool>> {
        let Plan::Scan(_) = &**self.plan else { return None };
        let top = self.project.or(self.coerce)?;
        crate::exec::need::of(top.iter().chain(self.qual))
    }

    /// Casts to the cursor's columns.
    fn coerce(&self, r: Row, ctx: &ExecCtx) -> Result<Row> {
        match self.coerce {
            Some(cs) => cs
                .iter()
                .map(|e| crate::sql::expr::eval(e, &r, ctx))
                .collect(),
            None => Ok(r),
        }
    }
}

/// FETCH / MOVE (`dest`: FETCH) on the cursor `name`, as PostgreSQL runs it: the rows
/// fetched, the cursor's columns, and how many rows it fetched or moved over. None: no such
/// cursor.
pub fn fetch(
    ctx: &ExecCtx,
    name: &str,
    dir: pb::FetchDirection,
    count: i64,
    dest: bool,
) -> Result<Option<(Vec<Row>, Arc<[OutCol]>, u64)>> {
    let Some((rows, c)) = fetch_from(ctx, name, |c, ex, ctx| c.run_fetch(ex, ctx, dir, count, dest), |c| c.cols.clone())? else {
        return Ok(None);
    };
    Ok(Some((rows.0, c, rows.1)))
}

/// The next rows of the cursor `name`, at most `n`: what a PL/pgSQL loop reads, which has the
/// cursor's columns. None: no such cursor.
pub fn next_rows(ctx: &ExecCtx, name: &str, n: i64) -> Result<Option<Vec<Row>>> {
    if let Some(c) = ctx.sess.cursors.borrow_mut().get_mut(name) {
        if c.at_end && !c.failed && !c.active {
            return Ok(Some(Vec::new()));
        }
        if n == 1 && let Some(r) = c.made() {
            return Ok(Some(vec![r]));
        }
    }
    let r = fetch_from(ctx, name, |c, ex, ctx| c.run_fetch(ex, ctx, pb::FetchDirection::FetchForward, n, true), |_| ())?;
    Ok(r.map(|((rows, _), ())| rows))
}

/// Run `f`, a fetch, on the cursor `name` and the executor it has; `also`: of the cursor.
fn fetch_from<T>(
    ctx: &ExecCtx,
    name: &str,
    f: impl FnOnce(&mut Cursor, Option<&mut Exec<'_>>, &ExecCtx) -> Result<(Vec<Row>, u64)>,
    also: impl FnOnce(&Cursor) -> T,
) -> Result<Option<((Vec<Row>, u64), T)>> {
    let Some(mut c) = taken(ctx.sess, name) else {
        return Ok(None);
    };
    let r = if c.failed {
        Err(Error::new(
            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
            format!("portal \"{name}\" cannot be run"),
        ))
    } else {
        // A query that writes runs to completion first, by a snapshot of its own
        // (FillPortalStore's PortalRunMulti takes one as it starts).
        if let Some(lazy) = c.lazy.as_mut().filter(|l| l.fill && l.node.is_none() && !l.done) {
            lazy.snap = ctx.command_snapshot();
        }
        let r = c.with_executor(ctx, |c, mut ex, ctx| {
            if let Some(ex) = ex.as_deref_mut().filter(|e| e.fill) {
                while let Some(r) = ex.pull(ctx)? {
                    let r = ex.coerce(r, ctx)?;
                    c.push_row(r);
                }
            }
            f(c, ex, ctx)
        });
        if r.is_err() {
            c.failed = true;
        }
        r
    };
    // A cursor stopped inside a temporary table's scan keeps its page pinned in the
    // session's local buffers (temp_buffers of them): with every one pinned, the next scan
    // finds none to use.
    let r = match r {
        Ok(x) if pins_local_buffer(&c, ctx) => {
            let pinned = ctx
                .sess
                .cursors
                .borrow()
                .values()
                .filter(|o| pins_local_buffer(o, ctx))
                .count();
            if pinned >= temp_buffers(ctx) {
                Err(Error::new(
                    "53000",
                    "no empty local buffer available",
                ))
            } else {
                Ok(x)
            }
        }
        r => r,
    };
    let also = also(&c);
    give_back(ctx.sess, name, c);
    Ok(Some((r?, also)))
}

/// The cursor `name`, to run its query. The query may use cursors itself: it finds one that is
/// `active` in this one's place, which is listed and keeps its tables in use, but can't run.
fn taken(sess: &crate::session::state::SessionState, name: &str) -> Option<Box<Cursor>> {
    let mut all = sess.cursors.borrow_mut();
    let c = all.get_mut(name)?;
    if c.active {
        // (Fetched from by its own query.)
        let mut failed = c.stand_in();
        failed.failed = true;
        return Some(Box::new(failed));
    }
    let mut stand_in = c.spare.take().unwrap_or_else(|| Box::new(c.stand_in()));
    c.stood_by(&mut stand_in);
    Some(std::mem::replace(c, stand_in))
}

/// Put back what `taken` gave.
fn give_back(sess: &crate::session::state::SessionState, name: &str, c: Box<Cursor>) {
    if c.active {
        return;
    }
    let mut all = sess.cursors.borrow_mut();
    match all.get_mut(name) {
        Some(slot) => {
            let stood = std::mem::replace(slot, c);
            slot.spare = Some(stood);
        }
        None => {
            all.insert(name.to_string(), c);
        }
    }
}

/// CLOSE's cursor `name`, taken out of the session's: not one a PL/pgSQL loop reads, nor one
/// whose query runs (PortalDrop). None: no such cursor.
pub fn remove(sess: &crate::session::state::SessionState, name: &str) -> Result<Option<Box<Cursor>>> {
    let mut all = sess.cursors.borrow_mut();
    if let Some(c) = all.get(name) {
        c.droppable(name)?;
    }
    Ok(all.remove(name))
}

/// CLOSE ALL's (PortalHashTableDeleteAll).
pub fn remove_all(sess: &crate::session::state::SessionState) -> Result<Vec<Box<Cursor>>> {
    let mut all = sess.cursors.borrow_mut();
    // (All but the one whose query runs it: ActivePortal.)
    let own = all.values().filter(|c| c.active).count() == 1;
    let goes = |c: &Cursor| !(own && c.active);
    if let Some((name, c)) = all.iter().find(|(_, c)| goes(c) && (c.pinned || c.active)) {
        c.droppable(name)?;
    }
    let names: Vec<String> = all.iter().filter(|(_, c)| goes(c)).map(|(n, _)| n.clone()).collect();
    Ok(names.iter().filter_map(|n| all.remove(n)).collect())
}

/// Whether the cursor's executor is stopped on a row of a temporary table's scan.
fn pins_local_buffer(c: &Cursor, ctx: &ExecCtx) -> bool {
    if c.pos == 0 || c.lazy.as_ref().is_none_or(|l| l.done) || c.rels.is_empty() {
        return false;
    }
    let cat = ctx.catalog();
    c.rels.iter().any(|r| {
        cat.tables
            .get(r)
            .is_some_and(|t| cat.schema_name(t.schema).starts_with("pg_temp"))
    })
}

/// temp_buffers, in buffers.
fn temp_buffers(ctx: &ExecCtx) -> usize {
    let raw = ctx.sess.settings.borrow().get_raw("temp_buffers");
    let raw = raw.as_deref().unwrap_or("1024").trim();
    let digits: String = raw.chars().take_while(|c| c.is_ascii_digit()).collect();
    let n: usize = digits.parse().unwrap_or(1024);
    match raw[digits.len()..].trim() {
        "kB" => n / 8,
        "MB" => n * 128,
        "GB" => n * 128 * 1024,
        _ => n,
    }
}

/// The cursors after their transaction ended (PreCommit_Portals, AtCleanup_Portals): those
/// held since an earlier one stay, a holdable one is held once it commits (unless its query
/// failed), and one a PL/pgSQL loop reads stays through what a routine ends (`midway`).
pub fn end_transaction(sess: &crate::session::state::SessionState, commit: bool, midway: bool) {
    sess.txn_ends.set(sess.txn_ends.get() + 1);
    sess.cursors.borrow_mut().retain(|_, c| {
        c.held |= commit && c.hold && !c.failed;
        c.held || midway && c.pinned
    });
}

/// The cursors after the subtransactions from level `depth` on ended: released, theirs are
/// their parent's (AtSubCommit_Portals); rolled back, gone (AtSubCleanup_Portals).
pub fn end_subtransactions(sess: &crate::session::state::SessionState, depth: usize, released: bool) {
    let mut cursors = sess.cursors.borrow_mut();
    if released {
        cursors.values_mut().for_each(|c| c.subxact = c.subxact.min(depth.saturating_sub(1)));
    } else {
        cursors.retain(|_, c| c.held || c.subxact < depth);
    }
}

/// Whether `persist_for_commit` has a cursor to run into a store.
pub fn any_to_persist(sess: &crate::session::state::SessionState, commit: bool) -> bool {
    sess.cursors.borrow().values().any(|c| persisted(c, commit))
}

/// HoldPinnedPortals: a COMMIT or ROLLBACK in the body of a loop keeps the loop's rows, which only
/// a query that reads has.
pub fn hold_pinned(ctx: &ExecCtx) -> Result<()> {
    if ctx.sess.cursors.borrow().values().any(|c| c.pinned && !c.select) {
        return Err(Error::new(
            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot perform transaction commands inside a cursor loop that is not read-only",
        ));
    }
    persist_all(ctx, |c| c.pinned && persisted(c, false))
}

fn persisted(c: &Cursor, commit: bool) -> bool {
    (c.pinned || (commit && c.hold)) && c.lazy.is_some() && !c.failed
}

/// Before the transaction commits, holdable cursors (and those PL/pgSQL loops read, over a
/// COMMIT or ROLLBACK in a procedure) are run into a store (PersistHoldablePortal).
pub fn persist_for_commit(ctx: &ExecCtx, commit: bool) -> Result<()> {
    persist_all(ctx, |c| persisted(c, commit))
}

fn persist_all(ctx: &ExecCtx, which: impl Fn(&Cursor) -> bool) -> Result<()> {
    let names: Vec<String> = ctx
        .sess
        .cursors
        .borrow()
        .iter()
        .filter(|(_, c)| which(c))
        .map(|(n, _)| n.clone())
        .collect();
    for name in names {
        let Some(mut c) = taken(ctx.sess, &name) else {
            continue;
        };
        let r = c.persist(ctx);
        give_back(ctx.sess, &name, c);
        r?;
    }
    Ok(())
}

fn backward_err() -> Error {
    Error::new(
        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "cursor can only scan forward",
    )
    .hint("Declare it with SCROLL option to enable backward scan.")
}

impl Cursor {
    pub(crate) fn close(mut self) -> Result<()> {
        if !self.failed && let Some(lazy) = &mut self.lazy {
            lazy.close()?;
        }
        Ok(())
    }

    /// Have its query's plan logged when it is done, where auto_explain asks for that.
    pub fn explain_nested(&mut self, ctx: &ExecCtx) {
        if self.lazy.is_none() || !crate::log::logs_nested() {
            return;
        }
        self.explained = crate::ext::auto_explain::start(&ctx.sess.settings.borrow(), true).map(|run| {
            let instr = run.opts.analyze.then(|| Rc::new(crate::exec::Instr::default()));
            Box::new(Explained { run, instr, secs: 0.0 })
        });
    }

    /// CLOSE, and a loop's end: ExecutorEnd.
    pub fn end(mut self, ctx: &ExecCtx) -> Result<()> {
        if let (Some(x), Some(lazy), false) = (self.explained.take(), &self.lazy, self.failed)
            && x.run.message(x.secs * 1000.0, "", "", &[]).is_some()
        {
            let child = ctx.child(&lazy.params);
            let plan = crate::sql::explain::explain(&lazy.plan, 0, &x.run.opts, &child, &[], x.instr.as_deref(), 0.0, x.secs);
            if let Some(m) = x.run.message(x.secs * 1000.0, &plan, &self.text, &[]) {
                crate::ext::auto_explain::emit_nested(ctx, x.run.level, &m);
            }
        }
        self.close()
    }

    /// What stands for it while its query runs.
    fn stand_in(&self) -> Cursor {
        let mut c = Cursor::new([], Vec::new(), None, self.hold, self.scroll, self.text.clone(), self.created);
        (c.active, c.select, c.rels) = (true, self.select, self.rels.clone());
        self.stood_by(&mut c);
        c
    }

    /// `c`, which stands for it, as it is now.
    fn stood_by(&self, c: &mut Cursor) {
        (c.pinned, c.held, c.subxact) = (self.pinned, self.held, self.subxact);
    }

    fn droppable(&self, name: &str) -> Result<()> {
        let what = match (self.pinned, self.active) {
            (true, _) => "pinned",
            (_, true) => "active",
            _ => return Ok(()),
        };
        Err(Error::new(code::INVALID_CURSOR_STATE, format!("cannot drop {what} portal \"{name}\"")))
    }

    /// Open over `rows`; with `key_table`, each row's last column is its storage key.
    pub fn new(
        cols: impl Into<Arc<[OutCol]>>,
        rows: Vec<Row>,
        key_table: Option<u32>,
        hold: bool,
        scroll: bool,
        text: impl Into<Rc<str>>,
        created: i64,
    ) -> Cursor {
        let mut c = Cursor {
            cols: cols.into(),
            rows: Vec::new(),
            base: 0,
            rerun: false,
            plain: false,
            keys: key_table.map(|t| (t, Vec::new())),
            current_key: None,
            pos: 0,
            portal_pos: 0,
            at_start: true,
            at_end: false,
            hold,
            held: false,
            pinned: false,
            active: false,
            select: true,
            scroll,
            text: text.into(),
            created,
            lazy: None,
            ahead: 0,
            late: None,
            explained: None,
            spare: None,
            projected: false,
            last: None,
            failed: false,
            lim_pos: 0,
            lim_state: LimState::Initial,
            subxact: 0,
            rels: Rc::new([]),
            row_marks: false,
            simple: None,
            marks: Vec::new(),
            turned: false,
            paged: None,
        };
        for r in rows {
            c.push_row(r);
        }
        c
    }

    /// Open over a query run as its rows are fetched (`key_table` as for `new`).
    pub fn new_lazy(
        cols: impl Into<Arc<[OutCol]>>,
        lazy: Box<Lazy>,
        key_table: Option<u32>,
        hold: bool,
        scroll: bool,
        text: impl Into<Rc<str>>,
        created: i64,
    ) -> Cursor {
        let mut c = Cursor::new(cols, Vec::new(), key_table, hold, scroll, text, created);
        c.projected = lazy.project.is_some();
        c.select = !lazy.fill;
        c.plain = lazy.project.is_none() && lazy.qual.is_none() && !lazy.fill;
        c.rerun = scroll && c.plain && lazy.coerce.is_none() && replayable(&lazy.plan);
        c.marks = marked_tables(&lazy.plan);
        c.simple = if c.marks.is_empty() { direct_scans(&lazy.plan) } else { None };
        c.lazy = Some(lazy);
        c
    }

    /// A row the query produced, after those it had: with its storage key last, unless the
    /// target list (which has the key) is evaluated as rows are passed.
    fn push_row(&mut self, mut r: Row) {
        let projected = self.projected;
        if let Some((_, keys)) = &mut self.keys {
            let key = if projected { None } else { r.pop() };
            let key = match key {
                Some(Value::Bytea(k)) => k,
                Some(Value::Array(a)) if a.elem == DataType::Bytea => multi_key(&a.items),
                Some(v) => {
                    r.push(v);
                    Arc::from(&[][..])
                }
                None => Arc::from(&[][..]),
            };
            keys.push(key);
        }
        self.rows.push(r);
        if let Some(p) = &mut self.paged {
            match p.ahead.pop_front() {
                Some(a) => p.at.push(a),
                None => self.paged = None,
            }
        }
    }

    /// A PL/pgSQL loop reads it one row at a time: where nothing can tell (the query runs only
    /// immutable functions and locks nothing), the rows are made some at a time all the same.
    pub fn read_ahead(&mut self) {
        let quiet = |p: &Plan| {
            !crate::sql::explain::plan_observable(p) && !crate::sql::paths::locks_rows(p) && crate::sql::explain::plan_immutable(p)
        };
        if self.plain && !self.scroll && self.lazy.as_ref().is_some_and(|l| quiet(&l.plan)) {
            self.ahead = 1;
        }
    }

    /// The next row, when the query has made it (`read_ahead`).
    fn made(&mut self) -> Option<Row> {
        if self.ahead == 0 || self.failed || self.active || !self.streams() || self.pos >= self.produced() {
            return None;
        }
        self.pos += 1;
        self.portal_pos += 1;
        self.at_start = false;
        self.passed()
    }

    /// More rows after the one just made, as many as the last time and as many again.
    fn make_more(&mut self, mut ex: Option<&mut Exec<'_>>, ctx: &ExecCtx) -> Result<()> {
        for _ in 1..self.ahead {
            let Some(ex) = ex.as_deref_mut() else { break };
            let r = match ex.pull(ctx) {
                Ok(Some(r)) => ex.coerce(r, ctx),
                Ok(None) => break,
                Err(e) => Err(e),
            };
            match r {
                Ok(r) => self.push_row(r),
                // (Not a cancel, a timeout, a shortage: those are for now.)
                Err(e) if matches!(&e.code[..2], "57" | "55" | "53" | "40" | "58" | "XX") => return Err(e),
                Err(e) => {
                    self.late = Some(e);
                    break;
                }
            }
        }
        self.ahead = (self.ahead * 2).min(64);
        Ok(())
    }

    /// The rows the query has produced so far.
    fn produced(&self) -> usize {
        self.base + self.rows.len()
    }

    /// Whether it keeps no row it has passed: PostgreSQL's portal keeps none (a NO SCROLL
    /// cursor can't go back; a scrollable plan runs backward), only a holdable cursor's
    /// store at commit and the Material node a SCROLL cursor's plan gets when it can't run
    /// backward. A query whose target list or qual is evaluated as rows are passed keeps the
    /// rows under it.
    fn streams(&self) -> bool {
        self.plain && (!self.scroll || (self.rerun && !self.row_marks))
    }

    /// Row `i` (from 0) after the rows passed were let go: the query runs again from its
    /// start (ExecutorRewind) up to it, as only a `rerun` cursor does.
    fn rerun_to(&mut self, ex: Option<&mut Exec<'_>>, ctx: &ExecCtx, i: usize) -> Result<()> {
        let Some(ex) = ex.filter(|_| self.rerun) else {
            return Err(crate::error::internal("cursor row no longer kept"));
        };
        *ex.node = None;
        *ex.done = false;
        self.rows.clear();
        self.base = 0;
        if let Some((_, keys)) = &mut self.keys {
            keys.clear();
        }
        while self.produced() <= i {
            let Some(r) = ex.pull(ctx)? else {
                return Err(crate::error::internal("cursor query gave fewer rows run again"));
            };
            let r = ex.coerce(r, ctx)?;
            self.push_row(r);
        }
        // Retain this prefix and every later row: only the first backward fetch
        // restarts the query, including FETCH BACKWARD ALL and repeated rewinds.
        self.rerun = false;
        Ok(())
    }

    /// Run `f` with the query's executor (and in its context), if it has one.
    fn with_executor<T>(
        &mut self,
        ctx: &ExecCtx,
        f: impl FnOnce(&mut Cursor, Option<&mut Exec<'_>>, &ExecCtx) -> Result<T>,
    ) -> Result<T> {
        let Some(mut lazy) = self.lazy.take() else {
            return f(self, None, ctx);
        };
        let started = self.explained.as_ref().map(|_| std::time::Instant::now());
        let instr = self.explained.as_ref().and_then(|x| x.instr.clone());
        let r = lazy.within(ctx, |ex, ctx| {
            *ctx.instr.borrow_mut() = instr;
            f(self, Some(ex), ctx)
        });
        if let (Some(x), Some(t)) = (&mut self.explained, started) {
            x.secs += t.elapsed().as_secs_f64();
        }
        // EOF ends fetching, not the portal's executor lifetime (ExecutorEnd is at
        // CLOSE or commit). Unread hash buffers can still fail when the portal closes.
        self.lazy = Some(lazy);
        r
    }

    /// The row at its position, let go of by a cursor that keeps none it has passed. Rows and keys
    /// use the same base; retain just the current key for WHERE CURRENT OF after the fetched row
    /// has left the portal.
    fn passed(&mut self) -> Option<Row> {
        if !self.streams() {
            return None;
        }
        let i = self.pos - 1;
        let offset = i - self.base;
        let r = std::mem::take(&mut self.rows[offset]);
        self.rows.drain(..=offset);
        if let Some((_, keys)) = &mut self.keys {
            self.current_key = Some(keys[offset].clone());
            keys.drain(..=offset);
        }
        self.base = i + 1;
        Some(r)
    }

    /// The executor's row at its position, as returned: its target list evaluated again
    /// when that runs apart.
    fn visit(&mut self, mut ex: Option<&mut Exec<'_>>, ctx: &ExecCtx) -> Result<Row> {
        let i = self.pos - 1;
        if self.streams() {
            if i < self.base {
                self.rerun_to(ex.as_deref_mut(), ctx, i)?;
            }
            if let Some(r) = self.passed() {
                return Ok(r);
            }
        }
        let Some(ex) = ex.filter(|e| e.project.is_some() || e.qual.is_some()) else {
            return Ok(self.rows[i].clone());
        };
        let Some(project) = ex.project else {
            // The scan's rows as they are (a qual is re-evaluated apart).
            let r = ex.coerce(self.rows[i].clone(), ctx)?;
            self.last = Some(r.clone());
            return Ok(r);
        };
        let mut r = crate::exec::eval_all(project, &self.rows[i], ctx)?;
        if let Some((_, keys)) = &mut self.keys {
            match r.pop() {
                Some(Value::Bytea(k)) => keys[i] = k,
                Some(Value::Array(a)) if a.elem == DataType::Bytea => {
                    keys[i] = multi_key(&a.items)
                }
                _ => {}
            }
        }
        let r = ex.coerce(r, ctx)?;
        self.last = Some(r.clone());
        Ok(r)
    }

    /// Whether the executor stopped at the end of its LIMIT's window (not its input's end).
    fn at_window_end(&self, ex: &Exec<'_>, ctx: &ExecCtx) -> Result<bool> {
        let Some(e) = ex.window else {
            return Ok(false);
        };
        let n = self.produced();
        if n == 0 || self.pos != n + 1 || self.last.is_none() {
            return Ok(false);
        }
        Ok(match crate::sql::expr::eval(e, &[], ctx)? {
            Value::Int8(c) => c == n as i64,
            Value::Int4(c) => c as i64 == n as i64,
            _ => false,
        })
    }

    /// Move the executor one row over a scan whose qual is evaluated as it passes rows
    /// (`Lazy::qual`), under the LIMIT over it if any (ExecLimit's state machine).
    fn step_qual(
        &mut self,
        mut ex: Option<&mut Exec<'_>>,
        ctx: &ExecCtx,
        forward: bool,
    ) -> Result<Option<Row>> {
        let (qual, limit) = match ex.as_deref() {
            Some(e) => (e.qual.cloned(), e.qual_limit.cloned()),
            None => (None, None),
        };
        let qual = qual.expect("a qual");
        let Some((count, offset)) = limit else {
            return self.qual_move(ex, ctx, forward, &qual);
        };
        let value = |e: &Option<Expr>| -> Result<Option<i64>> {
            Ok(match e {
                Some(e) => match crate::sql::expr::eval(e, &[], ctx)? {
                    Value::Int8(n) => Some(n),
                    Value::Int4(n) => Some(n as i64),
                    _ => None,
                },
                None => None,
            })
        };
        let count = value(&count)?;
        let offset = value(&offset)?.unwrap_or(0).max(0) as u64;
        match (self.lim_state, forward) {
            (LimState::Initial, false) | (LimState::Empty, _) => Ok(None),
            (LimState::Initial, true) => {
                if count.is_some_and(|c| c <= 0) {
                    self.lim_state = LimState::Empty;
                    return Ok(None);
                }
                // The rows up to OFFSET pass, then the window's first.
                loop {
                    let Some(r) = self.qual_move(ex.as_deref_mut(), ctx, true, &qual)? else {
                        self.lim_state = LimState::Empty;
                        return Ok(None);
                    };
                    self.lim_pos += 1;
                    if self.lim_pos > offset {
                        self.lim_state = LimState::InWindow;
                        return Ok(Some(r));
                    }
                }
            }
            (LimState::InWindow, true) => {
                if count.is_some_and(|c| self.lim_pos - offset >= c.max(0) as u64) {
                    self.lim_state = LimState::WindowEnd;
                    return Ok(None);
                }
                match self.qual_move(ex, ctx, true, &qual)? {
                    Some(r) => {
                        self.lim_pos += 1;
                        Ok(Some(r))
                    }
                    None => {
                        self.lim_state = LimState::SubplanEof;
                        Ok(None)
                    }
                }
            }
            (LimState::InWindow, false) => {
                if self.lim_pos <= offset + 1 {
                    self.lim_state = LimState::WindowStart;
                    return Ok(None);
                }
                let r = self.qual_move(ex, ctx, false, &qual)?;
                self.lim_pos -= 1;
                Ok(r)
            }
            (LimState::SubplanEof, true)
            | (LimState::WindowEnd, true)
            | (LimState::WindowStart, false) => Ok(None),
            // Backing up from the input's end: the row before it again.
            (LimState::SubplanEof, false) => {
                let r = self.qual_move(ex, ctx, false, &qual)?;
                self.lim_state = LimState::InWindow;
                Ok(r)
            }
            // Stepping back off the window's end, or forward off its start: the row it was
            // on again, as it was.
            (LimState::WindowEnd, false) | (LimState::WindowStart, true) => {
                self.lim_state = LimState::InWindow;
                Ok(self.last.clone())
            }
        }
    }

    /// The scan's next row in a direction that passes its qual, as returned.
    fn qual_move(
        &mut self,
        mut ex: Option<&mut Exec<'_>>,
        ctx: &ExecCtx,
        forward: bool,
        qual: &Expr,
    ) -> Result<Option<Row>> {
        loop {
            let n = self.rows.len();
            if forward {
                if self.pos > n {
                    return Ok(None);
                }
                if self.pos == n {
                    let more = match ex.as_deref_mut() {
                        Some(e) => e.pull(ctx)?,
                        None => None,
                    };
                    let Some(r) = more else {
                        self.pos = n + 1;
                        return Ok(None);
                    };
                    self.push_row(r);
                }
                self.pos += 1;
            } else {
                if self.pos == 0 {
                    return Ok(None);
                }
                self.pos -= 1;
                if self.pos == 0 {
                    return Ok(None);
                }
            }
            // (As a scan checks them: the first that isn't true ends it, a NULL too.)
            if crate::sql::expr::eval_bool(qual, &self.rows[self.pos - 1], ctx)? {
                break;
            }
        }
        self.visit(ex, ctx).map(Some)
    }

    /// Move the executor one row: the row it lands on, if any.
    fn step(
        &mut self,
        mut ex: Option<&mut Exec<'_>>,
        ctx: &ExecCtx,
        forward: bool,
    ) -> Result<Option<Row>> {
        if ex.as_deref().is_some_and(|e| e.qual.is_some()) {
            return self.step_qual(ex, ctx, forward);
        }
        let n = self.produced();
        if forward {
            if self.pos > n {
                return Ok(None);
            }
            if self.pos == n {
                if let Some(e) = self.late.take() {
                    return Err(e);
                }
                let more = match ex.as_deref_mut() {
                    Some(e) => match e.pull(ctx)? {
                        Some(r) if e.project.is_none() => Some(e.coerce(r, ctx)?),
                        r => r,
                    },
                    None => None,
                };
                let Some(r) = more else {
                    self.pos = n + 1;
                    self.enter_page(true);
                    return Ok(None);
                };
                self.push_row(r);
                if self.ahead > 0 {
                    self.make_more(ex.as_deref_mut(), ctx)?;
                }
            }
            self.pos += 1;
            self.enter_page(true);
        } else {
            if self.pos == 0 {
                return Ok(None);
            }
            if let Some(e) = ex.as_deref()
                && self.at_window_end(e, ctx)?
            {
                self.pos -= 1;
                return Ok(self.last.clone());
            }
            self.pos -= 1;
            self.enter_page(false);
            if self.pos == 0 {
                return Ok(None);
            }
        }
        self.visit(ex, ctx).map(Some)
    }

    /// The scan moved onto row `pos` (`forward` or back): a row on another leaf page than the
    /// one it was on means that page was read afresh in that direction (`Paged`), its rows
    /// put in that read's order.
    fn enter_page(&mut self, forward: bool) {
        let Some(p) = &mut self.paged else { return };
        if p.at.len() != self.rows.len() || self.base != 0 {
            self.paged = None;
            return;
        }
        if self.pos == 0 || self.pos > self.rows.len() {
            p.cur = None;
            return;
        }
        let i = self.pos - 1;
        let page = p.at[i].0;
        if p.cur == Some(page) {
            return;
        }
        p.cur = Some(page);
        let (mut s, mut e) = (i, i + 1);
        while s > 0 && p.at[s - 1].0 == page {
            s -= 1;
        }
        while e < p.at.len() && p.at[e].0 == page {
            e += 1;
        }
        // The scan's own order, each index tuple's rows reversed when read against it.
        let mut order: Vec<usize> = (s..e).collect();
        order.sort_by_key(|&j| p.at[j].2);
        if !forward {
            let mut a = 0;
            while a < order.len() {
                let item = p.at[order[a]].1;
                let mut b = a + 1;
                while b < order.len() && p.at[order[b]].1 == item {
                    b += 1;
                }
                order[a..b].reverse();
                a = b;
            }
        }
        if order.iter().enumerate().all(|(k, &j)| j == s + k) {
            return;
        }
        let at: Vec<_> = order.iter().map(|&j| p.at[j]).collect();
        p.at[s..e].copy_from_slice(&at);
        let rows: Vec<Row> = order.iter().map(|&j| std::mem::take(&mut self.rows[j])).collect();
        for (k, r) in rows.into_iter().enumerate() {
            self.rows[s + k] = r;
        }
        if let Some((_, keys)) = &mut self.keys {
            let ks: Vec<Arc<[u8]>> = order.iter().map(|&j| keys[j].clone()).collect();
            keys[s..e].clone_from_slice(&ks);
        }
    }

    /// Before a scroll cursor over a plain btree index scan first moves back: where each of
    /// its scan's rows is in the index (`Paged`), from the scan run again with its rows'
    /// keys. None (as before: stepping back over the rows passed) when the index or the heap
    /// isn't modelled or a row isn't placed.
    fn page_model(&mut self, ex: Option<&mut Exec<'_>>, ctx: &ExecCtx) -> Result<()> {
        let Some(ex) = ex else { return Ok(()) };
        if self.paged.is_some()
            || self.turned
            || self.base != 0
            || self.streams()
            || ex.fill
            || ex.window.is_some()
            || ex.qual.is_some()
            || ex.qual_limit.is_some()
            || self.keys.as_ref().is_some_and(|(_, k)| k.len() != self.rows.len())
        {
            return Ok(());
        }
        fn scan(p: &Plan) -> Option<&crate::sql::plan::ScanPlan> {
            match p {
                Plan::Scan(s) => Some(s),
                Plan::Project { input, .. } | Plan::Filter { input, .. } => scan(input),
                _ => None,
            }
        }
        let Some(s) = scan(ex.plan) else { return Ok(()) };
        let Some((ix, _)) = s.index.as_ref().filter(|(ix, _)| ix.method == "btree") else { return Ok(()) };
        if !matches!(s.access, crate::sql::plan::Access::Index { .. }) || !replayable(ex.plan) {
            return Ok(());
        }
        let Some((keyed, at)) = keyed_scan(ex.plan) else { return Ok(()) };
        let mut node = crate::exec::nodes::open(&Arc::new(keyed), ctx)?;
        let mut keys = Vec::new();
        while let Some(r) = node.next(ctx)? {
            ctx.check()?;
            match r.get(at) {
                Some(Value::Bytea(k)) => keys.push(k.to_vec()),
                _ => return Ok(()),
            }
        }
        drop(node);
        if keys.len() < self.rows.len() {
            return Ok(());
        }
        let Some(roots) = crate::exec::sizing::row_roots(&s.table, &keys, ctx) else { return Ok(()) };
        let Some(tids) = roots.into_iter().collect::<Option<Vec<_>>>() else { return Ok(()) };
        let want: std::collections::HashSet<_> = tids.iter().copied().collect();
        let Some(places) = crate::exec::sizing::btree_places(s.table.oid, ix.oid, &want, &ctx.sess.db) else {
            return Ok(());
        };
        let Some(mut all) = tids
            .iter()
            .enumerate()
            .map(|(i, t)| places.get(t).map(|&(b, it)| (b, it, i as u32)))
            .collect::<Option<std::collections::VecDeque<_>>>()
        else {
            return Ok(());
        };
        let at: Vec<_> = all.drain(..self.rows.len()).collect();
        let cur = (self.pos >= 1 && self.pos <= at.len()).then(|| at[self.pos - 1].0);
        self.paged = Some(Box::new(Paged { at, ahead: all, cur }));
        Ok(())
    }

    /// A btree scan that ran off an end of its range forgets its place (_bt_readnextpage
    /// invalidates currPos), so the next row in the other direction comes from a scan started
    /// afresh from that end (_bt_first). Started backward it reads each posting list's TIDs
    /// ascending (_bt_readpage), not in the reverse of the order the forward scan gave them:
    /// the rows of a scroll cursor over a plain btree index scan are put in the fresh
    /// backward scan's order (reversed, the cursor being after its last row) when it turns
    /// back at the end, and in the forward scan's again when it turns at its start.
    fn restart_scan(&mut self, ex: Option<&mut Exec<'_>>, ctx: &ExecCtx, forward: bool) -> Result<()> {
        let Some(ex) = ex else { return Ok(()) };
        let turns = if forward { self.turned && self.pos == 0 } else { !self.turned && *ex.done && self.pos == self.produced() + 1 };
        if !turns || ex.fill || ex.window.is_some() || ex.qual_limit.is_some() {
            return Ok(());
        }
        // (The scan under projections and filters: those pass its rows on as they come.)
        fn scan(p: &mut Plan) -> Option<&mut crate::sql::plan::ScanPlan> {
            match p {
                Plan::Scan(s) => Some(s),
                Plan::Project { input, .. } | Plan::Filter { input, .. } => scan(Arc::make_mut(input)),
                _ => None,
            }
        }
        let mut plan = (**ex.plan).clone();
        let Some(s) = scan(&mut plan) else { return Ok(()) };
        let btree = s.index.as_ref().is_some_and(|(ix, _)| ix.method == "btree");
        if !btree || !matches!(s.access, crate::sql::plan::Access::Index { .. }) || !replayable(ex.plan) {
            return Ok(());
        }
        let plan = if forward {
            ex.plan.clone()
        } else {
            s.reverse = !s.reverse;
            Arc::new(plan)
        };
        let mut node = crate::exec::nodes::open_need(&plan, ex.scan_need(), ctx)?;
        let mut rows = Vec::new();
        while let Some(r) = node.next(ctx)? {
            ctx.check()?;
            rows.push(if ex.project.is_none() && ex.qual.is_none() { ex.coerce(r, ctx)? } else { r });
        }
        drop(node);
        self.rows.clear();
        self.base = 0;
        if let Some((_, keys)) = &mut self.keys {
            keys.clear();
        }
        for r in rows {
            self.push_row(r);
        }
        if !forward {
            self.rows.reverse();
            if let Some((_, keys)) = &mut self.keys {
                keys.reverse();
            }
            self.pos = self.rows.len() + 1;
        }
        self.turned = !forward;
        self.rerun = false;
        Ok(())
    }

    /// PortalRunSelect: up to `count` rows in one direction (FETCH_ALL: all); returned when
    /// `dest`. With how many it processed.
    fn select(
        &mut self,
        mut ex: Option<&mut Exec<'_>>,
        ctx: &ExecCtx,
        forward: bool,
        count: i64,
        dest: bool,
    ) -> Result<(Vec<Row>, u64)> {
        let mut out = Vec::new();
        if !forward && !self.scroll {
            return Err(backward_err());
        }
        if (if forward { self.at_end } else { self.at_start }) || count <= 0 {
            return Ok((out, 0));
        }
        if !forward {
            self.page_model(ex.as_deref_mut(), ctx)?;
        }
        if self.paged.is_none() {
            self.restart_scan(ex.as_deref_mut(), ctx, forward)?;
        }
        let mut n: u64 = 0;
        while count == FETCH_ALL || n < count as u64 {
            let Some(r) = self.step(ex.as_deref_mut(), ctx, forward)? else {
                break;
            };
            n += 1;
            if dest {
                out.push(r);
            }
        }
        let all = count == FETCH_ALL || n < count as u64;
        if forward {
            if n > 0 {
                self.at_start = false;
            }
            if all {
                self.at_end = true;
            }
            self.portal_pos += n;
        } else {
            if n > 0 && self.at_end {
                self.at_end = false;
                self.portal_pos += 1;
            }
            if all {
                self.at_start = true;
                self.portal_pos = 0;
            } else {
                self.portal_pos -= n;
            }
        }
        Ok((out, n))
    }

    /// DoPortalRewind: back before the first row (nothing is evaluated).
    fn rewind(&mut self) -> Result<()> {
        if self.at_start && !self.at_end {
            return Ok(());
        }
        if !self.scroll {
            return Err(backward_err());
        }
        self.pos = 0;
        // (ExecutorRewind: the index scan starts again from its first page.)
        if let Some(p) = &mut self.paged {
            p.cur = None;
        }
        self.at_start = true;
        self.at_end = false;
        self.portal_pos = 0;
        self.lim_pos = 0;
        self.lim_state = LimState::Initial;
        Ok(())
    }

    /// DoPortalRunFetch: FETCH / MOVE (`count` as FetchStmt's `how_many`), turned into
    /// executor runs the way PostgreSQL does, rows passed on the way evaluated too.
    fn run_fetch(
        &mut self,
        mut ex: Option<&mut Exec<'_>>,
        ctx: &ExecCtx,
        dir: pb::FetchDirection,
        count: i64,
        dest: bool,
    ) -> Result<(Vec<Row>, u64)> {
        use pb::FetchDirection as D;
        let (mut forward, mut count) = match dir {
            D::FetchBackward => (count < 0, count.saturating_abs()),
            D::FetchAbsolute => {
                if count > 0 {
                    if count - 1 <= (self.portal_pos / 2) as i64 {
                        self.rewind()?;
                        if count > 1 {
                            self.select(ex.as_deref_mut(), ctx, true, count - 1, false)?;
                        }
                    } else {
                        let mut pos = self.portal_pos as i64;
                        if self.at_end {
                            pos += 1;
                        }
                        if count <= pos {
                            self.select(ex.as_deref_mut(), ctx, false, pos - count + 1, false)?;
                        } else if count > pos + 1 {
                            self.select(ex.as_deref_mut(), ctx, true, count - pos - 1, false)?;
                        }
                    }
                    return self.select(ex, ctx, true, 1, dest);
                }
                if count < 0 {
                    self.select(ex.as_deref_mut(), ctx, true, FETCH_ALL, false)?;
                    if count < -1 {
                        self.select(ex.as_deref_mut(), ctx, false, -count - 1, false)?;
                    }
                    return self.select(ex, ctx, false, 1, dest);
                }
                self.rewind()?;
                return self.select(ex, ctx, true, 0, dest);
            }
            D::FetchRelative => {
                if count > 0 {
                    if count > 1 {
                        self.select(ex.as_deref_mut(), ctx, true, count - 1, false)?;
                    }
                    return self.select(ex, ctx, true, 1, dest);
                }
                if count < 0 {
                    if count < -1 {
                        self.select(ex.as_deref_mut(), ctx, false, -count - 1, false)?;
                    }
                    return self.select(ex, ctx, false, 1, dest);
                }
                (true, 0)
            }
            _ => (count >= 0, count.saturating_abs()),
        };
        // FETCH 0: the current row again, by backing up one and fetching it.
        if count == 0 {
            let on_row = !self.at_start && !self.at_end;
            if !dest {
                return Ok((Vec::new(), on_row as u64));
            }
            if on_row {
                self.select(ex.as_deref_mut(), ctx, false, 1, false)?;
                count = 1;
                forward = true;
            }
        }
        // MOVE BACKWARD ALL rewinds.
        if !forward && count == FETCH_ALL && !dest {
            let mut n = self.portal_pos;
            if n > 0 && !self.at_end {
                n -= 1;
            }
            self.rewind()?;
            return Ok((Vec::new(), n));
        }
        self.select(ex, ctx, forward, count, dest)
    }

    /// PersistHoldablePortal: run the query into a store, all of it again for a SCROLL
    /// cursor (its target list evaluated anew), else what is left; the position kept.
    fn persist(&mut self, ctx: &ExecCtx) -> Result<()> {
        if self.lazy.is_none() {
            return Ok(());
        }
        let (rows, keys) = self.with_executor(ctx, |c, mut ex, ctx| {
            if c.scroll {
                c.pos = 0;
                c.lim_pos = 0;
                c.lim_state = LimState::Initial;
            } else if c.at_end {
                c.pos = c.produced() + 1;
            }
            let mut rows = Vec::new();
            let mut keys = Vec::new();
            while let Some(r) = c.step(ex.as_deref_mut(), ctx, true)? {
                rows.push(r);
                if let Some((_, k)) = &c.keys {
                    let key = if c.pos <= c.base {
                        c.current_key.as_ref().ok_or_else(|| crate::error::internal("missing streamed cursor key"))?
                    } else {
                        &k[c.pos - 1 - c.base]
                    };
                    keys.push(key.clone());
                }
            }
            Ok((rows, keys))
        })?;
        if let Some(mut lazy) = self.lazy.take() {
            lazy.close()?;
        }
        self.projected = false;
        self.ahead = 0;
        self.last = None;
        self.current_key = None;
        self.paged = None;
        self.rows = rows;
        self.base = 0;
        self.plain = false;
        self.rerun = false;
        if let Some((_, k)) = &mut self.keys {
            *k = keys;
        }
        self.pos = if self.at_end {
            self.rows.len() + 1
        } else if self.scroll {
            self.portal_pos as usize
        } else {
            0
        };
        Ok(())
    }

    /// The storage key of the row the cursor is on, for `WHERE CURRENT OF` in a scan of
    /// `table` (execCurrentOf); None when that row is another member's of the inheritance
    /// tree the cursor reads.
    pub fn current_key(
        &self,
        name: &str,
        table: u32,
        table_name: &str,
        cat: &crate::catalog::Catalog,
    ) -> Result<Option<Arc<[u8]>>> {
        let refused = |what: String| Err(Error::new(code::INVALID_CURSOR_STATE, format!("cursor \"{name}\" {what}")));
        // A holdable cursor's rows are a store once its transaction has committed; a failed
        // portal has no executor either (execCurrentOf: no QueryDesc).
        if (self.hold && self.lazy.is_none()) || self.failed {
            return refused("is held from a previous transaction".into());
        }
        // (Of this table itself, not of its tree: a partition the plan left out is an error, one that didn't
        // give the row isn't.)
        let locked = !self.marks.is_empty();
        let references = self.marks.iter().filter(|o| **o == table).count();
        if references > 1 {
            return refused(format!("has multiple FOR UPDATE/SHARE references to table \"{table_name}\""));
        }
        let found = match (&self.keys, &self.simple) {
            (None, _) => None,
            (Some((_, keys)), _) if locked => (references == 1).then_some(keys),
            (Some((_, keys)), Some(scans)) => (scans.iter().filter(|o| **o == table).count() == 1).then_some(keys),
            (Some((t, keys)), None) => (*t == table || cat.inheritors(*t).contains(&table)).then_some(keys),
        };
        let Some(keys) = found else {
            return match locked {
                true => refused(format!("does not have a FOR UPDATE/SHARE reference to table \"{table_name}\"")),
                false => refused(format!("is not a simply updatable scan of table \"{table_name}\"")),
            };
        };
        if self.pos == 0 || self.pos > self.produced() {
            return refused("is not positioned on a row".into());
        }
        let key = if self.pos <= self.base {
            self.current_key.clone().ok_or_else(|| crate::error::internal("missing cursor current key"))?
        } else {
            keys[self.pos - 1 - self.base].clone()
        };
        let of_table = |k: &[u8]| k.get(..4).is_none_or(|b| b == table.to_be_bytes());
        Ok(match key.starts_with(&MULTI_KEY) {
            true => split_multi_key(&key).into_iter().find(|k| of_table(k)).map(Arc::from),
            false => of_table(&key).then_some(key),
        })
    }
}

/// Calls hidden in operator/domain nodes are not all visited by Expr::walk.
/// Keep this cursor-local: only immutable builtins may be replayed unobservably.
fn replayable_expr(expr: &Expr) -> bool {
    let builtin = |f: &crate::sql::func::FuncDef| f.oid < 16384 && f.volatility == 'i';
    let mut safe = expr.is_immutable();
    expr.walk(&mut |e| {
        safe &= match e {
            Expr::Subquery(_) | Expr::RowCompare(_) => false,
            Expr::Call(f, ..) | Expr::IsDistinct(_, _, _, f)
            | Expr::NullIf(_, _, f, _) | Expr::MinMax(_, _, _, f) => builtin(f),
            Expr::InList(_, items, _) => items.iter().all(|(_, f)| builtin(f)),
            Expr::ArrayOp { op, .. } => builtin(op),
            // Even an IMMUTABLE domain check can raise a notice. It must run
            // once per row passed, including backward passes through a scan.
            Expr::CoerceToDomain(_, d) => d.tag,
            _ => true,
        };
    });
    safe
}

/// The scan under `plan`'s projections and filters, returning each row's storage key too:
/// the plan and the key's column. (A scroll cursor's page model reads its scan's rows' keys:
/// `Cursor::page_model`.)
fn keyed_scan(plan: &Plan) -> Option<(Plan, usize)> {
    // (With system columns, the key goes before them: expressions over them move up one.)
    fn go(p: &Plan) -> Option<(Plan, usize, bool)> {
        match p {
            // (A cursor's scan may return its rows' keys already.)
            Plan::Scan(s) if s.with_key => Some((p.clone(), s.table.columns.len(), false)),
            Plan::Scan(s) => {
                let mut s = s.clone();
                s.with_key = true;
                let key = s.table.columns.len();
                if s.sys {
                    let shift = |f: &Expr| f.clone().remap_cols(&|i| if i >= key { i + 1 } else { i });
                    s.filter = s.filter.as_ref().map(shift);
                    s.secured = s.secured.as_ref().map(|l| std::sync::Arc::new(l.iter().map(|l| l.iter().map(shift).collect()).collect()));
                }
                let sys = s.sys;
                Some((Plan::Scan(s), key, sys))
            }
            Plan::Project { input, .. } => go(input),
            Plan::Filter { input, pred } => {
                let (i, key, sys) = go(input)?;
                let pred = if sys { pred.clone().remap_cols(&|c| if c >= key { c + 1 } else { c }) } else { pred.clone() };
                Some((Plan::Filter { input: Arc::new(i), pred }, key, sys))
            }
            _ => None,
        }
    }
    go(plan).map(|(p, key, _)| (p, key))
}

/// Restarting is safe only for immutable expressions over ordinary stored rows.
/// Function/CTE scans and sorts keep executor state even when their functions are STABLE.
fn replayable(plan: &Plan) -> bool {
    let shape = match plan {
        Plan::Scan(s) => s.mark.is_none() && s.sample.is_none() && !s.table.is_foreign(),
        Plan::Filter { input, .. } | Plan::Project { input, .. } | Plan::Limit { input, .. } => replayable(input),
        Plan::Append { inputs, .. } => inputs.iter().all(|p| replayable(p)),
        _ => false,
    };
    if !shape {
        return false;
    }
    let mut exprs = Vec::new();
    crate::sql::explain::node_exprs(plan, &mut exprs);
    if let Plan::Scan(s) = plan {
        fn bounds<'a>(b: &'a crate::sql::plan::IndexBounds, out: &mut Vec<&'a Expr>) {
            out.extend(&b.eq);
            out.extend(b.any.as_ref());
            out.extend(b.lower.iter().map(|(e, _)| e));
            out.extend(b.upper.iter().map(|(e, _)| e));
            out.extend(b.order.iter().map(|k| &k.expr));
            if let Some(skip) = &b.skip {
                bounds(&skip.bounds, out);
            }
        }
        if let Some((_, b)) = &s.index {
            bounds(b, &mut exprs);
        }
        exprs.extend(s.current_of.as_ref());
    }
    exprs.into_iter().all(replayable_expr)
}

/// Whether a cursor over `plan` is scrollable when declared without [NO] SCROLL: PostgreSQL's
/// `ExecSupportsBackwardScan`, read off the plan PostgreSQL would build, and no row locks.
pub fn scrollable(plan: &Plan) -> bool {
    fn go(p: &Plan) -> bool {
        match p {
            // (A bitmap heap scan can't; an index scan as its access method says,
            // amcanbackward.)
            Plan::Scan(s) => {
                s.mark.is_none()
                    && match &s.access {
                        crate::sql::plan::Access::Bitmap(..) => false,
                        crate::sql::plan::Access::Index { .. } => s
                            .index
                            .as_ref()
                            .is_none_or(|(ix, _)| matches!(ix.method.as_str(), "btree" | "hash")),
                        _ => true,
                    }
            }
            // The binder represents a non-inlined FROM call as a Join carrying
            // FromCall; EXPLAIN exposes the same node as Function Scan.
            Plan::Join { kind, left, meta, .. }
                if matches!(kind, crate::sql::plan::JoinKind::Inner | crate::sql::plan::JoinKind::Left)
                    && matches!(&**left, Plan::One) && meta.from_call.is_some() => true,
            Plan::Join { kind: crate::sql::plan::JoinKind::Inner, left, right, cond: None, hash: None, nleft: 0, .. }
                if matches!(&**left, Plan::One) => go(right),
            Plan::SysScan { .. }
            | Plan::FunctionScan { .. }
            | Plan::PlCall { .. }
            | Plan::CteScan { .. }
            | Plan::Sort { .. } => true,
            // A one-row VALUES is a Result.
            Plan::Values { rows, .. } => rows.len() > 1,
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::Limit { input, .. }
            | Plan::With { body: input, .. }
            | Plan::Barrier { input, .. } | Plan::Context { input, .. } => go(input),
            Plan::Append { inputs, .. } => inputs.iter().all(|i| go(i)),
            _ => false,
        }
    }
    go(plan)
}

/// Whether what a cursor over `plan` can do (`scrollable`, `keyed_plan`) depends on choices
/// only the plan PostgreSQL builds shows (`explain::cursor_plan`): a sort it may replace
/// with an ordered path (an index, a join, an incremental sort) or an Append it may merge.
pub fn plan_decides(plan: &Plan) -> bool {
    match plan {
        Plan::Sort { .. } | Plan::Append { .. } => true,
        Plan::Filter { input, .. }
        | Plan::Project { input, .. }
        | Plan::Limit { input, .. }
        | Plan::With { body: input, .. }
        | Plan::Barrier { input, .. }
        | Plan::Context { input, .. } => plan_decides(input),
        _ => false,
    }
}

/// `plan` changed to also return each row's storage key as a trailing column, when it is a
/// simple scan of one table (what `WHERE CURRENT OF` can address): the table's oid too.
pub fn keyed_plan(plan: &Plan) -> Option<(Plan, u32)> {
    // `sh`: the scan's row has system columns, which the key inserted at this position
    // moves up one: expressions over that row are renumbered.
    fn fix(e: &Expr, sh: Option<usize>) -> Expr {
        match sh {
            Some(n) => e.clone().remap_cols(&|i| if i >= n { i + 1 } else { i }),
            None => e.clone(),
        }
    }
    fn go(p: &Plan) -> Option<(Plan, u32, usize, Option<usize>)> {
        Some(match p {
            Plan::Scan(s) if !s.with_key => {
                let mut s = s.clone();
                s.with_key = true;
                let key = s.table.columns.len();
                let sh = s.sys.then_some(key);
                if sh.is_some() {
                    s.filter = s.filter.as_ref().map(|f| fix(f, sh));
                    s.secured = s.secured.as_ref().map(|l| std::sync::Arc::new(l.iter().map(|l| l.iter().map(|f| fix(f, sh)).collect()).collect()));
                    s.access = match &s.access {
                        crate::sql::plan::Access::Tid { quals, removed } => {
                            crate::sql::plan::Access::Tid {
                                quals: quals.iter().map(|q| fix(q, sh)).collect(),
                                removed: removed.iter().map(|q| fix(q, sh)).collect(),
                            }
                        }
                        crate::sql::plan::Access::TidRange(q) => {
                            crate::sql::plan::Access::TidRange(q.iter().map(|q| fix(q, sh)).collect())
                        }
                        crate::sql::plan::Access::Seq => crate::sql::plan::Access::Seq,
                        crate::sql::plan::Access::Unplanned => crate::sql::plan::Access::Unplanned,
                        // (Index conditions over system columns: not renumbered here.)
                        _ => return None,
                    };
                }
                let oid = s.table.oid;
                (Plan::Scan(s), oid, key, sh)
            }
            Plan::Filter { input, pred } => {
                let (i, oid, key, sh) = go(input)?;
                (
                    Plan::Filter {
                        input: Arc::new(i),
                        pred: fix(pred, sh),
                    },
                    oid,
                    key,
                    sh,
                )
            }
            Plan::Project { input, exprs } => {
                let (i, oid, key, sh) = go(input)?;
                let mut exprs: Vec<Expr> = exprs.iter().map(|e| fix(e, sh)).collect();
                exprs.push(Expr::Col(key, DataType::Bytea));
                let at = exprs.len() - 1;
                (
                    Plan::Project {
                        input: Arc::new(i),
                        exprs,
                    },
                    oid,
                    at,
                    None,
                )
            }
            Plan::Sort { input, keys } => {
                let (i, oid, key, sh) = go(input)?;
                (
                    Plan::Sort {
                        input: Arc::new(i),
                        keys: keys
                            .iter()
                            .map(|k| crate::sql::plan::SortKey {
                                expr: fix(&k.expr, sh),
                                ..k.clone()
                            })
                            .collect(),
                    },
                    oid,
                    key,
                    sh,
                )
            }
            Plan::Limit {
                input,
                limit,
                offset,
                with_ties,
                sorted,
            } => {
                let (i, oid, key, sh) = go(input)?;
                (
                    Plan::Limit {
                        input: Arc::new(i),
                        limit: limit.clone(),
                        offset: offset.clone(),
                        with_ties: with_ties.clone(),
                        sorted: *sorted,
                    },
                    oid,
                    key,
                    sh,
                )
            }
            // An inheritance tree's scans, or a UNION ALL's (search_plan_tree descends an
            // Append): each row's key names its own table.
            Plan::Append { inputs, inh, .. } => {
                let mut out = Vec::with_capacity(inputs.len());
                let mut first: Option<(u32, usize)> = None;
                for p in inputs {
                    let (i, oid, key, sh) = go(p)?;
                    if sh.is_some() || first.is_some_and(|(_, k)| k != key) {
                        return None;
                    }
                    first.get_or_insert((oid, key));
                    out.push(Arc::new(i));
                }
                let (oid, key) = first?;
                (
                    Plan::Append {
                        inputs: out,
                        inh: inh.clone(),
                        alias: None,
                        pw: None,
                        tree: None,
                    },
                    oid,
                    key,
                    None,
                )
            }
            // The level's rows locked at its top: its locked relations' keys are there
            // already (a row mark's, execCurrentOf), one or several (`marked_keyed_plan`).
            Plan::LockRows {
                input,
                marks,
                width,
            } => {
                let locked: Vec<&crate::sql::plan::LockMark> =
                    marks.iter().filter(|m| m.lock.is_some()).collect();
                let (key, oid) = match locked.as_slice() {
                    [] => return None,
                    [m] => (Expr::Col(m.col, DataType::Bytea), m.tables.first()?.oid),
                    _ => (
                        Expr::Array(
                            locked.iter().map(|m| Expr::Col(m.col, DataType::Bytea)).collect(),
                            DataType::Array(Box::new(DataType::Bytea)),
                        ),
                        0,
                    ),
                };
                let mut exprs: Vec<Expr> = (0..*width).map(|i| Expr::Col(i, DataType::Text)).collect();
                exprs.push(key);
                let mut keyed = Vec::with_capacity(marks.len());
                for m in marks.iter() {
                    keyed.push(crate::sql::plan::LockMark {
                        col: exprs.len(),
                        ..m.clone()
                    });
                    exprs.push(Expr::Col(m.col, DataType::Bytea));
                }
                (
                    Plan::LockRows {
                        input: Arc::new(Plan::Project {
                            input: input.clone(),
                            exprs,
                        }),
                        marks: Arc::new(keyed),
                        width: width + 1,
                    },
                    oid,
                    *width,
                    None,
                )
            }
            _ => return None,
        })
    }
    let Some((p, oid, key, _)) = go(plan) else {
        return marked_keyed_plan(plan);
    };
    // The key must come last: project it there when the scan's own row is the output.
    let width = crate::sql::binder::plan_width(&p);
    if key + 1 == width {
        return Some((p, oid));
    }
    let mut exprs: Vec<Expr> = (0..width)
        .filter(|i| *i != key)
        .map(|i| Expr::Col(i, DataType::Text))
        .collect();
    exprs.push(Expr::Col(key, DataType::Bytea));
    Some((
        Plan::Project {
            input: Arc::new(p),
            exprs,
        },
        oid,
    ))
}

/// A query over a join locking rows (FOR UPDATE / SHARE): `plan` changed to also return the
/// storage keys of the rows its locking scans read, as a trailing array (oid 0), or as
/// one key when there is one such scan. `WHERE CURRENT OF` then takes the row of the table
/// it names (execCurrentOf's row marks).
fn marked_keyed_plan(plan: &Plan) -> Option<(Plan, u32)> {
    use crate::sql::binder::plan_width;
    /// The plan with the keys appended; old output position -> new; the keys' positions
    /// and tables.
    type Keyed = (Plan, Vec<usize>, Vec<(usize, u32)>);
    fn go(p: &Plan) -> Option<Keyed> {
        let ident = |n: usize| (0..n).collect::<Vec<usize>>();
        Some(match p {
            Plan::Scan(s) if s.mark.is_some() && !s.with_key && !s.sys => {
                let mut s = s.clone();
                s.with_key = true;
                let n = s.table.columns.len();
                let oid = s.table.oid;
                (Plan::Scan(s), ident(n), vec![(n, oid)])
            }
            Plan::Scan(_) | Plan::Values { .. } | Plan::FunctionScan { .. } | Plan::One => {
                (p.clone(), ident(plan_width(p)), Vec::new())
            }
            Plan::Filter { input, pred } => {
                let (i, map, keys) = go(input)?;
                let pred = pred.clone().remap_cols(&|c| map.get(c).copied().unwrap_or(c));
                (
                    Plan::Filter {
                        input: Arc::new(i),
                        pred,
                    },
                    map,
                    keys,
                )
            }
            Plan::Project { input, exprs } => {
                let (i, map, keys) = go(input)?;
                let mut out: Vec<Expr> = exprs
                    .iter()
                    .map(|e| e.clone().remap_cols(&|c| map.get(c).copied().unwrap_or(c)))
                    .collect();
                let n = out.len();
                let mut nkeys = Vec::with_capacity(keys.len());
                for (k, oid) in keys {
                    nkeys.push((out.len(), oid));
                    out.push(Expr::Col(k, DataType::Bytea));
                }
                (
                    Plan::Project {
                        input: Arc::new(i),
                        exprs: out,
                    },
                    ident(n),
                    nkeys,
                )
            }
            Plan::Sort { input, keys: sk } => {
                let (i, map, keys) = go(input)?;
                let sk = sk
                    .iter()
                    .map(|k| crate::sql::plan::SortKey {
                        expr: k.expr.clone().remap_cols(&|c| map.get(c).copied().unwrap_or(c)),
                        ..k.clone()
                    })
                    .collect();
                (
                    Plan::Sort {
                        input: Arc::new(i),
                        keys: sk,
                    },
                    map,
                    keys,
                )
            }
            Plan::Limit {
                input,
                limit,
                offset,
                with_ties: None,
                sorted,
            } => {
                let (i, map, keys) = go(input)?;
                (
                    Plan::Limit {
                        input: Arc::new(i),
                        limit: limit.clone(),
                        offset: offset.clone(),
                        with_ties: None,
                        sorted: *sorted,
                    },
                    map,
                    keys,
                )
            }
            // An inheritance tree's scans: each keyed alike (a key names its own table).
            Plan::Append {
                inputs,
                inh: inh @ Some(_),
                ..
            } => {
                let mut out = Vec::with_capacity(inputs.len());
                let mut first: Option<(Vec<usize>, Vec<(usize, u32)>)> = None;
                for i in inputs {
                    let (p, map, keys) = go(i)?;
                    match &first {
                        Some((m, k))
                            if *m != map
                                || k.iter().map(|x| x.0).ne(keys.iter().map(|x| x.0)) =>
                        {
                            return None;
                        }
                        Some(_) => {}
                        None => first = Some((map, keys)),
                    }
                    out.push(Arc::new(p));
                }
                let (map, keys) = first?;
                (
                    Plan::Append {
                        inputs: out,
                        inh: inh.clone(),
                        alias: None,
                        pw: None,
                        tree: None,
                    },
                    map,
                    keys,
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
                use crate::sql::plan::JoinKind;
                let (l, lmap, lkeys) = go(left)?;
                let (r, rmap, rkeys) = go(right)?;
                let semi = matches!(kind, JoinKind::Semi | JoinKind::Anti);
                if semi && !rkeys.is_empty() {
                    return None;
                }
                let wl = plan_width(&l);
                let wr = plan_width(&r);
                let (nl, nr) = (*nleft, *nright);
                let comb = |c: usize| {
                    if c < nl {
                        lmap.get(c).copied().unwrap_or(c)
                    } else {
                        wl + rmap.get(c - nl).copied().unwrap_or(c - nl)
                    }
                };
                let lm = |c: usize| lmap.get(c).copied().unwrap_or(c);
                let rm = |c: usize| rmap.get(c).copied().unwrap_or(c);
                let cond = cond.clone().map(|e| e.remap_cols(&comb));
                let hash = hash.clone().map(|(a, b)| {
                    (
                        a.into_iter().map(|e| e.remap_cols(&lm)).collect(),
                        b.into_iter().map(|e| e.remap_cols(&rm)).collect(),
                    )
                });
                let params = params.iter().map(|e| e.clone().remap_cols(&lm)).collect();
                let map: Vec<usize> = (0..nl + if semi { 0 } else { nr }).map(comb).collect();
                let mut keys = lkeys;
                keys.extend(rkeys.into_iter().map(|(k, o)| (wl + k, o)));
                (
                    Plan::Join {
                        kind: *kind,
                        left: Arc::new(l),
                        right: Arc::new(r),
                        cond,
                        hash,
                        params,
                        nleft: wl,
                        nright: wr,
                        meta: meta.clone(),
                    },
                    map,
                    keys,
                )
            }
            _ => return None,
        })
    }
    let (p, map, keys) = go(plan)?;
    if keys.is_empty() {
        return None;
    }
    let mut exprs: Vec<Expr> = map.iter().map(|&c| Expr::Col(c, DataType::Text)).collect();
    let oid = match keys.as_slice() {
        [(k, oid)] => {
            exprs.push(Expr::Col(*k, DataType::Bytea));
            *oid
        }
        _ => {
            let ty = DataType::Array(Box::new(DataType::Bytea));
            exprs.push(Expr::Array(
                keys.iter().map(|(k, _)| Expr::Col(*k, DataType::Bytea)).collect(),
                ty,
            ));
            0
        }
    };
    Some((
        Plan::Project {
            input: Arc::new(p),
            exprs,
        },
        oid,
    ))
}

/// A row's storage keys of several locking scans, as one key (`marked_keyed_plan`): a
/// marker no table's key starts with (oid 0xFFFFFFFF), then each key length-prefixed.
const MULTI_KEY: [u8; 4] = [0xFF; 4];

fn multi_key(items: &[Value]) -> Arc<[u8]> {
    let mut out = MULTI_KEY.to_vec();
    for v in items {
        let k: &[u8] = match v {
            Value::Bytea(k) => k,
            _ => &[],
        };
        out.extend_from_slice(&(k.len() as u32).to_be_bytes());
        out.extend_from_slice(k);
    }
    Arc::from(out)
}

fn split_multi_key(key: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut rest = &key[MULTI_KEY.len()..];
    while rest.len() >= 4 {
        let n = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        let Some(k) = rest.get(4..4 + n) else { break };
        out.push(k);
        rest = &rest[4 + n..];
    }
    out
}

/// DECLARE / FETCH / MOVE / CLOSE run through SPI (a SQL function's statement, PL/pgSQL's
/// EXECUTE): the cursors are the session's, as the top-level commands' are. None for other
/// statements.
pub fn spi_cursor_stmt(
    ctx: &ExecCtx,
    node: &pg_query::NodeEnum,
    sql: &str,
    params: &[(Value, DataType)],
) -> Option<Result<String>> {
    use pg_query::NodeEnum as N;
    const CURSOR_OPT_SCROLL: i32 = 0x0002;
    const CURSOR_OPT_NO_SCROLL: i32 = 0x0004;
    const CURSOR_OPT_HOLD: i32 = 0x0020;
    Some(match node {
        N::DeclareCursorStmt(s) => (|| {
            let hold = s.options & CURSOR_OPT_HOLD != 0;
            let q = s.query.as_deref().ok_or_else(|| crate::error::internal("DECLARE"))?;
            if !matches!(
                crate::sql::binder::ast::inner(q),
                Some(pg_query::NodeEnum::SelectStmt(_))
            ) {
                return Err(Error::new(
                    code::INVALID_CURSOR_DEFINITION,
                    "DECLARE CURSOR must be a SELECT statement",
                ));
            }
            let types: Vec<_> = params.iter().map(|p| p.1.clone()).collect();
            let bind = |ctx: &ExecCtx| {
                let mut b = crate::sql::binder::Binder::new(ctx, types.clone());
                b.transitions = crate::sql::binder::Transitions::Analyzed;
                b.bind_statement(q)
            };
            let bq = crate::sql::binder::perms::locked(ctx, bind(ctx)?, |b| &b.perms, bind)?;
            if bq.plan.modifies() {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    "DECLARE CURSOR must not contain data-modifying statements in WITH",
                ));
            }
            check_read_only(s)?;
            if hold && ctx.sess.security_restricted() {
                return Err(Error::new(
                    code::INSUFFICIENT_PRIVILEGE,
                    "cannot create a cursor WITH HOLD within security-restricted operation",
                ));
            }
            if ctx.sess.cursors.borrow().contains_key(&s.portalname) {
                return Err(Error::new(
                    code::DUPLICATE_CURSOR,
                    format!("cursor \"{}\" already exists", s.portalname),
                ));
            }
            bq.check_perms(ctx)?;
            let keyed = keyed_plan(&bq.plan);
            let scroll = if s.options & (CURSOR_OPT_SCROLL | CURSOR_OPT_NO_SCROLL) == 0 {
                scrollable(&bq.plan)
            } else {
                s.options & CURSOR_OPT_SCROLL != 0
            };
            let plan = match &keyed {
                Some((plan, _)) => Arc::new(plan.clone()),
                None => bq.plan.clone(),
            };
            let lazy = Lazy::new(ctx, plan, Rc::new(Vec::new()), None, ctx.kept_new())
                .in_routine(ctx)?
                .with_params(params.iter().map(|p| p.0.clone()).collect())
                .for_cursor(ctx, scroll)?;
            let mut c = Cursor::new_lazy(
                bq.cols.clone(),
                lazy,
                keyed.map(|k| k.1),
                hold,
                scroll,
                sql.to_string(),
                crate::session::Session::now(),
            );
            c.subxact = ctx.txn.borrow().subtxn_depth();
            c.rels = bq.perms.rels.iter().map(|r| r.oid).collect();
            c.row_marks = has_row_marks(&bq.plan);
            ctx.sess
                .cursors
                .borrow_mut()
                .insert(s.portalname.clone(), Box::new(c));
            Ok("DECLARE CURSOR".to_string())
        })(),
        N::FetchStmt(s) => (|| {
            let dir = pb::FetchDirection::try_from(s.direction)
                .unwrap_or(pb::FetchDirection::FetchForward);
            let Some((out, _, n)) = fetch(ctx, &s.portalname, dir, s.how_many, !s.ismove)? else {
                return Err(Error::new(
                    code::INVALID_CURSOR_NAME,
                    format!("cursor \"{}\" does not exist", s.portalname),
                ));
            };
            Ok(if s.ismove {
                format!("MOVE {n}")
            } else {
                format!("FETCH {}", out.len())
            })
        })(),
        N::ClosePortalStmt(s) => {
            if s.portalname.is_empty() {
                remove_all(ctx.sess).and_then(|all| all.into_iter().try_for_each(|c| c.close())).map(|()| "CLOSE CURSOR ALL".to_string())
            } else {
                match remove(ctx.sess, &s.portalname) {
                    Err(e) => Err(e),
                    Ok(Some(c)) => c.close().map(|()| "CLOSE CURSOR".to_string()),
                    Ok(None) => Err(Error::new(code::INVALID_CURSOR_NAME, format!("cursor \"{}\" does not exist", s.portalname))),
                }
            }
        }
        _ => return None,
    })
}

/// transformDeclareCursorStmt: a cursor whose query has a locking clause (FOR UPDATE ...) can't
/// be WITH HOLD, SCROLL or INSENSITIVE: those must be READ ONLY.
pub fn check_read_only(s: &pb::DeclareCursorStmt) -> Result<()> {
    use crate::sql::binder::ast::inner;
    const SCROLL: i32 = 0x0002;
    const INSENSITIVE: i32 = 0x0008;
    const HOLD: i32 = 0x0020;
    if s.options & (SCROLL | INSENSITIVE | HOLD) == 0 {
        return Ok(());
    }
    let Some(pg_query::NodeEnum::SelectStmt(sel)) = s.query.as_deref().and_then(inner) else {
        return Ok(());
    };
    let clauses: Vec<&pb::LockingClause> = sel
        .locking_clause
        .iter()
        .filter_map(|n| -> Option<&pb::LockingClause> {
            match inner(n) {
                Some(pg_query::NodeEnum::LockingClause(l)) => Some(l),
                _ => None,
            }
        })
        .collect();
    let Some(first) = clauses.first() else {
        return Ok(());
    };
    // The first row mark is the first relation the first clause locks (its first OF name, else
    // the first FROM item); clauses locking it again make it the strongest of theirs
    // (applyLockingClause).
    let name_of = |n: &pg_query::protobuf::Node| match inner(n) {
        Some(pg_query::NodeEnum::RangeVar(r)) => Some(r.alias.as_ref().map_or(r.relname.clone(), |a| a.aliasname.clone())),
        _ => None,
    };
    let ctes: Vec<&str> = sel.with_clause.iter().flat_map(|w| &w.ctes).filter_map(|n| match inner(n) {
        Some(pg_query::NodeEnum::CommonTableExpr(c)) => Some(c.ctename.as_str()),
        _ => None,
    }).collect();
    fn first_from(n: &pb::Node, ctes: &[&str]) -> Option<String> {
        match inner(n) {
            Some(pg_query::NodeEnum::RangeVar(r)) if !r.schemaname.is_empty() || !ctes.contains(&r.relname.as_str()) => Some(r.alias.as_ref().map_or_else(|| r.relname.clone(), |a| a.aliasname.clone())),
            Some(pg_query::NodeEnum::RangeSubselect(r)) => Some(r.alias.as_ref().map(|a| a.aliasname.clone()).unwrap_or_default()),
            Some(pg_query::NodeEnum::JoinExpr(j)) => j.larg.as_deref().and_then(|n| first_from(n, ctes)).or_else(|| j.rarg.as_deref().and_then(|n| first_from(n, ctes))),
            _ => None,
        }
    }
    let target = match first.locked_rels.first() {
        Some(n) => name_of(n),
        None => sel.from_clause.iter().find_map(|n| first_from(n, &ctes)),
    };
    // A clause without a lockable FROM item adds no row mark (SELECT 1 FOR UPDATE).
    let Some(target) = target else { return Ok(()) };
    let covers = |l: &pb::LockingClause| {
        l.locked_rels.is_empty() || l.locked_rels.iter().any(|n| name_of(n).as_ref() == Some(&target))
    };
    let strength = clauses.iter().filter(|l| covers(l)).map(|l| l.strength).max().unwrap_or(first.strength);
    // (LCS_asString.)
    let lcs = match pb::LockClauseStrength::try_from(strength) {
        Ok(pb::LockClauseStrength::LcsForkeyshare) => "FOR KEY SHARE",
        Ok(pb::LockClauseStrength::LcsForshare) => "FOR SHARE",
        Ok(pb::LockClauseStrength::LcsFornokeyupdate) => "FOR NO KEY UPDATE",
        _ => "FOR UPDATE",
    };
    let (code, msg, detail) = if s.options & HOLD != 0 {
        (code::FEATURE_NOT_SUPPORTED, format!("DECLARE CURSOR WITH HOLD ... {lcs} is not supported"), "Holdable")
    } else if s.options & SCROLL != 0 {
        (code::FEATURE_NOT_SUPPORTED, format!("DECLARE SCROLL CURSOR ... {lcs} is not supported"), "Scrollable")
    } else if s.options & INSENSITIVE != 0 {
        (code::INVALID_CURSOR_DEFINITION, format!("DECLARE INSENSITIVE CURSOR ... {lcs} is not valid"), "Insensitive")
    } else {
        return Ok(());
    };
    Err(Error::new(code, msg).detail(format!("{detail} cursors must be READ ONLY.")))
}

/// The tables whose rows `plan` locks, once per reference (es_rowmarks of those that take a lock): each member of an
/// inheritance tree the plan reads.
fn marked_tables(plan: &Plan) -> Vec<u32> {
    fn go(p: &Plan, out: &mut Vec<u32>) {
        match p {
            Plan::LockRows { input, marks, .. } => {
                out.extend(marks.iter().filter(|m| m.lock.is_some()).flat_map(|m| m.tables.iter().map(|t| t.oid)));
                go(input, out);
            }
            Plan::Scan(s) if s.mark.is_some() => out.push(s.table.oid),
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Limit { input, .. }
            | Plan::Barrier { input, .. }
            | Plan::Context { input, .. }
            | Plan::With { body: input, .. } => go(input, out),
            Plan::Append { inputs, .. } => inputs.iter().for_each(|p| go(p, out)),
            Plan::Join { left, right, .. } => {
                go(left, out);
                go(right, out);
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    go(plan, &mut out);
    out
}

/// The tables `plan` scans, once per scan, when nothing but an Append, a filter, a target list or a LIMIT is over them
/// (search_plan_tree); None for another plan.
fn direct_scans(plan: &Plan) -> Option<Vec<u32>> {
    match plan {
        Plan::Scan(s) => Some(vec![s.table.oid]),
        Plan::Filter { input, .. } | Plan::Project { input, .. } | Plan::Limit { input, .. } | Plan::Barrier { input, .. } => direct_scans(input),
        Plan::Append { inputs, .. } => Some(inputs.iter().map(|p| direct_scans(p)).collect::<Option<Vec<_>>>()?.concat()),
        _ => None,
    }
}

/// Whether a query locks the rows it reads: a LockRows node or a scan with a row mark.
pub fn has_row_marks(plan: &Plan) -> bool {
    match plan {
        Plan::LockRows { .. } => true,
        Plan::Scan(s) => s.mark.is_some(),
        Plan::Filter { input, .. }
        | Plan::Project { input, .. }
        | Plan::Sort { input, .. }
        | Plan::Limit { input, .. } => has_row_marks(input),
        Plan::Append { inputs, .. } => inputs.iter().any(|p| has_row_marks(p)),
        Plan::Join { left, right, .. } => has_row_marks(left) || has_row_marks(right),
        _ => false,
    }
}
