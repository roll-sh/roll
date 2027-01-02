//! The binder: turns pg_query's parse tree into plans, resolving names, types, functions and
//! operators the way Postgres's parse analysis does, and choosing scans and join methods.
//!
//! Query levels: each subquery (and each derived table or LATERAL item in FROM) is a level.
//! A level reads values from enclosing levels through `params`: expressions evaluated in the
//! parent level and pushed as one outer row when the level runs, read inside as `Outer(1, i)`.

pub mod ast;
pub(crate) mod custom;
pub(crate) mod dml;
mod expr;
pub(crate) use expr::{argument_values, domain_tag, numeric_const};
pub(crate) mod fold;
pub(crate) mod kept_rules;
pub(crate) use expr::{INDETERMINATE_HASH, NONDETERMINISTIC_HASH, check_merge_keys, eq_under, hash_key, hash_key_operand, body_of, conflict_of, NO_COLLATION, wants_collation, indeterminate_eq, no_collation, is_indeterminate};
pub(crate) use expr::{check_sql_retval, sql_fn_frame};
pub use expr::{check_folds, is_whole_row, nullable_whole_row};
pub mod inherit;
pub(crate) mod decisions;
pub(crate) mod optimize;
pub(crate) mod partition;
pub(crate) mod partprune;
pub mod perms;
pub(crate) mod pin;
pub(crate) mod refute;
mod recursion;
mod look;
pub(crate) mod refs;
pub(crate) mod place;
mod rls;
pub(crate) mod rules;
mod select;
pub(crate) use select::const_srf;
mod sqljson;
mod sublink;
mod xml;
mod xmltable;
pub(crate) use select::{figure_colname, figure_index_colname, grouping_sets_subquery};
mod types;
pub(crate) mod unread;
pub mod views;

pub use dml::{bound_indexes, partition_routing, table_rules};
pub(crate) use dml::{ChecksNow, checks_as_planned, checks_now, column_key_colls, domain_now, equality_keys};
pub use optimize::width as plan_width;
pub use types::{
    parse_type_string, resolve_type_name, resolve_type_name_shell, serial_type, type_from_names,
};

pub(crate) use expr::out_col_name;
use crate::catalog::{Catalog, Table};
use crate::error::{Error, Result, code};
use crate::exec::ExecCtx;
use crate::sql::expr::{Expr, Joined};
use crate::sql::plan::{AggCall, JoinKind, OutCol, Plan, SrfCall, WindowCall};
use crate::types::DataType;
use crate::types::Value;
use crate::types::cast::{CastContext, cast_context, cast_value, common_type};
use crate::types::text::{FormatCtx, parse_value_ex};
use pg_query::NodeEnum;
use pg_query::protobuf as pb;
use std::collections::HashMap;
use std::sync::Arc;

/// A bound statement that runs as a plan.
#[derive(Clone, Debug)]
pub struct BoundQuery {
    pub plan: Arc<Plan>,
    /// Result columns (empty for DML without RETURNING), shared with the portals and
    /// results made from it.
    pub cols: Arc<[OutCol]>,
    /// Types of `$n` parameters, as declared or inferred.
    pub params: Vec<DataType>,
    /// Privileges it needs (checked each time it runs).
    pub perms: Arc<perms::Perms>,
    /// FROM items with no scan of their own (subqueries, views): EXPLAIN counts them as range
    /// table entries.
    pub hidden_rtes: usize,
    /// Parameters cast to a domain: (parameter, domain).
    pub param_domains: Vec<(usize, u32)>,
    /// The plan's Gathers, found the first time it runs (`exec::parallel_part::start`), as
    /// PostgreSQL's plan has them: a plan kept for many executions builds its EXPLAIN tree
    /// once, not per execution. With the plan they are of (held, so its address can't be
    /// another plan's).
    pub gathers: std::sync::OnceLock<(Arc<Plan>, Arc<[crate::exec::parallel_part::Gather]>)>,
    /// Its EXPLAIN total cost, found with the Gathers when a plan choice needs it
    /// (`Session::plan_cost`), with the plan it is of.
    pub cost: std::sync::OnceLock<(Arc<Plan>, f64)>,
    /// The Gathers of its EXPLAIN tree where that tree was built as it was bound
    /// (`Analyzed::run_plan`), with the plan: `gathers` is made of them the first time it runs.
    /// And what that run asks of the tree besides.
    pub found: std::sync::OnceLock<(Arc<Plan>, Arc<[crate::sql::explain::GatherAt]>, crate::sql::explain::KeptSlot)>,
    /// What of the catalog it reads, by which the prepared statement keeping it goes on with it after
    /// others' DDL (`session::plandeps::Reads`).
    pub reads: std::sync::OnceLock<Arc<dyn std::any::Any + Send + Sync>>,
    /// What planning ran or left of its immutable PL/pgSQL calls over constants
    /// (evaluate_function).
    pub procs: Procs,
}

impl BoundQuery {
    /// Its total cost and the Gathers of its EXPLAIN tree are `found`
    /// (`explain::total_and_gathers` of its plan, made as it was bound): kept, so its first
    /// run and a plan choice build that tree no more (`exec::parallel_part::start`,
    /// `Session::plan_cost`).
    fn keep_found(&self, found: Option<(f64, Vec<crate::sql::explain::GatherAt>)>, ctx: &ExecCtx) {
        let Some((total, gathers)) = found else { return };
        let _ = self.found.set((self.plan.clone(), gathers.into(), crate::sql::explain::KeptSlot::of(ctx)));
        // (A lone scan's cost is its access path's, `paths::planned_total`: not the tree's.)
        if crate::sql::paths::planned_total(&self.plan, ctx, false).is_none() {
            let _ = self.cost.set((self.plan.clone(), total));
        }
    }
}

/// A statement's immutable PL/pgSQL calls over constants, which PostgreSQL's planner runs
/// (evaluate_function): their NOTICEs and errors come while it is planned, once per plan.
#[derive(Clone, Default, Debug)]
pub struct Procs {
    /// Some ran, and their values are constants of the plan: a plan made again (for other
    /// values, from a kept template) would run them again.
    pub folded: bool,
    /// Some were left as calls, the statement being only analyzed (a Parse, a Describe:
    /// `Binder::defer_procs`): planning it for an execution binds it again.
    pub deferred: bool,
    /// The statement being only analyzed, its plan read ends of columns, counted by nothing
    /// (`ExecCtx::estimates_deferred`): PostgreSQL plans it, and counts them, for an
    /// execution, which binds it again or reads them again (`litplan::param_custom`).
    pub ends: bool,
    /// The calls planning ran, with their values: a prepared statement bound again after a
    /// catalog change none of its plan's objects saw (PostgreSQL's plan stays valid) takes
    /// them from here instead of running them again (`Binder::proc_memo`).
    pub calls: Option<Arc<ProcCalls>>,
}

/// The immutable PL/pgSQL calls a binding ran while planning: (function, the SECURITY DEFINER
/// owner it ran as, arguments, value).
#[derive(Clone, Default, Debug)]
pub struct ProcCalls {
    pub calls: Vec<(u32, Option<u32>, Vec<Value>, Value)>,
    /// What its plan depended on (plancache's invalidation items) when it was bound, set by
    /// the prepared statement keeping it (`session::plandeps`).
    pub deps: std::sync::OnceLock<Arc<dyn std::any::Any + Send + Sync>>,
}

impl ProcCalls {
    /// The value an earlier planning got for `func` over `args`, run as `definer`.
    pub fn value(&self, func: u32, definer: Option<u32>, args: &[Value]) -> Option<&Value> {
        self.calls.iter().find(|(f, d, a, _)| *f == func && *d == definer && a.as_slice() == args).map(|(.., v)| v)
    }
}

/// A statement after parse analysis (`Binder::analyze_statement`), its top query level not
/// planned yet: `plan` makes the `BoundQuery` `bind_statement` returns, errors and their
/// order included, from the relations' sizes and statistics at the time it is called.
#[derive(Clone)]
pub struct Analyzed {
    plan: Plan,
    pub(crate) cols: Arc<[OutCol]>,
    params: Vec<DataType>,
    perms: perms::Perms,
    expanded: bool,
    hidden_rtes: usize,
    param_domains: Vec<(usize, u32)>,
    cat: Arc<Catalog>,
    step: Step,
    /// Not a query bound only to be stored (`Binder::unplanned`): a merge join's keys are
    /// checked, and constants that failed to fold raise their errors.
    /// (Nor evaluates its planning a call then: `planning`.)
    check_keys: bool,
    check_folds: bool,
    /// A DML statement's untyped parameter: raised after its planning's errors.
    untyped: Option<crate::error::Error>,
    /// The first error of planning a level while analyzing (`Binder::defer_plan`).
    plan_err: Option<crate::error::Error>,
    /// Constant expressions that failed to fold, with their errors (`Binder::fold_err`).
    fold_err: Vec<(Expr, crate::error::Error)>,
    /// The statement's row-level security, as its planning reads it.
    rls: optimize::StatementRls,
    replannable: bool,
    /// Where its SELECT's own level placed the WHERE (`Binder::keep_site`).
    site: Option<Arc<custom::WhereSite>>,
    procs: Procs,
    /// `Binder::as_planned`.
    as_planned: bool,
}

/// What `Analyzed::plan` plans.
#[derive(Clone, Copy)]
enum Step {
    /// Nothing: its levels were planned as they were bound.
    Planned,
    /// The SELECT's own level, as `bind_simple_select` would have.
    Select(TopStep),
    /// The data-modifying statement's scans.
    Dml,
}

/// How a SELECT's deferred top level is planned: the LIMIT its arm reads under, whether a
/// lock pushed into it or its own locking clause applies.
#[derive(Clone, Copy)]
pub(crate) struct TopStep {
    pub lim: Option<(f64, f64)>,
    pub pushed: bool,
    pub own: bool,
}

impl Analyzed {
    /// Whether `plan` alone gives what a new analysis and planning would after the
    /// relations' sizes change: nothing was planned or estimated while analyzing.
    pub fn replannable(&self) -> bool {
        self.replannable && !matches!(self.step, Step::Planned)
    }

    /// This analysis over `cat`, whose differences from its own catalog are none of what it reads
    /// (`session::plandeps::Reads`).
    pub fn over(&self, cat: &Arc<Catalog>, bound: perms::Bound) -> Analyzed {
        let a = Analyzed { cat: cat.clone(), ..self.clone() };
        a.perms.bound_over(bound);
        a
    }

    /// Plan the statement (again).
    pub fn plan(&self, ctx: &ExecCtx) -> Result<BoundQuery> {
        planning(self.check_keys, || self.plan_here(ctx))
    }

    fn plan_here(&self, ctx: &ExecCtx) -> Result<BoundQuery> {
        // (Debug builds: the choice of a lone scan, the catalog and the sizes planning read,
        // for the checks below.)
        #[cfg(debug_assertions)]
        let cat0 = ctx.catalog();
        #[cfg(debug_assertions)]
        let ((planned, reads), choice) =
            crate::sql::paths::keeping_choice(|| crate::sql::literals::observing(|| self.planned(self.plan.clone(), ctx)));
        #[cfg(debug_assertions)]
        let (plan, hidden_rtes) = planned?;
        #[cfg(not(debug_assertions))]
        let (plan, hidden_rtes) = self.planned(self.plan.clone(), ctx)?;
        let mut perms = self.perms.clone();
        perms.add_plan_locks(&plan, &self.cat, self.expanded);
        let plan = Arc::new(plan);
        #[cfg(debug_assertions)]
        {
            let settled = || crate::sql::literals::unchanged_since(ctx, &cat0, &reads);
            crate::sql::paths::check_planned_total(&plan, ctx, &settled);
            crate::sql::paths::check_rechoose(&plan, choice, ctx, &settled);
        }
        let (plan, found) = self.run_plan(plan, hidden_rtes, ctx);
        let bq = BoundQuery {
            plan,
            cols: self.cols.clone(),
            params: self.params.clone(),
            perms: Arc::new(perms),
            hidden_rtes,
            param_domains: self.param_domains.clone(),
            gathers: Default::default(),
            cost: Default::default(),
            found: Default::default(),
            reads: Default::default(),
            procs: self.procs.clone(),
        };
        bq.keep_found(found, ctx);
        Ok(bq)
    }

    /// `plan`, once.
    pub fn into_bound(self, ctx: &ExecCtx) -> Result<BoundQuery> {
        planning(self.check_keys, || self.into_bound_here(ctx))
    }

    fn into_bound_here(mut self, ctx: &ExecCtx) -> Result<BoundQuery> {
        let plan = std::mem::replace(&mut self.plan, Plan::One);
        // (Debug builds: the choice of a lone scan, the catalog and the sizes planning read,
        // for the checks below.)
        #[cfg(debug_assertions)]
        let cat0 = ctx.catalog();
        #[cfg(debug_assertions)]
        let ((planned, reads), choice) =
            crate::sql::paths::keeping_choice(|| crate::sql::literals::observing(|| self.planned(plan, ctx)));
        #[cfg(debug_assertions)]
        let (plan, hidden_rtes) = planned?;
        #[cfg(not(debug_assertions))]
        let (plan, hidden_rtes) = self.planned(plan, ctx)?;
        self.perms.add_plan_locks(&plan, &self.cat, self.expanded);
        let plan = Arc::new(plan);
        #[cfg(debug_assertions)]
        {
            let settled = || crate::sql::literals::unchanged_since(ctx, &cat0, &reads);
            crate::sql::paths::check_planned_total(&plan, ctx, &settled);
            crate::sql::paths::check_rechoose(&plan, choice, ctx, &settled);
        }
        let (plan, found) = self.run_plan(plan, hidden_rtes, ctx);
        let bq = BoundQuery {
            plan,
            cols: self.cols,
            params: self.params,
            perms: Arc::new(self.perms),
            hidden_rtes,
            param_domains: self.param_domains,
            gathers: Default::default(),
            cost: Default::default(),
            found: Default::default(),
            reads: Default::default(),
            procs: self.procs.clone(),
        };
        bq.keep_found(found, ctx);
        Ok(bq)
    }

    /// The plan a run of the statement takes: `plan` (as planned), with each join group
    /// whose grouping or DISTINCT EXPLAIN shows reading its sorted tree running that tree
    /// (`explain::run_plan`: one build of the tree a run builds for its Gathers). With the
    /// total and the Gathers that build found, when the plan stays as planned: its run's.
    /// (Debug builds: the plan is the one a build of EXPLAIN's own tree gives,
    /// `explain::ordered_plan`, unless the sizes or statistics changed between the two.)
    fn run_plan(
        &self,
        plan: Arc<Plan>,
        #[cfg_attr(not(debug_assertions), allow(unused_variables))] hidden_rtes: usize,
        ctx: &ExecCtx,
    ) -> (Arc<Plan>, Option<(f64, Vec<crate::sql::explain::GatherAt>)>) {
        if self.as_planned {
            return (plan, None);
        }
        #[cfg(debug_assertions)]
        let (cat0, (run, reads)) = (ctx.catalog(), crate::sql::literals::observing(|| crate::sql::explain::run_plan(&plan, ctx)));
        #[cfg(not(debug_assertions))]
        let run = crate::sql::explain::run_plan(&plan, ctx);
        let Some(run) = run else { return (plan, None) };
        #[cfg(debug_assertions)]
        {
            let shown = crate::sql::explain::ordered_plan(&plan, hidden_rtes, ctx);
            let same = match (&run.plan, &shown) {
                (None, None) => true,
                (Some(a), Some(b)) => format!("{a:?}") == format!("{b:?}"),
                _ => false,
            };
            assert!(
                same || !crate::sql::literals::unchanged_since(ctx, &cat0, &reads),
                "the plan to run isn't the tree EXPLAIN shows: {:?} for {:?}",
                run.plan,
                shown
            );
        }
        match run.plan {
            Some(p) => (p, None),
            None => (plan, Some((run.total, run.gathers))),
        }
    }

    /// The plan, planned, with the range table entries it hides.
    fn planned(&self, mut plan: Plan, ctx: &ExecCtx) -> Result<(Plan, usize)> {
        let mut hidden_rtes = self.hidden_rtes;
        let mut planned = |plan: &mut Plan, lim: Option<(f64, f64)>, locks: Option<(bool, bool)>| {
            crate::stack::guard(|| {
                let _rls = optimize::resume_statement_rls(&self.rls);
                let _locks = locks.map(|(pushed, own)| {
                    (
                        crate::scoped::set(&crate::sql::paths::PUSHED_LEVEL, pushed, "rowmarks::PUSHED_LEVEL"),
                        crate::scoped::set(&crate::sql::paths::OWN_LOCK, own, "rowmarks::OWN_LOCK"),
                    )
                });
                hidden_rtes += crate::sql::paths::plan_query_limited(ctx, plan, lim);
                drop(_locks);
                // (A STABLE function the planner ran for an estimate raised: the planning's
                // error, estimate_expression_value's.)
                if let Some(e) = ctx.take_estimate_error() {
                    return Err(e);
                }
                ctx.compared_in_planning()?;
                if self.check_keys {
                    check_merge_keys(ctx, plan)?;
                }
                Ok(())
            })
        };
        match self.step {
            Step::Planned | Step::Select(_) if self.plan_err.is_some() => {
                return Err(self.plan_err.clone().unwrap());
            }
            // (Planned level by level while it was analyzed: a join search that was ended leaves
            // a plan nobody may keep or show.)
            Step::Planned => {
                ctx.check_now()?;
                // (A plan of ours that is wrong. A function's error isn't raised here: 18.6 plans a WITH nobody reads, a dead CASE
                // branch or a view's column nobody asks for later or never.)
                if let Some(e) = ctx.take_plan_fault() {
                    return Err(e);
                }
            }
            Step::Select(t) => planned(&mut plan, t.lim, Some((t.pushed, t.own)))?,
            Step::Dml => {
                planned(&mut plan, None, None)?;
                if let Some(e) = self.untyped.clone().or_else(|| self.plan_err.clone()) {
                    return Err(e);
                }
            }
        }
        if (!self.fold_err.is_empty() || (self.check_folds && fold::const_params(&plan)))
            && let Some(e) = fold::first_error(&settled(&plan), &self.fold_err, ctx)
        {
            return Err(e);
        }
        Ok((plan, hidden_rtes))
    }
}

impl BoundQuery {
    /// Check the privileges the statement needs, as the current user.
    pub fn check_perms(&self, ctx: &ExecCtx) -> Result<()> {
        perms::check(&self.perms, ctx)
    }
}

/// A column visible to name resolution.
#[derive(Clone, Debug)]
pub struct ScopeCol {
    pub name: String,
    /// The column's value, as an expression over the level's current row.
    pub expr: Expr,
    /// Dropped columns: never visible.
    pub hidden: bool,
    /// Merged by JOIN USING / NATURAL: only reachable qualified, and not part of `*`.
    pub merged: bool,
    pub table: u32,
    pub attnum: i16,
    /// The collation a subquery / view / CTE column derives (`Coll::None`: none, for a
    /// collatable type). None: `table`'s column's, else the type's.
    pub collation: Option<Coll>,
    /// Where the column comes from under its own name (for rewriting stored definitions,
    /// `refs`): the location of the FROM item naming its relation, -1 the relation itself (a
    /// statement's target, a stored expression's table), None anything else.
    pub src: Option<i32>,
    /// A column of a function's named composite result: the column of the composite type's
    /// relation it is (relation, attnum), which a stored definition using it depends on
    /// (`process_function_rte_ref`).
    pub rowtype_col: Option<(u32, i16)>,
    /// The domain (or array-of-domain) type a subquery / view / CTE / function column is
    /// declared as (a base table's column has its own: `table`, `attnum`).
    pub domain: Option<u32>,
    /// A record column of a VALUES list: parse analysis doesn't know its fields
    /// (expandRecordVariable doesn't look into a VALUES RTE), so `(x).f` fails.
    pub opaque_record: bool,
    /// A column of its FROM item's relation (`table`, `attnum`) under a name the query gives it, so without a `src`.
    pub renamed: bool,
}

impl ScopeCol {
    /// It goes by the name `name`, which the query gives it.
    pub(crate) fn rename(&mut self, name: String) {
        self.name = name;
        self.renamed |= self.src.is_some_and(|s| s >= -1);
        self.src = None;
    }

    /// Its name, also of one that is out of the definition's reach (`LATER`).
    pub(crate) fn shown_name(&self) -> String {
        self.name.trim_start_matches(LATER).to_string()
    }
}

/// A relation (FROM item) visible to name resolution.
#[derive(Clone, Debug, Default)]
pub struct ScopeRel {
    /// Name used to qualify columns (the alias, or the table name).
    pub alias: String,
    /// Schema, when referenced by its real name (allows `schema.table.col`).
    pub schema: Option<String>,
    pub cols: Vec<ScopeCol>,
    /// The base table, for FOR UPDATE and row locking.
    pub table: Option<Arc<Table>>,
    /// Row position of the hidden storage key (when scanned with `with_key`).
    pub key_col: Option<usize>,
    /// A JOIN USING's merged columns: not addressable by name unless the join has an alias.
    pub anonymous: bool,
    /// Row position of the first system column (when the scan appends them).
    pub sys_col: Option<usize>,
    /// A system catalog's oid (its `tableoid`).
    pub sys_table: Option<u32>,
    /// RETURNING old / new or a MERGE source: the position of the flag saying the row
    /// exists (the whole row is NULL when it doesn't).
    pub exists_col: Option<usize>,
    /// OLD / NEW in a rule action or RETURNING: only qualified, and not part of `*` (in the
    /// relation namespace only).
    pub qualified_only: bool,
    /// The location of the FROM item (a relation name) it was bound from.
    pub src: Option<i32>,
    /// The range-table name the deparser shows when it isn't `alias`: the relation's current
    /// name, under an alias the engine added when the relation was renamed (`ast::alias_name`).
    pub shown: Option<String>,
    /// The table or view whose row this is (its whole-row reference has its row type), when
    /// `table` doesn't say: a view, a rule's OLD / NEW.
    pub rel: Option<u32>,
    /// On the nullable side of an outer join: its whole-row reference is NULL for a
    /// null-extended row (a Var's nullingrels).
    pub nullable: bool,
    /// Visibility to LATERAL references (check_lateral_ref_ok): LAT_SIBLING (hidden from
    /// a FROM subquery not marked LATERAL), LAT_TARGET (a DML target, which FROM items
    /// can't reference), LAT_JOIN (the left side of a RIGHT / FULL join, which its right
    /// side can't).
    pub lateral: u8,
    /// A join's own range-table entry (a join alias): not searched for column hints.
    pub join_rte: bool,
    /// Inside a JOIN expression: its columns are reached through the join, which has no
    /// system columns.
    pub in_join: bool,
    /// A relation the planner never pulls up (a CTE read by a CTE Scan): its whole row is a
    /// Var to it (`r.*`), its IS [NOT] NULL test not expanded.
    pub whole_var: bool,
    /// A function in FROM returning a scalar (TYPEFUNC_SCALAR, a lone OUT parameter's
    /// included): its whole-row reference is its one column's value.
    pub scalar_row: bool,
    /// A function in FROM returning a named composite: its whole-row reference's type.
    pub row_ty: Option<DataType>,
    /// What the statement writes (RETURNING's old and new are it too): `Binder::target_read`.
    pub target: bool,
    /// The table the stored definition being bound is of (`Binder::own_columns`).
    pub own: bool,
    /// ON CONFLICT DO UPDATE's EXCLUDED. (Not told by the name: a table can have it.)
    pub excluded: bool,
}

impl ScopeRel {
    pub fn as_excluded(self) -> ScopeRel {
        ScopeRel { excluded: true, ..self }
    }
}

/// `ScopeCol::attnum` of a recursive self-reference's SEARCH / CYCLE column: `merged` (not
/// part of `*`), yet reachable unqualified too.
pub(crate) const AUX_ATTNUM: i16 = -1000;

pub(crate) const LAT_SIBLING: u8 = 1;
pub(crate) const LAT_TARGET: u8 = 2;
pub(crate) const LAT_JOIN: u8 = 3;

#[derive(Clone, Debug, Default)]
pub struct Scope {
    pub rels: Vec<ScopeRel>,
}

impl Scope {
    /// Shift every column expression (when this scope moves to the right of a join).
    pub fn shifted(mut self, delta: usize) -> Scope {
        for r in &mut self.rels {
            for c in &mut r.cols {
                c.expr = c.expr.clone().shift_cols(delta as isize);
            }
            if let Some(k) = &mut r.key_col {
                *k += delta;
            }
            if let Some(k) = &mut r.sys_col {
                *k += delta;
            }
            if let Some(k) = &mut r.exists_col {
                *k += delta;
            }
        }
        self
    }

    pub fn extend(&mut self, other: Scope) {
        self.rels.extend(other.rels);
    }

    /// Two FROM items can't use the same name.
    pub fn check_disjoint(&self, other: &Scope) -> Result<()> {
        for r in &other.rels {
            if r.anonymous || r.alias.is_empty() {
                continue;
            }
            if self.rels.iter().any(|x| {
                !x.anonymous
                    && x.alias == r.alias
                    && (x.schema.is_none() || r.schema.is_none() || x.schema == r.schema)
            }) {
                return Err(Error::new(
                    code::DUPLICATE_ALIAS,
                    format!("table name \"{}\" specified more than once", r.alias),
                ));
            }
        }
        Ok(())
    }
}

/// Where an expression appears: decides whether aggregates, window functions and
/// set-returning functions are allowed, and names the clause in errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clause {
    Select,
    Where,
    Having,
    GroupBy,
    OrderBy,
    JoinOn,
    FromFunction,
    Values,
    /// A single-row VALUES list (INSERT, MERGE INSERT): set-returning functions parse.
    ValuesSingle,
    Limit,
    Offset,
    Returning,
    Check,
    Default,
    IndexExpr,
    IndexPredicate,
    StatsExpr,
    Generated,
    PartitionKey,
    PartitionBound,
    UpdateSet,
    MergeWhen,
    /// A window's PARTITION BY / ORDER BY (set-returning functions run below it).
    Window,
    /// A window frame's offsets ("window ROWS", "window RANGE", "window GROUPS").
    WindowFrame(&'static str),
    /// An aggregate's FILTER condition.
    Filter,
    /// COPY FROM's WHERE condition.
    CopyWhere,
    DistinctOn,
    Call,
    Policy,
    /// A FROM subquery being bound: its query level's clause (an aggregate of that level
    /// can't be there).
    FromSubselect,
    /// EXECUTE's parameter values (EXPR_KIND_EXECUTE_PARAMETER).
    ExecuteParam,
    Other,
}

impl Clause {
    pub fn name(self) -> &'static str {
        match self {
            Clause::Select => "SELECT",
            Clause::Where => "WHERE",
            Clause::Having => "HAVING",
            Clause::GroupBy => "GROUP BY",
            Clause::OrderBy => "ORDER BY",
            Clause::JoinOn => "JOIN conditions",
            Clause::FromFunction => "functions in FROM",
            Clause::Values | Clause::ValuesSingle => "VALUES",
            Clause::Limit => "LIMIT",
            Clause::Offset => "OFFSET",
            Clause::Returning => "RETURNING",
            Clause::Check => "check constraints",
            Clause::Default => "DEFAULT expressions",
            Clause::IndexExpr => "index expressions",
            Clause::StatsExpr => "statistics expressions",
            Clause::IndexPredicate => "index predicates",
            Clause::Generated => "column generation expressions",
            Clause::PartitionKey => "partition key expressions",
            Clause::PartitionBound => "partition bound",
            Clause::UpdateSet => "UPDATE",
            Clause::MergeWhen => "MERGE WHEN conditions",
            Clause::Window => "window definitions",
            Clause::WindowFrame(unit) => unit,
            Clause::Filter => "FILTER",
            Clause::CopyWhere => "COPY FROM WHERE conditions",
            Clause::DistinctOn => "DISTINCT ON",
            Clause::Call => "CALL",
            Clause::Policy => "policy expressions",
            Clause::FromSubselect => "FROM clause of their own query level",
            Clause::ExecuteParam => "EXECUTE parameters",
            Clause::Other => "this context",
        }
    }

    pub(crate) fn aggs_ok(self) -> bool {
        matches!(
            self,
            Clause::Select
                | Clause::Having
                | Clause::OrderBy
                | Clause::Window
                | Clause::WindowFrame(_)
                | Clause::DistinctOn
        )
    }

    fn windows_ok(self) -> bool {
        matches!(self, Clause::Select | Clause::OrderBy | Clause::DistinctOn)
    }

    fn srfs_ok(self) -> bool {
        matches!(
            self,
            Clause::Select
                | Clause::FromFunction
                | Clause::OrderBy
                | Clause::GroupBy
                | Clause::Window
                | Clause::DistinctOn
                | Clause::ValuesSingle
        )
    }
}

/// What a SELECT collects while its expressions are bound.
#[derive(Default)]
pub(crate) struct SelectState {
    /// GROUP BY or DISTINCT compares expressions as they were written: an EXISTS here keeps what
    /// simplify_EXISTS_query drops until the level is bound (`Binder::late_exists`).
    pub as_written: bool,
    pub aggs: Vec<AggCall>,
    pub windows: Vec<WindowCall>,
    pub srfs: Vec<SrfCall>,
    pub named_windows: Vec<(String, pb::WindowDef)>,
    /// Those of them a call or a used one is over, by index.
    pub used_windows: Vec<usize>,
    /// Deparse mode: each window function call as written (its name and OVER), by index.
    pub window_defs: Vec<(String, pb::WindowDef, u32)>,
    /// The user's window function that the call being bound means (0: none).
    pub window_of: u32,
    pub in_agg: bool,
    /// Grouping-set queries, while the select list and HAVING are bound: the text of each
    /// GROUP BY item without columns (written as an expression). An occurrence of one inside
    /// an item is bound kept apart from its surroundings (`bind_expr`), so folding doesn't
    /// merge it away: it is a value of the group's rows there (`post_agg`'s pass-through),
    /// NULL in the empty set's row over no input, as substitute_grouped_columns has it.
    pub pass_marks: Vec<String>,
    pub pass_depth: usize,
    /// What the sub-selects of the select list, HAVING and ORDER BY read of this level
    /// (their params), outside aggregate arguments: check_ungrouped_columns checks them as
    /// written, before folding may drop the sub-select (`NULL BETWEEN (SELECT t.x) AND 1`).
    pub sub_params: Vec<Expr>,
    pub in_window: bool,
    /// Inside CASE / COALESCE: set-returning functions are an error.
    pub srf_banned: Option<&'static str>,
    /// GROUP BY expressions (for GROUPING()).
    pub group_exprs: Vec<Expr>,
    /// Per GROUP BY expression: the select-list item it names (by alias or position),
    /// whose own grouping key it is (two items of equal value stay two keys).
    pub group_targets: Vec<Option<usize>>,
    /// Per GROUP BY expression: written as a constant (a literal, perhaps cast), so its
    /// bound form is the expression as written.
    pub group_literal: Vec<bool>,
    /// Per GROUP BY expression not written as a constant: its text as written (location-free
    /// parse tree), which the items naming it in an expression contain.
    pub group_text: Vec<Option<String>>,
    pub grouping_sets: bool,
    /// The FROM clause reads the recursive CTE's work table (a recursive term).
    pub self_ref: bool,
    /// Where the first aggregate of this level is (for errors about it).
    pub agg_loc: Option<i32>,
    /// How many of `srfs` GROUP BY made (the select list's same calls are theirs).
    pub group_srfs: usize,
}

/// The variables of the function a command runs in, for the query the command has: CREATE TABLE AS, EXPLAIN (transformCreateTableAsStmt
/// and transformExplainStmt analyze it with the function's parser hooks). As they are now, their values constants, as in a custom plan.
#[derive(Clone, Debug)]
pub struct CallerVars {
    /// `Level::fn_args`, `params` (a constant each), `param_colls`, `pl_vars`, `fn_name`, `fn_quals`, `fn_aliases` and `var_conflict`.
    pub args: Vec<(Option<String>, DataType)>,
    pub values: Vec<Expr>,
    pub param_colls: Option<Vec<Option<String>>>,
    pub pl_vars: Vec<(Option<String>, Option<u32>)>,
    pub fn_name: String,
    pub quals: Vec<(String, String, usize)>,
    pub aliases: Vec<(String, usize)>,
    pub conflict: Option<VarConflict>,
}

/// The parameters of SQL function `f` for `Level::pl_vars`: their domains, those its call gives polymorphic ones too (`with_poly_domains`).
pub(crate) fn param_domains(f: &crate::catalog::Function) -> Vec<(Option<String>, Option<u32>)> {
    (0..f.args.len()).map(|i| (None, f.arg_domain(i))).collect()
}

/// The domains of a user function's result, OUT parameters and parameters in a call (`Binder::poly_fn_domains`).
pub(crate) struct PolyDomains {
    pub ret: Option<u32>,
    pub outs: Vec<Option<u32>>,
    pub args: Vec<Option<u32>>,
}

pub(crate) struct Level {
    pub scope: Scope,
    pub params: Vec<Expr>,
    pub st: SelectState,
    pub clause: Clause,
    /// Names from enclosing levels are not visible (view and function bodies).
    pub barrier: bool,
    /// A SQL function body: its arguments (name, type), read as this level's params.
    pub fn_args: Option<Vec<(Option<String>, DataType)>>,
    /// A SQL function body: the collation of each parameter in it, by name (sql_fn_make_param): what the call's arguments derive
    /// together; its declared type's own, a domain's, where they derive none, and in a BEGIN ATOMIC or RETURN body, which was parsed
    /// when the function was made. None: of no collatable type.
    pub param_colls: Option<Vec<Option<String>>>,
    /// PL/pgSQL variables' collations and declared domains, by argument index; a SQL function's parameters' domains alone.
    pub pl_vars: Vec<(Option<String>, Option<u32>)>,
    pub fn_name: String,
    /// PL/pgSQL `label.variable` names: (label, variable, argument index).
    pub fn_quals: Vec<(String, String, usize)>,
    /// More names of PL/pgSQL variables (`ALIAS FOR`): (name, argument index).
    pub fn_aliases: Vec<(String, usize)>,
    /// PL/pgSQL variables (`fn_args`): how a name that is also a column resolves. `None`: a
    /// SQL function, whose columns win.
    pub var_conflict: Option<VarConflict>,
    /// A SQL function body the planner inlines over constant arguments: references to the
    /// arguments are those constants, folded like any (`substitute_actual_parameters`).
    pub inline_args: bool,
    /// The range table entries parse analysis has made for this level so far (FROM items,
    /// joins, subqueries; `ScanPlan::rtindex`).
    pub rt_len: u32,
    /// FROM subqueries pulled up into this level: the fresh ids their scans were bound
    /// with (a range) and the length of their range tables, appended after this level's in
    /// order (pull_up_subqueries).
    pub pullups: Vec<(usize, usize, u32)>,
    /// Its sublinks (fresh id range, range table length, EXISTS): those pull_up_sublinks
    /// makes joins of come before the FROM subqueries (an EXISTS's relations, an IN's
    /// subquery entry, whose relations come last).
    pub sublinks: Vec<(usize, usize, u32, bool)>,
    /// The level's range table once its subqueries are pulled up.
    pub rt_flat: u32,
    /// References to a column of the query right around it, in all and in JOIN ... ON.
    pub reads: u32,
    pub on_reads: u32,
    pub written: Written,
    /// The conditions of its WHERE clause, as `HashKey::of` has them.
    pub hash_keys: Option<Vec<Option<HashKey>>>,
}

/// A condition `outer = inner` of a WHERE clause: what convert_EXISTS_to_ANY makes a hash table's column of.
#[derive(Clone)]
pub(crate) struct HashKey {
    /// The side that reads the query around, and nothing here.
    outer: Expr,
    outer_left: bool,
    op: Arc<crate::sql::func::FuncDef>,
}

impl HashKey {
    /// Each condition `pred` has at its top, None for one that doesn't read the query around. None at all: not each of the others
    /// is such a key, or there is none.
    fn of(pred: &Expr, hashable: &dyn Fn(&DataType) -> bool) -> Option<Vec<Option<HashKey>>> {
        let all = match pred {
            Expr::And(all) => &all[..],
            e => std::slice::from_ref(e),
        };
        let reads = |e: &Expr| {
            let (mut out, mut sub) = (false, false);
            e.walk(&mut |x| {
                out |= matches!(x, Expr::Outer(1, ..));
                sub |= matches!(x, Expr::Subquery(_));
            });
            (out, sub || !e.columns().is_empty())
        };
        let keys = all.iter().map(|e| {
            if !reads(e).0 {
                return Some(None);
            }
            let Expr::Call(d, args, _) = e else { return None };
            let [l, r] = &args[..] else { return None };
            let outer_left = reads(l).0;
            let (outer, inner) = if outer_left { (l, r) } else { (r, l) };
            let key = d.name == "=" && !reads(outer).1 && !reads(inner).0 && hashable(&l.ty()) && hashable(&r.ty());
            key.then(|| Some(HashKey { outer: outer.clone(), outer_left, op: d.clone() }))
        }).collect::<Option<Vec<_>>>()?;
        keys.iter().any(Option::is_some).then_some(keys)
    }
}

/// What pull_up_sublinks and pull_up_subqueries ask of a sub-select's query that its plan no longer tells.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Written {
    /// Its FROM clause reads the query around: a condition of a JOIN, a LATERAL sub-select, a function's argument.
    from_reads: bool,
    /// An outer, semi or anti join in it does, in its condition or in one below it (jointree_contains_lateral_outer_refs): not
    /// a WHERE clause above the join.
    join_reads: bool,
    /// It has aggregates, windows or set-returning calls in its list.
    shaped: bool,
    /// Its WHERE clause reads the query around, and calls something volatile, a sub-select in it too: before anything is folded.
    where_reads: bool,
    pub(crate) where_volatile: bool,
}

impl Written {
    /// convert_EXISTS_sublink_to_join: simplify_EXISTS_query's shape, no WITH, and nothing but the WHERE clause reads the query around.
    fn exists(self, n: Option<&pb::Node>) -> Joined {
        let with = matches!(n.and_then(ast::inner), Some(NodeEnum::SelectStmt(q)) if q.with_clause.is_some());
        match fold::exists_query(n) && !with && !self.from_reads && !self.shaped {
            true if self.where_reads && !self.where_volatile => Joined::Merged,
            true => Joined::Apart,
            false => Joined::No,
        }
    }

    /// convert_ANY_sublink_to_join makes a subquery of it, always; is_simple_subquery and is_simple_union_all say whether that is pulled
    /// up. `volatile`: its select list is.
    fn any(self, n: Option<&pb::Node>, volatile: bool) -> Joined {
        fn union_all(q: &pb::SelectStmt) -> bool {
            match pb::SetOperation::try_from(q.op) {
                Ok(pb::SetOperation::SetopUnion) => {
                    q.all && plain(q) && [&q.larg, &q.rarg].into_iter().all(|a| a.as_deref().is_some_and(|a| a.op == pb::SetOperation::SetopNone as i32 || union_all(a)))
                }
                _ => false,
            }
        }
        fn plain(q: &pb::SelectStmt) -> bool {
            q.with_clause.is_none() && q.sort_clause.is_empty() && q.limit_offset.is_none() && q.limit_count.is_none() && q.locking_clause.is_empty()
        }
        let Some(NodeEnum::SelectStmt(q)) = n.and_then(ast::inner) else { return Joined::Copy };
        if union_all(q) {
            return Joined::Union;
        }
        let set = !matches!(pb::SetOperation::try_from(q.op), Ok(pb::SetOperation::SetopNone | pb::SetOperation::Undefined));
        let one = !set && plain(q) && q.distinct_clause.is_empty() && q.group_clause.is_empty() && q.having_clause.is_none();
        if one && !self.shaped && !self.join_reads && !volatile { Joined::Merged } else { Joined::Copy }
    }
}

/// `plpgsql.variable_conflict` / `#variable_conflict`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VarConflict {
    Error,
    UseVariable,
    UseColumn,
}

impl VarConflict {
    pub fn parse(s: &str) -> Option<VarConflict> {
        match s {
            "error" => Some(VarConflict::Error),
            "use_variable" => Some(VarConflict::UseVariable),
            "use_column" => Some(VarConflict::UseColumn),
            _ => None,
        }
    }
}

impl Level {
    pub(crate) fn new() -> Level {
        Level {
            scope: Scope::default(),
            params: Vec::new(),
            st: SelectState::default(),
            clause: Clause::Other,
            barrier: false,
            fn_args: None,
            param_colls: None,
            pl_vars: Vec::new(),
            fn_name: String::new(),
            fn_quals: Vec::new(),
            fn_aliases: Vec::new(),
            var_conflict: None,
            inline_args: false,
            rt_len: 0,
            pullups: Vec::new(),
            sublinks: Vec::new(),
            rt_flat: 0,
            reads: 0,
            on_reads: 0,
            written: Written::default(),
            hash_keys: None,
        }
    }

    /// The argument (PL/pgSQL variable) `name` names, by its name or an alias of it.
    pub(crate) fn fn_arg_index(&self, name: &str) -> Option<usize> {
        let args = self.fn_args.as_ref()?;
        args.iter()
            .position(|(n, _)| n.as_deref() == Some(name))
            .or_else(|| {
                self.fn_aliases
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, i)| *i)
                    .filter(|i| *i < args.len())
            })
    }
}

/// A CTE visible by name.
#[derive(Clone, Debug)]
pub(crate) struct CteDef {
    pub name: String,
    pub id: usize,
    pub cols: Vec<OutCol>,
    /// Set while binding a recursive CTE's own recursive term: references read the work table.
    pub working: bool,
    /// Trailing columns added by SEARCH / CYCLE: in the recursive term they are only
    /// reachable qualified and not part of `*`.
    pub aux: usize,
    /// Level depth the CTE was defined at (references from deeper levels still just scan it).
    pub used: std::cell::Cell<bool>,
    /// INSERT / UPDATE / DELETE / MERGE without RETURNING: it can't be read.
    pub no_returning: bool,
    /// inline_cte: its query, put in place of each reference as a subquery.
    pub inline: Option<std::sync::Arc<Plan>>,
    /// The inlined query stays a query level of its own (as a FROM subquery that isn't
    /// pulled up: `Barrier`), with its ORDER BY's length.
    pub inline_level: Option<Option<usize>>,
    /// A plan-time error of its query (`Binder::defer_plan`): raised where it is read.
    pub deferred: Option<crate::error::Error>,
    /// The recursive term's CYCLE check over its work table's row (`NOT is_cycle`): a
    /// restriction of the work table's scan, as the rewritten WHERE clause is.
    pub work_filter: Option<Expr>,
    /// Its query is a VALUES list (its record columns are opaque: `ScopeCol::opaque_record`).
    pub values: bool,
}

/// An untyped parameter can occur before another use determines its type. Parse
/// analysis checks that each occurrence acquired that same type.
#[derive(Clone, Default)]
struct UnknownParam {
    location: Option<i32>,
    unresolved: bool,
    /// Where it is a field of a row, until that row is compared or made a composite type's, which gives its fields their types.
    in_rows: Vec<i32>,
}

/// What `Binder::leave_statement` put aside.
pub(crate) struct Reach {
    ctes: Vec<Vec<CteDef>>,
    future_ctes: Vec<String>,
    fn_levels: Vec<usize>,
    transitions: Transitions,
    want_sys: bool,
}

/// Whether a statement sees the transition tables of the trigger function being run: SPI passes them to the function's
/// own statements alone, so nothing does unless its binder says so.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum Transitions {
    #[default]
    Unseen,
    Seen,
    /// Analyzed with them, run without (a DECLARE CURSOR the function executes).
    Analyzed,
}

/// How what was bound before looks its names up (`Binder::as_bound`).
struct BoundNames {
    path: crate::catalog::names::SearchPath,
    fmt: crate::types::text::FormatCtx,
}

/// Where an operator is looked for.
#[derive(Clone, Default, PartialEq)]
pub(crate) enum OpScope {
    /// The search path.
    #[default]
    Path,
    /// One a construct of a stored text implies (`pin`): the schemas of the operands' own
    /// types, then pg_catalog.
    Implied,
    /// `OPERATOR(schema.op)`.
    Schema(Arc<str>),
}

pub struct Binder<'b, 'a> {
    pub ctx: &'b ExecCtx<'a>,
    /// Binding a definition the engine stored (`as_bound`): PostgreSQL reads its parse tree, which names
    /// objects by oid.
    bound_before: bool,
    /// The path names are looked up through where it isn't the statement's: a command's, after a wait for a lock.
    pub path: Option<crate::catalog::names::SearchPath>,
    /// Binding a function's body as it is made: a parse tree's names are asked for now, and not again.
    pub creating: bool,
    bound_names: std::cell::OnceCell<Box<BoundNames>>,
    /// `read_literals_as`.
    read_as: Option<Box<crate::types::text::FormatCtx>>,
    pub cat: Arc<Catalog>,
    pub params: Vec<DataType>,
    unknown_params: Vec<UnknownParam>,
    /// `$n` parameters typed by a cast to a domain (`$1::posint`): the domain, which a
    /// ParameterDescription names.
    pub(crate) param_domains: Vec<(usize, u32)>,
    pub(crate) levels: Vec<Level>,
    pub(crate) ctes: Vec<Vec<CteDef>>,
    /// The query level (index into `levels`) of each `ctes` scope's WITH (the last
    /// `ctes.len()` of them are `ctes`'s).
    pub(crate) cte_levels: Vec<usize>,
    /// Items of non-recursive WITH lists being analyzed that aren't visible yet (the one
    /// analyzed and those after it: `p_future_ctes`).
    pub(crate) future_ctes: Vec<String>,
    /// Levels that are SQL function bodies (`$n` reads their arguments).
    pub(crate) fn_levels: Vec<usize>,
    /// Whether what is bound sees the transition tables of the trigger function being run (p_queryEnv).
    pub(crate) transitions: Transitions,
    /// Source positions of string literals (keyed by their text's address), for input errors.
    pub(crate) lit_locs: HashMap<usize, i32>,
    /// After `unify` failed: which of its expressions could not be matched with those before
    /// it (select_common_type's error position, `unmatched_at`).
    pub(crate) unmatched: Option<usize>,
    /// Folded string constants, and arrays of them, whose collation isn't their type's default (keyed by their
    /// text's or array's address; the value keeps it alive): Postgres's folded Const keeps the
    /// collation its expression derived.
    pub(crate) const_colls: HashMap<usize, (Value, Coll)>,
    /// Scalar subqueries (by id) whose column is a table column with a collation other
    /// than its type's default: the collation the subquery derives.
    pub(crate) sub_colls: HashMap<usize, Coll>,
    /// The same of the columns of a subquery that a row is compared with (its id, the column): each is a field of the record it gives.
    pub(crate) sub_field_colls: HashMap<(usize, usize), Coll>,
    /// While a simple CASE's comparisons are bound: the collation its operand derives, which `Expr::CaseTest` stands for.
    pub(crate) case_test_coll: Option<Coll>,
    /// Scalar and ARRAY() subqueries (by id) whose column is of a domain: the domain (or
    /// array-of-domain) type the sub-select has.
    pub(crate) sub_domains: HashMap<usize, u32>,
    /// Deparse mode: the query each sublink (subquery id) runs, as written.
    pub(crate) sublink_nodes: HashMap<usize, pb::Node>,
    /// Deparse mode: the columns each NATURAL join (by its node's address) joins on.
    pub(crate) natural_using: HashMap<usize, Vec<String>>,
    /// Deparse mode: an aliased join's scope inside its alias, by `JoinExpr` address (its
    /// columns numbered from the join's first).
    pub(crate) join_inner: HashMap<usize, Scope>,
    /// The next simple SELECT is a set-operation leaf: unknown-typed literals stay unknown
    /// so the set operation resolves them.
    pub(crate) keep_unknown: bool,
    /// The text being bound names a system column, so the scans of its relations append them. Of the text alone:
    /// `leave_statement` puts it aside, and who binds a stored text says what that names (`names_sys`). A relation
    /// that needs them for itself (a policy, a virtual column) has them in its own scan, without this.
    pub(crate) want_sys: bool,
    /// Binding for display (`pg_get_expr` & co.): keep casts and calls as written instead of
    /// folding them, like the trees Postgres stores.
    pub deparse: bool,
    /// A call was given a parameter's default that isn't immutable (`user_call`, of the calls in a body).
    pub mutable_default: bool,
    /// While a WITH query that only reads is bound, the first error PostgreSQL raises only
    /// when it plans the query (a FULL JOIN without mergeable / hashable clauses, a key
    /// without a collation): kept with the CTE (`CteDef::deferred`), the statement's only
    /// when something reads the CTE (an unreferenced one is never planned).
    pub(crate) defer_plan: std::cell::RefCell<Vec<Option<crate::error::Error>>>,
    /// CheckSelectLocking's failure in a FROM subquery a locking clause was pushed into:
    /// raised by the clause's own level once it is analysed (transformLockingClause runs last).
    pub(crate) lock_pending: Option<crate::error::Error>,
    /// Privileges the statement needs.
    pub(crate) perms: perms::Perms,
    /// A table was read with its inheritance members (`Perms::add_plan_locks`).
    pub(crate) expanded: bool,
    /// Role relation privileges are checked as (a view's owner inside its query).
    pub(crate) check_as: Option<u32>,
    /// The statement being bound reads a column of its target (`ScopeRel::target`): it needs SELECT
    /// on it, whatever it reads of the same table as another relation.
    pub(crate) target_read: bool,
    /// Where it names its target's columns or row, when that is asked for (`note_target`).
    pub(crate) target_refs: Option<Vec<i32>>,
    /// What it needs of its target is noted already: binding it notes that aside (`Binder::target_as`).
    pub(crate) target_noted: bool,
    /// Both of the last statement bound that writes.
    pub(crate) own_target: (bool, Vec<i32>),
    /// Whose rights the texts of views in a rewritten statement have (`rules::as_role`).
    pub(crate) view_roles: Vec<(Option<u32>, bool)>,
    /// The texts of views that are parts of one.
    pub(crate) view_texts: Vec<rules::ViewText>,
    /// Inside an inlined SECURITY DEFINER body: its owner (what current_user is there).
    pub(crate) definer: Option<u32>,
    /// Tables whose policies are being expanded (to catch recursion).
    pub(crate) rls_stack: Vec<u32>,
    /// Views whose queries are being expanded (a view reading itself is infinite recursion).
    pub(crate) view_stack: Vec<u32>,
    /// The views a write is being followed down through (`auto_update_view`): one met again is a ring.
    pub(crate) written_views: Vec<u32>,
    /// What `rules::ruled_under` found, by view and event.
    pub(crate) ruled: std::collections::HashMap<(u32, Option<char>), Option<String>>,
    /// FROM-clause subqueries and views bound so far.
    pub(crate) hidden_rtes: usize,
    /// Each scan's join clause columns so far (`ScanPlan::reltarget`), by range table index;
    /// and the columns LATERAL items read of it (find_lateral_references, before any clause).
    pub(crate) rel_vars: Vec<(crate::sql::plan::Rti, Vec<usize>)>,
    pub(crate) lateral_vars: Vec<(crate::sql::plan::Rti, Vec<usize>)>,
    /// The last whole-row reference bound was of a relation whose whole row is a Var to the
    /// planner (`ScopeRel::whole_var`).
    pub(crate) whole_var_ref: bool,
    /// The statement runs without parameters: `$n` is an error.
    pub no_params: bool,
    /// Binding a query that isn't planned (CREATE VIEW, CREATE TABLE AS ... WITH NO
    /// DATA): what fails only when it's planned or starts (folding a constant call, a merge
    /// join without a collation) doesn't.
    pub unplanned: bool,
    /// Binding a FROM item that a constant false (or NULL) ON keeps from being read, how
    /// many such joins deep: the planner's dummy rel. PostgreSQL's plan shows nothing of it
    /// but its columns' expressions, so a system view there is bound from its definition
    /// whichever it is (`system::defined_view`): there is no scan of it to pay for.
    pub unscanned: u32,
    /// Binding the arms of a UNION ALL under a constant LIMIT (the level they are at, the
    /// count and the offset): each arm is planned for the rows it reads
    /// (set_subquery_pathlist passes the tuple_fraction down).
    pub(crate) arm_limit: Option<(usize, f64, f64)>,
    /// The FROM lists being bound, their lengths (deconstruct_recurse's from_collapse_limit
    /// test for a subquery pulled up into one).
    pub(crate) from_lens: Vec<usize>,
    /// Binding a set operation's tree: how many of its leaf queries are bound so far
    /// (their range table entries are `*SELECT* n`).
    pub(crate) setop_leaves: Option<usize>,
    /// Binding a set operation's tree: whether a leaf's columns were coerced to the tree's
    /// types (is_simple_union_all_recurse: such a UNION ALL is no appendrel).
    pub(crate) setop_coerced: bool,
    /// A FROM subquery being bound whose query level the query above plans (a Subquery
    /// Scan's, once it knows the columns read: remove_unused_subquery_outputs): the level
    /// it is at, whose planning waits; `deferred` once it did.
    pub(crate) defer_level: Option<usize>,
    pub(crate) deferred: bool,
    /// The statement's own query level, while its planning waits for `Analyzed::plan` (a
    /// plain SELECT: `bind_statement` analyzes, then plans); `top_step` once its analysis
    /// reached the point where it would have been planned.
    pub(crate) defer_top: Option<(usize, usize)>,
    pub(crate) top_step: Option<TopStep>,
    /// Planner calls made while analyzing: query levels planned, estimates read. The
    /// statement's top level waits only when none came before it, and an analyzed tree
    /// replans on its own (`Analyzed::replannable`) only with none.
    pub(crate) planned_in_analysis: usize,
    /// IN / ANY sub-selects as bound, before their level was planned (by subquery id):
    /// pull_up_sublinks pulls a join tree up from these (Postgres pulls sublinks up before
    /// planning anything); one that stays a SubPlan runs the plan made of it.
    pub(crate) unplanned_subs: std::collections::HashMap<usize, Arc<Plan>>,
    /// Binding the arms of a CASE: a constant call that fails stays a call until the CASE
    /// knows which arms are reachable (eval_const_expressions never simplifies the others).
    pub(crate) defer_fold: bool,
    /// The statement is only analyzed (a Parse, a Describe): immutable PL/pgSQL calls over
    /// constants, which the planner would run, stay calls (`Procs::deferred`).
    pub defer_procs: bool,
    /// Binding the body of a SQL function the planner runs: it is planned again when it
    /// runs, its PL/pgSQL calls are run then.
    pub(crate) skip_procs: bool,
    /// A definition is being stored, or compared with what was written: PostgreSQL runs no function for that, SQL ones
    /// neither (with `skip_procs`, for those of other languages).
    pub(crate) nothing_runs: bool,
    /// How the call whose body is bound next takes a composite result, when it runs its
    /// function (`bind_user_body` takes it).
    pub(crate) call_row: crate::sql::plan::CallRow,
    pub(crate) procs: Procs,
    /// Values an earlier planning of the statement got for its PL/pgSQL calls, still valid
    /// (`Procs::calls`): taken instead of running them.
    pub proc_memo: Option<Arc<ProcCalls>>,
    /// The FROM list being bound (`bind_from` over a select at this level), whose names say
    /// which outputs of its sub-selects and views nothing reads (`unread`).
    pub(crate) from_stmt: Option<(usize, std::ptr::NonNull<pb::SelectStmt>)>,
    /// What the level above reads of the FROM sub-select or view being bound.
    pub(crate) outer_reads: Option<unread::OuterReads>,
    /// Inside `bind_statement`: the constant expressions that failed to fold, with their
    /// errors. Each stays unfolded; the statement fails with one only if it is still in
    /// the plan once the statement is planned (`fold::first_error`): Postgres folds in
    /// eval_const_expressions, after pulling subqueries up and dropping unused outputs.
    pub(crate) fold_err: Option<Vec<(Expr, crate::error::Error)>>,
    /// While an aggregate's arguments are bound: the query levels of the columns they
    /// reference as written (`lift`), also those folding then drops (`starts_with(NULL,
    /// o.c)`), which decide the aggregate's level as Postgres's parse analysis does.
    pub(crate) agg_refs: Option<Vec<usize>>,
    /// Binding a statement of a SQL function run statement by statement (`call_sql`): its
    /// body is the statement itself.
    pub sql_fn_statement: bool,
    /// Binding a stored query (a view's, a materialized view's): a trigger's transition
    /// tables can't be read.
    pub persistent: bool,
    /// The locations of the source values `insert_row` coerces (a type mismatch points at
    /// its value: transformAssignedExpr).
    pub(crate) insert_locs: Vec<i32>,
    /// The domains of the columns `insert_row` is given values of.
    pub(crate) insert_domains: Vec<Option<u32>>,
    /// Binding a call the executor makes through fmgr (a partition key's support
    /// function): a SQL function's body is never inlined into it.
    pub(crate) fmgr_call: bool,
    /// A custom plan: `$n` is its value.
    pub param_consts: bool,
    /// A constant cast by a routine that isn't immutable was left to run (`fold_cast`): of a custom plan's values,
    /// `custom::estimate_casts` evaluates such casts as planning does.
    pub kept_casts: bool,
    /// An analysis to be kept: where its SELECT's own level placed the WHERE is noted
    /// (`custom::WhereSite`), for custom plans made from it (`Analyzed::bind_values`).
    pub keep_site: bool,
    /// The statement is bound to be explained, not run or kept (EXPLAIN of a statement that
    /// isn't a prepared one's): its plan stays as the planner left it. EXPLAIN shows the same
    /// tree for it as for the plan a run takes (`explain::ordered_plan`, which costs a build
    /// of that tree), and EXPLAIN ANALYZE swaps in the trees it shows itself
    /// (`explain::analyzed_plan`).
    pub as_planned: bool,
    pub(crate) where_site: custom::Sites,
    /// Relations that exist but can't be referenced here (the other side of a MERGE NOT
    /// MATCHED clause), for errors.
    pub(crate) unreachable: Vec<ScopeRel>,
    /// Binding a MERGE (view column errors say "merge into").
    pub(crate) in_merge: bool,
    /// Binding INSERT ... ON CONFLICT DO UPDATE (view column errors say "insert into").
    pub(crate) in_conflict: bool,
    /// While binding MERGE ... RETURNING: the level and row position of merge_action().
    pub(crate) merge_action: Option<(usize, usize)>,
    /// Binding UPDATE / DELETE of a parent table that has children (or a partitioned
    /// table): the source reads the whole tree through one Append.
    pub(crate) dml_inh: bool,
    /// Where the first call of a user-defined function was bound (virtual generated columns
    /// can't use them).
    pub user_fn_loc: Option<i32>,
    /// The next SQL function body bound gets `Level::inline_args`.
    pub fold_args: bool,
    /// A function argument or PL/pgSQL variable was referenced (the statement has
    /// parameters: plpgsql's `paramnos`, which custom plans need).
    pub fn_args_used: bool,
    /// A variable of the function the command runs in is used (`of_caller`).
    pub caller_vars_used: bool,
    /// The next SQL function body bound is inlined in place of its call (`in_sql_fn`).
    pub(crate) inline_body: bool,
    /// The level whose expression is being bound (`bind_expr_unmarked`): a
    /// subexpression of it is checked with it.
    pub(crate) expr_top: usize,
    /// SQL functions whose bodies are being inlined into the query being planned now
    /// (inline_function's `active_fns`): a call of one isn't inlined again. A body planned
    /// as a statement of its own starts a list of its own, as fmgr_sql plans its body.
    pub(crate) inlining: Vec<u32>,
    /// SQL functions whose bodies are being bound, inlined or not: a call of one that isn't
    /// inlined runs its body when called (plans it then), as Postgres runs every call that
    /// isn't inlined, so recursion binds each body once.
    pub(crate) bodies: Vec<u32>,
    /// The statement whose WITH clause is bound next: how often it names each of its
    /// items (cterefcount), for inlining them.
    pub(crate) cte_refs: Option<std::collections::HashMap<String, usize>>,
    /// The privileges a SQL function run by the executor needs (`in_sql_fn`).
    pub fn_perms: Option<perms::Perms>,
    /// What failed to fold in the body bound last (`in_sql_fn`), for its plan (`sql_fn_plan`).
    pub(crate) fn_folds: Option<Vec<(Expr, crate::error::Error)>>,
    /// A body bound again for a call: what failed to fold in it before (`Plan::Context::folds`). A call among it isn't run twice.
    pub(crate) known_folds: Vec<(Expr, crate::error::Error)>,
    /// Collecting dependencies (pg_depend): (catalog, oid) of the user types values were
    /// coerced to and the user operators applied. Views referenced along the way don't
    /// contribute (nor their relations and functions).
    pub(crate) deps: Option<Vec<(u32, u32)>>,
    /// With `deps`: the columns of composite types' relations read through functions'
    /// results (`ScopeCol::rowtype_col`).
    pub(crate) rowtype_deps: Vec<(u32, i16)>,
    /// Binding a stored view's query: the function result columns it read when it was
    /// made (`ViewDef::rowtype_cols`).
    pub(crate) view_rowtypes: Option<Arc<Vec<(u32, i16, String, DataType)>>>,
    /// The view just bound: its columns that fail where they are used (by position).
    pub(crate) view_raised: Vec<(usize, Expr)>,
    /// Binding a rule action: the triggering statement's rows its OLD / NEW read (the
    /// `*RULE*` FROM item).
    pub(crate) rule_src: Option<rules::RuleSource>,
    /// (relation, event) of the rules being applied, outermost first (to catch recursion).
    pub(crate) rule_events: Vec<(u32, char)>,
    /// Binding an INSERT's rows for its relation's rules: the relation (a view too) is
    /// written as itself.
    pub(crate) rule_target: Option<u32>,
    /// What the views a statement was rewritten through, down to a relation with rules, leave for it.
    pub(crate) written_through: rules::WrittenThrough,
    /// CREATE RULE's check of an action: views are written as themselves, and no rules
    /// apply.
    pub(crate) rule_validate: bool,
    /// Binding the query of a view locked FOR UPDATE / SHARE: its relations need UPDATE.
    pub(crate) view_lock: bool,
    /// A FOR UPDATE / SHARE pushed into a FROM subquery or a view's query (applyLockingClause,
    /// pushedDown): the binder level of the query it locks every relation of.
    pub(crate) pushed_lock: Option<(usize, select::Locking)>,
    /// The events (trigger type bits) a write through an updatable view does: a view under
    /// it with INSTEAD OF triggers for them takes the write.
    pub(crate) view_events: u16,
    /// Recording what the names of a stored definition resolve to (`refs`).
    pub(crate) refs: Option<Box<refs::RefLog>>,
    next_id: usize,
    /// The range table index of the relation being bound (`ScanPlan::rtindex`).
    pub(crate) cur_rtindex: u32,
    /// The flattened range table length of the last query level bound (`Level::rt_flat`).
    pub(crate) last_rt_flat: u32,
    /// `Level::written` of that level.
    pub(crate) last_written: Written,
    last_hash_keys: Option<Vec<Option<HashKey>>>,
    /// The expression bound next is a WHERE or JOIN ... ON condition by itself, or an arm of one's ANDs, as written.
    pub(crate) qual_root: bool,
    /// While a value of an IN list is bound: the level the IN is of, and whether a column of it was read.
    pub(crate) cols_read: Option<(usize, bool)>,
    /// The EXISTS sub-selects of `SelectState::as_written` levels still to be stripped, by id.
    pub(crate) late_exists: Vec<usize>,
    /// How names are looked up: by the path, or in a stored definition's table (`decisions`).
    pub(crate) mode: decisions::Mode,
    /// Don't look into the bodies of the functions called: only the definition's own names matter, and
    /// after a rename a body may not bind (`Reading::Follow`).
    pub(crate) closed_bodies: bool,
    /// A definition is followed through a rename (`Reading::Follow`), or this is one that it reads: no other
    /// is read then but a view's query, for they may not have been followed yet (`place::stand_in`).
    pub(crate) following: bool,
    /// A tree is printed, over scopes of its own (`nodetree`): it asks which column a reference is, but doesn't
    /// say.
    pub(crate) own_scopes: bool,
    /// The domains whose checks are being bound, the outermost first.
    pub(crate) open_domains: Vec<u32>,
    /// Domains' CHECKs that can't be bound fail the first value, not the statement (`bind_late`): the error of one is kept here.
    pub(crate) late_domain: Option<Option<Error>>,
    /// The definitions are bound for a row that is being written, not for a plan (`checks_now`, `domain_now`).
    pub(super) for_a_row: bool,
    /// The body of an immutable SQL function was run for its value as something was bound.
    pub(crate) ran_body: bool,
    /// What is bound is asked whether it could be written now: the literals of `plain_domains` are checked, though nothing runs.
    pub(crate) as_written: bool,
    /// A CHECK is being bound (`bind_late`, `domain_coerce`).
    pub(super) in_check: bool,
    /// The calls that planning runs and that were left (`skip_procs`), in an SQL function's body too.
    pub(super) left_calls: Vec<crate::sql::plan::LeftCall>,
    /// A body is merged with the calls left in it: they have values before what is bound runs (`TableRules::checks_anew`).
    pub(super) merges_calls: bool,
    /// Where the text being bound starts in the definition's (`Function::body_at`).
    pub(crate) text_at: i32,
    /// The next body bound is the definition whose names the mode finds: one being made, or renamed.
    pub(crate) body_here: bool,
    /// The body bound next is left to when it runs (`or_when_called`).
    pub(crate) body_later: bool,
    /// A stored definition's `ROW(...)::composite` whose type's columns have other types now.
    pub(crate) stale_rows: Vec<StaleRow>,
    /// A partition's trigger condition is bound over the partitioned table it was written for: that one's oid and the partition's,
    /// which is what OLD's and NEW's `tableoid` is.
    pub(crate) rows_of: Option<(u32, u32)>,
    /// Where an operator written without a schema is looked for (`pin`).
    pub(crate) op_scope: OpScope,
    /// Binding a stored text's call: a literal read as a reg* type that names a built-in
    /// object is that object (`pin::STORED_CALL`).
    pub(crate) stored_call: bool,
}

/// Make what the binder reads of the catalog through thread-locals (made casts, built-in
/// operator families with made types) `cat`'s: each binder does, and so does each statement
/// and DDL command, whose lookups outside a binder (CREATE AGGREGATE's support functions,
/// PL/pgSQL assignment casts) would see the last binder's on the thread, which may be of a
/// catalog before a DROP CAST or a rollback.
pub(crate) fn note_catalog(cat: &crate::catalog::Catalog) {
    crate::types::cast::set_user_casts(cat.casts.values().map(|c| &**c));
    optimize::note_alias_families(cat);
    crate::types::collation::note_default(cat);
}

/// A ROW() a stored definition makes of a composite type, columns of which have other types now: running it is an
/// error, `raises`; reading one of the others of `items` isn't.
pub(crate) struct StaleRow {
    pub error: Error,
    raises: Expr,
    items: Vec<Expr>,
}

impl StaleRow {
    /// Whether `e` still computes it. (Not when a field was read of it, or of a row it is in.)
    pub fn is_in(&self, e: &Expr) -> bool {
        let mut found = false;
        e.walk(&mut |x| found |= self.raises.same_as(x));
        found
    }
}

/// What the name of a column begins with that was added to a table after the stored definition being
/// bound was made: no name in a text does.
pub(crate) const LATER: char = '\0';

/// The binder's thread-local flags not at rest (`scoped::unsettled_for_test`).
pub(crate) fn unsettled(out: &mut Vec<&'static str>) {
    expr::unsettled(out);
    sublink::unsettled(out);
    if ONLY_LOOKING.get() {
        out.push("binder::ONLY_LOOKING");
    }
}

/// A column of a composite type as a text knows it, and where it is now (None: dropped).
pub(crate) struct KnownField {
    pub name: String,
    pub ty: DataType,
    pub now: Option<usize>,
}

/// How a literal read as its type was becomes a value of the type as it is (`Binder::literal_type`).
enum WasOf {
    Same,
    Array(Box<WasOf>),
    /// Of so many columns now: where each then is.
    Row(usize, Vec<(Option<usize>, WasOf)>),
}

impl WasOf {
    fn carry(&self, v: Value) -> Value {
        match (self, v) {
            (WasOf::Array(of), Value::Array(a)) if !matches!(**of, WasOf::Same) => {
                let mut a = (*a).clone();
                a.items = a.items.into_iter().map(|v| of.carry(v)).collect();
                Value::Array(Arc::new(a))
            }
            (WasOf::Row(n, fields), Value::Record(r)) => {
                let mut now = vec![Value::Null; *n];
                for ((at, of), v) in fields.iter().zip(r.iter()) {
                    if let Some(i) = at {
                        now[*i] = of.carry(v.clone());
                    }
                }
                Value::Record(Arc::new(now))
            }
            (_, v) => v,
        }
    }
}

thread_local! {
    static ONLY_LOOKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `f`, which looks at stored definitions (for the types and columns in them, to store or to print one) and computes none:
/// what it binds runs no function, whoever makes the binder, the planner's own too. What it bound can be computed afterwards:
/// its calls are calls still.
pub(crate) fn only_looking<R>(f: impl FnOnce() -> R) -> R {
    let _looking = look();
    f()
}

/// `only_looking` while it is held.
#[must_use = "it is over when the guard is dropped"]
pub(crate) fn look() -> crate::scoped::CellGuard<bool> {
    crate::scoped::set(&ONLY_LOOKING, true, "binder::ONLY_LOOKING")
}

/// `f`, which computes what the command itself has written, though that is only analyzed (`Binder::check_literal`).
fn computing<R>(f: impl FnOnce() -> R) -> R {
    let _g = crate::scoped::set(&ONLY_LOOKING, false, "binder::ONLY_LOOKING");
    f()
}

/// The planning `f` of an analyzed statement that is to be run or not (`runs`).
fn planning<R>(runs: bool, f: impl FnOnce() -> R) -> R {
    if runs { f() } else { only_looking(f) }
}

/// Whether `only_looking` runs: for what can do without a function's value.
pub(crate) fn looks_only() -> bool {
    ONLY_LOOKING.get()
}

/// A function is about to run: an error under `only_looking`, whose rights it would run with being nobody's decision.
pub(crate) fn may_compute_now() -> Result<()> {
    match ONLY_LOOKING.get() {
        true => Err(crate::error::internal("a function would run for a definition that is only looked at")),
        false => Ok(()),
    }
}

impl<'b, 'a> Binder<'b, 'a> {
    pub fn new(ctx: &'b ExecCtx<'a>, params: Vec<DataType>) -> Self {
        let cat = ctx.catalog();
        note_catalog(&cat);
        ctx.follow_names(&cat);
        partition::set_pruning(
            ctx.sess
                .settings
                .borrow()
                .get_raw("enable_partition_pruning")
                .is_none_or(|v| !matches!(v.as_str(), "off" | "false" | "0")),
        );
        let over = ctx.bound(cat.version);
        Binder {
            cat,
            ctx,
            bound_before: false,
            path: None,
            creating: false,
            bound_names: std::cell::OnceCell::new(),
            read_as: None,
            params,
            unknown_params: Vec::new(),
            param_domains: Vec::new(),
            levels: vec![Level::new()],
            ctes: Vec::new(),
            cte_levels: Vec::new(),
            future_ctes: Vec::new(),
            fn_levels: Vec::new(),
            transitions: Transitions::Unseen,
            lit_locs: HashMap::new(),
            unmatched: None,
            const_colls: HashMap::new(),
            sub_colls: HashMap::new(),
            sub_field_colls: HashMap::new(),
            case_test_coll: None,
            sub_domains: HashMap::new(),
            sublink_nodes: HashMap::new(),
            natural_using: HashMap::new(),
            join_inner: HashMap::new(),
            keep_unknown: false,
            want_sys: false,
            deparse: false,
            mutable_default: false,
            defer_plan: Default::default(),
            lock_pending: None,
            perms: perms::Perms::new(over),
            expanded: false,
            check_as: None,
            target_read: false,
            target_refs: None,
            target_noted: false,
            own_target: Default::default(),
            view_roles: Vec::new(),
            view_texts: Vec::new(),
            open_domains: Vec::new(),
            late_domain: None,
            for_a_row: false,
            ran_body: false,
            as_written: false,
            in_check: false,
            left_calls: Vec::new(),
            merges_calls: false,
            definer: None,
            rls_stack: Vec::new(),
            view_stack: Vec::new(),
            written_views: Vec::new(),
            ruled: Default::default(),
            hidden_rtes: 0,
            rel_vars: Vec::new(),
            lateral_vars: Vec::new(),
            whole_var_ref: false,
            no_params: false,
            unplanned: false,
            unscanned: 0,
            arm_limit: None,
            from_lens: Vec::new(),
            setop_leaves: None,
            setop_coerced: false,
            defer_level: None,
            deferred: false,
            defer_top: None,
            top_step: None,
            planned_in_analysis: 0,
            unplanned_subs: Default::default(),
            defer_fold: false,
            defer_procs: false,
            skip_procs: ONLY_LOOKING.get(),
            nothing_runs: ONLY_LOOKING.get(),
            call_row: Default::default(),
            procs: Procs::default(),
            proc_memo: None,
            from_stmt: None,
            outer_reads: None,
            fold_err: None,
            agg_refs: None,
            sql_fn_statement: false,
            persistent: false,
            insert_locs: Vec::new(),
            insert_domains: Vec::new(),
            fmgr_call: false,
            param_consts: false,
            mode: decisions::Mode::Free,
            stale_rows: Vec::new(),
            rows_of: None,
            body_here: false,
            body_later: false,
            closed_bodies: false,
            following: false,
            own_scopes: false,
            text_at: 0,
            op_scope: OpScope::Path,
            stored_call: false,
            kept_casts: false,
            keep_site: false,
            as_planned: false,
            where_site: custom::Sites::None,
            unreachable: Vec::new(),
            in_merge: false,
            in_conflict: false,
            merge_action: None,
            dml_inh: false,
            user_fn_loc: None,
            fold_args: false,
            fn_args_used: false,
            caller_vars_used: false,
            inline_body: false,
            expr_top: usize::MAX,
            inlining: Vec::new(),
            bodies: Vec::new(),
            cte_refs: None,
            fn_perms: None,
            fn_folds: None,
            known_folds: Vec::new(),
            deps: None,
            rowtype_deps: Vec::new(),
            view_rowtypes: None,
            view_raised: Vec::new(),
            rule_src: None,
            rule_events: Vec::new(),
            rule_target: None,
            written_through: Default::default(),
            rule_validate: false,
            view_lock: false,
            pushed_lock: None,
            view_events: 0,
            refs: None,
            next_id: 1,
            cur_rtindex: 0,
            last_rt_flat: 0,
            last_written: Written::default(),
            last_hash_keys: None,
            qual_root: false,
            cols_read: None,
            late_exists: Vec::new(),
        }
    }

    /// A new scan's place in the range table (`ScanPlan::rti`): a pulled-up subquery's
    /// relations after the query's own (by query level), then in the order bound.
    pub(crate) fn next_rti(&mut self) -> crate::sql::plan::Rti {
        let depth = self.levels.len();
        crate::sql::plan::Rti((depth << 40) | (self.fresh_id() & ((1 << 40) - 1)))
    }

    /// A new range table entry of this level (`ScanPlan::rtindex`).
    pub(crate) fn add_rte(&mut self) -> u32 {
        let l = self.level();
        l.rt_len += 1;
        l.rt_len
    }

    /// The level's FROM subqueries pulled up: their relations' range table indexes after
    /// the level's own entries (`base` of them), in order.
    pub(crate) fn apply_pullups(&mut self, p: &mut crate::sql::plan::Plan, base: u32) {
        let ups = std::mem::take(&mut self.level().pullups);
        let subs = std::mem::take(&mut self.level().sublinks);
        fn present(p: &crate::sql::plan::Plan, lo: usize, hi: usize) -> bool {
            if let crate::sql::plan::Plan::Scan(s) = p {
                let id = s.rti.0 & ((1 << 40) - 1);
                return id > lo && id < hi;
            }
            crate::sql::explain::plan_inputs(p).into_iter().any(|c| present(c, lo, hi))
        }
        let mut off = base;
        let mut shifts = Vec::new();
        let mut late = Vec::new();
        for (lo, hi, len, exists) in subs {
            if !present(p, lo, hi) {
                continue;
            }
            if exists {
                shifts.push((lo, hi, off));
                off += len;
            } else {
                off += 1;
                late.push((lo, hi, len));
            }
        }
        for (lo, hi, len) in ups.into_iter().chain(late) {
            shifts.push((lo, hi, off));
            off += len;
        }
        self.level().rt_flat = off;
        if shifts.is_empty() {
            return;
        }
        fn go(p: &mut crate::sql::plan::Plan, shifts: &[(usize, usize, u32)]) {
            if let crate::sql::plan::Plan::Scan(s) = p {
                let id = s.rti.0 & ((1 << 40) - 1);
                if let Some((_, _, off)) = shifts.iter().find(|(lo, hi, _)| id > *lo && id < *hi)
                    && s.rtindex.0 > 0
                {
                    s.rtindex.0 += off;
                }
                return;
            }
            for c in crate::sql::explain::plan_inputs_mut(p) {
                go(std::sync::Arc::make_mut(c), shifts);
            }
        }
        go(p, &shifts);
    }

    /// A query bound elsewhere (an inlined CTE's) read here as a subquery: its scans take
    /// places in the range table after this level's, keeping their order.
    pub(crate) fn restamp_rti(&mut self, p: &mut crate::sql::plan::Plan) {
        self.restamp_rti_below(p, 0)
    }

    /// `restamp_rti` for the scans at query levels `min_depth` and deeper only.
    pub(crate) fn restamp_rti_below(&mut self, p: &mut crate::sql::plan::Plan, min_depth: usize) {
        fn scans<'p>(p: &'p mut crate::sql::plan::Plan, out: &mut Vec<&'p mut crate::sql::plan::ScanPlan>) {
            if let crate::sql::plan::Plan::Scan(s) = p {
                out.push(s);
                return;
            }
            for c in crate::sql::explain::plan_inputs_mut(p) {
                scans(std::sync::Arc::make_mut(c), out);
            }
        }
        let mut all = Vec::new();
        scans(p, &mut all);
        all.retain(|s| s.rti.0 >> 40 >= min_depth);
        all.sort_by_key(|s| s.rti);
        let depth = self.levels.len() + 1;
        for s in all {
            s.rti = crate::sql::plan::Rti((depth << 40) | (self.fresh_id() & ((1 << 40) - 1)));
        }
    }

    pub fn fresh_id(&mut self) -> usize {
        // Unique per process run (not per binder), so cached subquery results never collide
        // across statements sharing an ExecCtx: a SQL function's statements, each bound by a
        // binder of its own, run in their caller's context, whose sub-selects and CTEs are
        // cached by id. (Wrapping well below the ids EXPLAIN and the planner hand out.)
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(2);
        if let Some(id) = decisions::checking_id() {
            self.next_id = id;
            return id;
        }
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % (1 << 38);
        self.next_id = id.max(2);
        self.next_id
    }

    /// Whether the statement is one that a definition keeps, analysed for what it names or depends on: never rewritten.
    pub(crate) fn defines(&self) -> bool {
        self.rule_validate || self.deps.is_some() || self.refs.is_some()
    }

    pub(crate) fn level(&mut self) -> &mut Level {
        self.levels.last_mut().unwrap()
    }

    pub(crate) fn scope(&self) -> &Scope {
        &self.levels.last().unwrap().scope
    }

    /// Planning ran immutable PL/pgSQL call `func` over `args`, which gave `value`.
    pub(crate) fn note_proc_call(&mut self, func: u32, args: Vec<Value>, value: Value) {
        let definer = self.definer;
        Arc::make_mut(self.procs.calls.get_or_insert_default()).calls.push((func, definer, args, value));
    }

    pub(crate) fn clause(&self) -> Clause {
        self.levels.last().unwrap().clause
    }

    /// A sub-select bound now is in a WHERE or JOIN ... ON clause (`Subquery::qual`).
    pub(crate) fn binding_qual(&self) -> bool {
        matches!(self.clause(), Clause::Where | Clause::JoinOn)
    }

    /// Binding the target list (EXPRKIND_TARGET: the select list and its resjunk entries,
    /// an UPDATE's SET list, a one-row INSERT's values, RETURNING).
    pub(crate) fn binding_tlist(&self) -> bool {
        matches!(
            self.clause(),
            Clause::Select
                | Clause::OrderBy
                | Clause::DistinctOn
                | Clause::Window
                | Clause::Returning
                | Clause::UpdateSet
                | Clause::ValuesSingle
        )
    }

    /// Run `f` with `clause` as the current clause.
    pub(crate) fn in_clause<T>(
        &mut self,
        clause: Clause,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.in_condition(clause, matches!(clause, Clause::Where | Clause::JoinOn), f)
    }

    /// Bind a join's ON. (pull_up_sublinks: none of a full join's sub-selects is made a join, and of an outer join's only one that reads nothing but
    /// its nullable side. `nleft`: the left side's columns.)
    pub(crate) fn in_on(&mut self, kind: JoinKind, nleft: usize, f: impl FnOnce(&mut Self) -> Result<Expr>) -> Result<Expr> {
        let e = self.in_condition(Clause::JoinOn, kind != JoinKind::Full, f)?;
        if !matches!(kind, JoinKind::Left | JoinKind::Right) {
            return Ok(e);
        }
        e.transform(&mut |x| {
            Ok(match x {
                Expr::Subquery(mut s) => {
                    let other = s.left.iter().chain(&s.params).any(|e| e.columns().iter().any(|&c| (c < nleft) == (kind == JoinKind::Left)));
                    if other {
                        s.joined = Joined::No;
                    }
                    Expr::Subquery(s)
                }
                x => x,
            })
        })
    }

    /// `in_clause`; `root`: whether sub-selects it asks for by themselves are made joins (`qual_root`).
    pub(crate) fn in_condition<T>(&mut self, clause: Clause, root: bool, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let prev = std::mem::replace(&mut self.level().clause, clause);
        self.qual_root = root;
        let r = f(self);
        self.qual_root = false;
        self.level().clause = prev;
        r
    }

    /// Bind inside a new query level. Returns the result and the level's params.
    pub(crate) fn in_level<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<(T, Vec<Expr>)> {
        self.levels.push(Level::new());
        // A subquery is planned on its own: its constant calls fold (and fail) whatever
        // CASE arm it sits in.
        let defer = std::mem::take(&mut self.defer_fold);
        let r = f(self);
        self.defer_fold = defer;
        let mut lvl = self.levels.pop().unwrap();
        self.last_rt_flat = lvl.rt_flat.max(lvl.rt_len);
        self.last_written = lvl.written;
        self.last_hash_keys = lvl.hash_keys.take();
        if let Some(parent) = self.levels.last_mut()
            && matches!(parent.clause, Clause::Select | Clause::Having | Clause::OrderBy | Clause::DistinctOn)
            && !parent.st.in_agg
        {
            parent.st.sub_params.extend(lvl.params.iter().cloned());
        }
        Ok((r?, lvl.params))
    }

    /// Bind with a fresh FROM scope and SELECT state at the same level (set-operation
    /// branches, which run within the same outer row).
    pub(crate) fn in_sibling<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let scope = std::mem::take(&mut self.level().scope);
        let st = std::mem::take(&mut self.level().st);
        let r = f(self);
        let lvl = self.level();
        lvl.scope = scope;
        lvl.st = st;
        r
    }

    /// Make an expression from level `from` usable in the current level, adding params to
    /// every level in between.
    pub(crate) fn lift(&mut self, from: usize, mut e: Expr) -> Expr {
        if let Some(r) = &mut self.agg_refs
            && !r.contains(&from)
        {
            r.push(from);
        }
        let cur = self.levels.len() - 1;
        if from < cur && !e.columns().is_empty() {
            self.levels[from + 1].reads += 1;
        }
        for l in from + 1..=cur {
            let ty = e.ty();
            let params = &mut self.levels[l].params;
            let idx = match params.iter().position(|p| p.same_as(&e)) {
                Some(i) => i,
                None => {
                    params.push(e);
                    params.len() - 1
                }
            };
            e = Expr::Outer(1, idx, ty);
        }
        e
    }

    // ── statements ──

    /// Bind a statement that runs as a plan: SELECT / VALUES / INSERT / UPDATE / DELETE.
    pub fn bind_statement(&mut self, n: &pb::Node) -> Result<BoundQuery> {
        let ctx = self.ctx;
        let _own = ctx.own_planning();
        self.bind_statement_within(n)
    }

    /// `bind_statement` of a part of the statement being planned: an error of its planning is that one's.
    pub(crate) fn bind_statement_within(&mut self, n: &pb::Node) -> Result<BoundQuery> {
        // (CREATE VIEW, WITH NO DATA: only analyzed by PostgreSQL. No function runs for an estimate, and none can raise.)
        let _held = self.unplanned.then(|| self.ctx.hold_estimates());
        self.analyze_statement(n)?.into_bound(self.ctx)
    }

    /// What statement `n` is, to be compared (`decisions::as_written`).
    pub(crate) fn shown_statement(&mut self, n: &pb::Node) -> Result<String> {
        self.analyze_statement(n).map(|a| format!("{:?}", a.plan))
    }

    /// Parse analysis of a statement that runs as a plan: `bind_statement` without the
    /// planning of its top query level (`Analyzed::plan` does it, as often as asked).
    pub fn analyze_statement(&mut self, n: &pb::Node) -> Result<Analyzed> {
        decisions::check_statement(self, n);
        // Postgres folds constant calls when it plans, after parse analysis: a call that
        // fails to fold fails only once the whole statement has been analysed.
        let prev = self.fold_err.replace(Vec::new());
        // (So do the errors of planning its levels, which the binder plans as it goes: parse
        // analysis's errors, a later level's ungrouped column say, come first.)
        self.defer_plan.borrow_mut().push(None);
        let r = crate::stack::guard(|| self.bind_statement_inner(n));
        // A pushed-down locking clause fails after the rest of parse analysis.
        let r = match (r, self.lock_pending.take()) {
            (Ok(_), Some(e)) => Err(e),
            (r, _) => r,
        };
        // (Who may not use the relation is told so, not what is wrong with it. The rights alone: nothing is locked yet.)
        if matches!(&r, Err(e) if e.message == decisions::UNUSABLE) {
            self.ctx.with_catalog(|cat| perms::check_privileges(&self.perms, cat, self.ctx))?;
        }
        let plan_err = self.defer_plan.borrow_mut().pop().flatten();
        let fold_err = std::mem::replace(&mut self.fold_err, prev).unwrap_or_default();
        let mut a = r?;
        a.plan_err = plan_err;
        a.fold_err = fold_err;
        Ok(a)
    }

    /// A SQL function's statement planned when its call runs (`call_sql`), with the errors
    /// of constant folding Postgres raises while it plans it, as `bind_statement`'s.
    pub(crate) fn bind_sql_fn_statement(
        &mut self,
        f: &crate::catalog::Function,
        args: &[Expr],
    ) -> Result<(Plan, Vec<OutCol>)> {
        let prev = self.fold_err.replace(Vec::new());
        let r = self.bind_user_body(f, args);
        let pending = std::mem::replace(&mut self.fold_err, prev).unwrap_or_default();
        let (plan, cols) = r?;
        if !pending.is_empty()
            && let Some(e) = fold::first_error(&settled(&plan), &pending, self.ctx)
        {
            return Err(e);
        }
        Ok((plan, cols))
    }

    /// A constant expression `e` failed to fold with `err`: it stays unfolded. Inside a
    /// statement the error waits for the plan (`fold_err`); binding a lone expression it is
    /// raised now, unless folding is deferred (a CASE arm, a default) or nothing is planned.
    /// An error PostgreSQL raises when it plans a query: kept with the WITH query being bound
    /// (`defer_plan`), else the statement's.
    pub(crate) fn plan_error(&self, e: crate::error::Error) -> Result<()> {
        match self.defer_plan.borrow_mut().last_mut() {
            Some(slot) => {
                slot.get_or_insert(e);
                Ok(())
            }
            None => Err(e),
        }
    }

    pub(crate) fn fold_failed(&mut self, e: &Expr, err: crate::error::Error) -> Result<()> {
        if self.unplanned || self.nothing_runs {
            return Ok(());
        }
        match &mut self.fold_err {
            Some(list) => {
                // (With the CONTEXT of where it was folded: an inlined SQL function's body,
                // say.)
                let err = err.in_frames(&self.ctx.sess.frames.borrow());
                list.push((e.clone(), err));
                Ok(())
            }
            None if self.defer_fold => Ok(()),
            None => Err(err),
        }
    }

    /// Whether some constant expression failed to fold in this statement so far.
    pub(crate) fn folds_failed(&self) -> bool {
        self.fold_err.as_ref().is_some_and(|l| !l.is_empty())
    }

    fn bind_statement_inner(&mut self, n: &pb::Node) -> Result<Analyzed> {
        let _looking = self.looking();
        crate::stack::check()?;
        let _rls = optimize::begin_statement_rls();
        // (Row-level security applying to a table the statement names: its own quals
        // sit at a higher security level.)
        if let Some(ne) = n.node.as_ref() {
            // (A security barrier view too.)
            let applies = ne.nodes().into_iter().any(|(x, ..)| match x {
                pg_query::NodeRef::RangeVar(rv) => {
                    let (tables, barrier) = self.cat.rls_named(&rv.relname);
                    barrier
                        || tables
                            .iter()
                            .any(|t| self.rls_enabled(t).unwrap_or(false))
                }
                _ => false,
            });
            if applies {
                optimize::mark_statement_rls();
            }
        }
        let mut a = self.bind_statement_body(n)?;
        a.rls = optimize::statement_rls();
        Ok(a)
    }

    /// An IS NULL test, ROW field or "any" argument leaves its parameter untyped.
    fn leave_untyped(&mut self, i: usize) {
        if let Some(p) = self.unknown_params.get_mut(i) {
            p.unresolved = true;
        }
    }

    /// The same for field `e` of a ROW(), which `n` is. (Only as long as it is a row's: `fields_typed`.)
    fn leave_field_untyped(&mut self, e: &Expr, n: &pb::Node) {
        if let Expr::Param(i, DataType::Unknown) = e
            && let Some(p) = self.unknown_params.get_mut(*i)
        {
            let at = if let Some(NodeEnum::ParamRef(p)) = ast::inner(n) { p.location } else { -1 };
            if !p.in_rows.contains(&at) {
                p.in_rows.push(at);
            }
        }
    }

    /// The fields of a row are compared with others', or are a composite type's: each parameter among them takes its type from there, as
    /// one that stands by itself does (transformAExprOp compares two rows' fields, the row is gone). The last row it was in is this one.
    fn fields_typed(&mut self, items: &[Expr]) {
        for e in items {
            if let Expr::Param(i, DataType::Unknown) = e
                && let Some(p) = self.unknown_params.get_mut(*i)
            {
                p.in_rows.pop();
            }
        }
    }

    /// `e`, bound before a comparison that gave a parameter in it its type, for the next one (transformAExprBetween transforms a copy of the
    /// written operand for each).
    fn typed_since(&self, e: &Expr) -> Expr {
        match e {
            Expr::Param(i, DataType::Unknown) => Expr::Param(*i, self.params[*i].clone()),
            Expr::Row(items, _) if items.iter().any(|i| matches!(i, Expr::Param(_, DataType::Unknown))) => {
                let items: Vec<Expr> = items.iter().map(|i| self.typed_since(i)).collect();
                let ty = DataType::row(items.iter().enumerate().map(|(i, e)| (format!("f{}", i + 1), e.ty())).collect());
                Expr::Row(items, ty)
            }
            _ => e.clone(),
        }
    }

    fn check_untyped_params(&self) -> Result<()> {
        // check_variable_parameters precedes the final check for undetermined types.
        let mut first = None;
        for (i, p) in self.unknown_params.iter().enumerate() {
            if !p.unresolved && p.in_rows.is_empty() {
                continue;
            }
            if !matches!(self.params[i], DataType::Unknown) {
                return Err(ast::with_pos(
                    Error::new(
                        code::AMBIGUOUS_PARAMETER,
                        format!("could not determine data type of parameter ${}", i + 1),
                    ),
                    p.location.unwrap_or(-1),
                ));
            }
            first.get_or_insert(i);
        }
        if let Some(i) = first {
            return Err(Error::new(
                code::INDETERMINATE_DATATYPE,
                format!("could not determine data type of parameter ${}", i + 1),
            ));
        }
        Ok(())
    }

    /// The statement's command for ExecCheckXactReadOnly (`Perms::command`), from the first
    /// statement bound (an outer one's, for what it contains).
    pub(crate) fn note_command(&mut self, n: &pb::Node) {
        if self.perms.command.is_some() {
            return;
        }
        self.perms.command = match ast::inner(n) {
            // (CreateCommandName names a statement's first row mark's strength.)
            Some(pg_query::NodeEnum::SelectStmt(s)) => Some(lock_tag(&s.locking_clause).unwrap_or("SELECT")),
            Some(pg_query::NodeEnum::InsertStmt(_)) => Some("INSERT"),
            Some(pg_query::NodeEnum::UpdateStmt(_)) => Some("UPDATE"),
            Some(pg_query::NodeEnum::DeleteStmt(_)) => Some("DELETE"),
            Some(pg_query::NodeEnum::MergeStmt(_)) => Some("MERGE"),
            _ => None,
        };
    }

    fn bind_statement_body(&mut self, n: &pb::Node) -> Result<Analyzed> {
        self.names_sys(n, None);
        // A relation with rules: the statements they make of it (planned already).
        if let Some((plan, cols)) = self.bind_rewritten(n)? {
            self.check_untyped_params()?;
            self.planned_in_analysis += 1;
            return Ok(self.analyzed(plan, cols, Step::Planned, None, 0));
        }
        self.note_command(n);
        let start = self.planned_in_analysis;
        let select = matches!(ast::inner(n), Some(pg_query::NodeEnum::SelectStmt(_)));
        // (A plain SELECT's own level is planned by `Analyzed::plan`: one with a WITH plans
        // its body under its CTEs' estimates, a set operation its arms, as they are bound.)
        let saved_top = (self.defer_top.take(), self.top_step.take());
        let saved_site = std::mem::take(&mut self.where_site);
        if let Some(pg_query::NodeEnum::SelectStmt(s)) = ast::inner(n)
            && !self.deparse
            && s.with_clause.is_none()
            && s.values_lists.is_empty()
            && s.larg.is_none()
        {
            self.defer_top = Some((self.levels.len(), self.planned_in_analysis));
        }
        let r = match ast::inner(n) {
            Some(pg_query::NodeEnum::SelectStmt(s)) => self.bind_select_stmt(s),
            Some(pg_query::NodeEnum::InsertStmt(s)) => self.bind_insert(s),
            Some(pg_query::NodeEnum::UpdateStmt(s)) => self.bind_update(s),
            Some(pg_query::NodeEnum::DeleteStmt(s)) => self.bind_delete(s),
            Some(pg_query::NodeEnum::MergeStmt(s)) => self.bind_merge(s),
            _ => Err(crate::error::internal("not a query statement")),
        };
        let top = std::mem::replace(&mut self.top_step, saved_top.1);
        self.defer_top = saved_top.0;
        let site = std::mem::replace(&mut self.where_site, saved_site);
        let (plan, cols) = r?;
        // Access paths of a data-modifying statement's scans (SELECTs plan their own),
        // planned by `Analyzed::plan`; an error PostgreSQL's parse analysis raises, the
        // untyped parameter's, comes after its planning's.
        if !self.deparse && !select {
            let untyped = self.check_untyped_params().err();
            return Ok(self.analyzed(plan, cols, Step::Dml, untyped, start));
        }
        self.check_untyped_params()?;
        let step = match top {
            Some(t) => Step::Select(t),
            None => Step::Planned,
        };
        let site = matches!(step, Step::Select(_)).then(|| site.finish(&plan)).flatten();
        let mut a = self.analyzed(plan, cols, step, None, start);
        a.site = site;
        Ok(a)
    }

    /// The statement analyzed, `start` the planner calls made before its analysis began.
    fn analyzed(&self, plan: Plan, cols: Vec<OutCol>, step: Step, untyped: Option<crate::error::Error>, start: usize) -> Analyzed {
        let params = self
            .params
            .iter()
            .map(|t| {
                if matches!(t, DataType::Unknown) {
                    DataType::Text
                } else {
                    t.clone()
                }
            })
            .collect();
        Analyzed {
            plan,
            cols: cols.into(),
            params,
            perms: self.perms.clone(),
            expanded: self.expanded,
            hidden_rtes: self.hidden_rtes,
            param_domains: self.param_domains.clone(),
            cat: self.cat.clone(),
            step,
            check_keys: !self.unplanned && !self.nothing_runs,
            check_folds: !self.deparse && !self.unplanned && !self.nothing_runs,
            untyped,
            plan_err: None,
            fold_err: Vec::new(),
            rls: Default::default(),
            replannable: self.planned_in_analysis == start,
            site: None,
            procs: self.procs.clone(),
            as_planned: self.as_planned,
        }
    }

    /// A binder that runs nothing has the planner run nothing for it either, nor a partition's key be compared by a user's
    /// function: held while it binds a statement or a query in one, whatever that asks on the way. That is one whose query is only
    /// analyzed (`unplanned`), printed (`deparse`) or looked through for what it names (`deps`, `refs`), too.
    pub(super) fn looking(&self) -> Option<crate::scoped::CellGuard<bool>> {
        let runs = !(self.unplanned || self.nothing_runs || self.deparse || self.deps.is_some() || self.refs.is_some());
        (!runs).then(|| crate::scoped::set(&ONLY_LOOKING, true, "binder::ONLY_LOOKING"))
    }

    /// The path names in what is being bound are looked up through.
    pub(crate) fn names_path(&self) -> &crate::catalog::names::SearchPath {
        if self.bound_before { &self.bound_names().path } else { self.path.as_ref().unwrap_or(&self.ctx.search_path) }
    }

    /// The path a relation is looked up through.
    pub(crate) fn relation_path(&self, rv: &pb::RangeVar) -> crate::catalog::names::SearchPath {
        if rv.catalogname == ast::BOUND_RELATION { self.names_path().as_bound() } else { self.names_path().clone() }
    }

    /// The names a reg* literal in it is read with.
    fn literal_fmt(&self) -> &crate::types::text::FormatCtx {
        match &self.read_as {
            _ if self.bound_before => &self.bound_names().fmt,
            Some(f) => f,
            None => self.ctx.fmt(),
        }
    }

    /// The statement's literals are read with the clock and the settings `then`, which it was analyzed with first (None: with these):
    /// PostgreSQL has their values since. The names in them are looked up now.
    pub(crate) fn read_literals_as(&mut self, then: Option<&crate::types::text::FormatCtx>) {
        self.read_as = then.map(|f| Box::new(crate::types::text::FormatCtx { names: self.ctx.fmt().names.clone(), ..f.clone() }));
    }

    fn bound_names(&self) -> &BoundNames {
        self.bound_names.get_or_init(|| {
            let mut fmt = self.ctx.fmt().clone();
            if let Some(n) = fmt.names.as_ref().and_then(|n| n.as_bound()) {
                fmt.names = Some(n);
            }
            Box::new(BoundNames { path: self.path.as_ref().unwrap_or(&self.ctx.search_path).as_bound(), fmt })
        })
    }

    /// Bind a definition the engine stored: a view's query, a default, a check, a policy, an index's
    /// expression, a BEGIN ATOMIC body. Whoever wrote it had the rights on the schemas it names, and nobody
    /// is asked again (PostgreSQL stored its parse tree). The text of a
    /// function it runs is read as the session's role asks again (`bind_user_body`).
    pub(crate) fn as_bound<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.asking(false, f)
    }

    fn asking<T>(&mut self, ask: bool, f: impl FnOnce(&mut Self) -> T) -> T {
        let was = std::mem::replace(&mut self.bound_before, !ask);
        let r = f(self);
        self.bound_before = was;
        r
    }

    /// A binder of definitions the engine stored alone (`as_bound`).
    pub fn of_bound(ctx: &'b ExecCtx<'a>, params: Vec<DataType>) -> Self {
        let mut b = Binder::new(ctx, params);
        b.bound_before = true;
        b
    }

    /// The statement's names were looked up when it was prepared, and nothing changed since but the role:
    /// plancache keeps its parse tree, and the names aren't asked for again.
    pub fn names_known(&mut self) {
        self.bound_before = true;
    }

    /// Bind a scalar expression with no FROM (defaults, CALL arguments).
    pub fn bind_scalar(&mut self, n: &pb::Node, clause: Clause) -> Result<Expr> {
        // (Its sub-selects: a PL/pgSQL expression is bound by this, not as a statement.)
        self.names_sys(n, None);
        self.in_clause(clause, |b| b.bind_expr(n))
    }

    /// A table's virtual generated columns read as their expressions over its row (as the
    /// Postgres rewriter expands them), so a scan of a parent computes them its own way.
    /// (`sys`: where the system columns are in that row, else `tableoid` is `t`'s.)
    pub(crate) fn virtual_columns(&mut self, t: &Arc<Table>, rel: &mut ScopeRel, sys: Option<usize>) -> Result<()> {
        if self.deparse {
            return Ok(());
        }
        for (i, c) in t.columns.iter().enumerate() {
            if let (true, false, Some(d)) = (c.virtual_gen, c.dropped, &c.generated) {
                let place = match sys {
                    Some(sys) => place::Place::Virtual(t, &c.ty, &c.name, sys),
                    None => place::Place::Generated(t, &c.ty, &c.name),
                };
                let e = match self.bind_def_at(place, d) {
                    // (Whoever reads the column fails, not all who read the table: pg_dump stops at the first that does.)
                    Err(e) if decisions::is_unusable(&e) => {
                        let code = e.code;
                        crate::sql::expr::raising_as(e, code, c.ty.clone())
                    }
                    r => r?,
                };
                // The column reads with its own collation, whatever the expression derives.
                rel.cols[i].expr = match &c.collation {
                    Some(coll) if c.ty.collatable() => {
                        Expr::Collate(Box::new(e), coll.clone(), IMPLICIT_COLLATE)
                    }
                    _ => e,
                };
            }
        }
        Ok(())
    }

    /// Whether a virtual generated column of `t` reads `tableoid` while `t` has members, whose rows have their own:
    /// the scan has to carry it.
    pub(crate) fn virtual_reads_tableoid(&self, t: &Table) -> bool {
        (t.partkey.is_some() || !self.cat.children(t.oid).is_empty())
            && t.columns.iter().filter(|c| c.virtual_gen && !c.dropped).filter_map(|c| c.generated.as_ref()).any(|d| {
                d.look_expr().is_ok_and(|e| e.mentions_sys_column())
            })
    }

    /// Put what the statement being bound has in reach aside, to bind a text that isn't its own: a view's query, a
    /// policy, a rule, a function's body, a table's expression. In 18.6 those are trees or parsed for themselves,
    /// so no WITH item, parameter or transition table of whoever uses them can stand for a relation or a value they
    /// name. EVERY place that binds a stored text goes through here (`apart`).
    pub(crate) fn leave_statement(&mut self) -> Reach {
        Reach {
            ctes: std::mem::take(&mut self.ctes),
            future_ctes: std::mem::take(&mut self.future_ctes),
            fn_levels: std::mem::take(&mut self.fn_levels),
            transitions: std::mem::take(&mut self.transitions),
            // (What prints a definition says it once, of all of it.)
            want_sys: if self.deparse { self.want_sys } else { std::mem::take(&mut self.want_sys) },
        }
    }

    /// `n` is of the text being bound (`text_len` long, if stored): the scans of what it reads carry the system columns
    /// if it names one.
    pub(crate) fn names_sys(&mut self, n: &pb::Node, text_len: Option<usize>) {
        self.want_sys = self.want_sys || mentions_sys_column(n, text_len);
    }

    pub(crate) fn back_in_statement(&mut self, r: Reach) {
        (self.ctes, self.future_ctes, self.fn_levels, self.transitions) = (r.ctes, r.future_ctes, r.fn_levels, r.transitions);
        self.want_sys = r.want_sys;
    }

    /// Bind an expression of a stored text with `f`, over nothing but `scope`: `leave_statement`, and no name goes on to
    /// the levels around it. (A PL/pgSQL variable named like a column would win over it, or make it ambiguous.)
    pub(crate) fn apart<T>(&mut self, scope: Scope, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let reach = self.leave_statement();
        let l = self.level();
        let own = (
            std::mem::replace(&mut l.scope, scope),
            std::mem::replace(&mut l.barrier, true),
            l.var_conflict.take(),
            std::mem::take(&mut l.pl_vars),
            l.fn_args.take(),
            std::mem::take(&mut l.fn_quals),
            std::mem::take(&mut l.fn_aliases),
        );
        let r = f(self);
        let l = self.level();
        (l.scope, l.barrier, l.var_conflict, l.pl_vars, l.fn_args, l.fn_quals, l.fn_aliases) = own;
        self.back_in_statement(reach);
        r
    }

    /// As a statement of the trigger function being run: with its transition tables.
    pub(crate) fn of_trigger(mut self) -> Self {
        self.transitions = Transitions::Seen;
        self
    }

    /// For the query of a command that runs in a function: with the function's variables (`ExecCtx::caller_vars`).
    pub(crate) fn of_caller(mut self) -> Self {
        let Some(v) = self.ctx.caller_vars.clone() else { return self };
        let lvl = &mut self.levels[0];
        lvl.fn_args = Some(v.args.clone());
        lvl.params = v.values.clone();
        lvl.inline_args = true;
        lvl.param_colls = v.param_colls.clone();
        lvl.pl_vars = v.pl_vars.clone();
        lvl.fn_name = v.fn_name.clone();
        lvl.fn_quals = v.quals.clone();
        lvl.fn_aliases = v.aliases.clone();
        lvl.var_conflict = v.conflict;
        lvl.barrier = true;
        self.fn_levels.push(0);
        self
    }

    /// The transition table `rv` names, where one is in reach.
    pub(crate) fn transition_table(&self, rv: &pb::RangeVar) -> Result<Option<std::rc::Rc<crate::exec::Enr>>> {
        if self.transitions == Transitions::Unseen || !rv.schemaname.is_empty() {
            return Ok(None);
        }
        let found = self.ctx.enrs.borrow().iter().rev().find(|e| e.name == rv.relname).cloned();
        if found.is_some() && self.transitions == Transitions::Analyzed {
            return Err(crate::error::internal(format!("executor could not find named tuplestore \"{}\"", rv.relname)));
        }
        Ok(found)
    }

    /// Bind an expression over a table's row (CHECK constraints, index expressions,
    /// generated columns).
    pub fn bind_over_table(
        &mut self,
        t: &Arc<Table>,
        n: &pb::Node,
        clause: Clause,
    ) -> Result<Expr> {
        let mut rel = table_rel(t, &t.name, Some(self.cat.schema_name(t.schema).to_string()));
        // A policy may read the row's system columns (`USING (ctid IN ...)`); deparsed, a
        // generation expression's `tableoid` is the column, not the table's oid.
        if clause == Clause::Policy || self.deparse {
            rel.sys_col = Some(t.columns.len());
        }
        self.apart(Scope { rels: vec![rel] }, |b| {
            // (A policy's sub-selects, whatever `clause` it is read as.)
            b.names_sys(n, None);
            b.in_clause(clause, |b| b.bind_expr(n))
        })
    }

    /// `bind_over_table` in the binder's own mode.
    pub(crate) fn bind_here_over(&mut self, t: &Arc<Table>, n: &pb::Node, clause: Clause) -> Result<Expr> {
        let sys = (clause == Clause::Policy || self.deparse).then_some(t.columns.len());
        self.bind_here_over_row(t, n, clause, sys)
    }

    /// `bind_here_over`, the row's system columns at `sys` (None: `tableoid` is `t`'s own).
    pub(crate) fn bind_here_over_row(&mut self, t: &Arc<Table>, n: &pb::Node, clause: Clause, sys: Option<usize>) -> Result<Expr> {
        let mut rel = table_rel(t, &t.name, Some(self.cat.schema_name(t.schema).to_string()));
        self.own_columns(t, &mut rel)?;
        rel.sys_col = sys;
        self.apart(Scope { rels: vec![rel] }, |b| {
            // (A policy's sub-selects, whatever `clause` it is read as.)
            b.names_sys(n, None);
            b.in_clause(clause, |b| b.bind_expr(n))
        })
    }

    /// The columns of the table a definition is of that its names reach: those there were.
    pub(crate) fn own_columns(&mut self, t: &Arc<Table>, rel: &mut ScopeRel) -> Result<()> {
        use decisions::{Answer, Ask, Mode};
        rel.own = true;
        match &self.mode {
            Mode::Free => Ok(()),
            Mode::Record(_) => {
                let cols = t.live_columns().map(|(_, c)| c.name.clone()).collect();
                self.write_down(Ask::Own, Answer::Columns(cols))
            }
            Mode::Stored(d) => {
                let Answer::Columns(known) = d.answer(&Ask::Own)? else {
                    return Err(crate::error::internal("a stored definition doesn't know its table's columns"));
                };
                // (One it remembers that the table hasn't would be left out of `t.*` without a word: a policy would show what
                // it hides. Every rename and drop is told to it, `Ddl::own_columns_now`.)
                let gone = known.iter().filter(|k| !rel.cols.iter().any(|c| !c.hidden && c.name == **k)).count();
                if gone > t.columns.iter().filter(|c| c.dropped).count() {
                    return Err(crate::error::internal(format!("a stored definition remembers columns \"{}\" hasn't", t.name)));
                }
                for c in rel.cols.iter_mut().filter(|c| !c.hidden && c.attnum > 0 && !known.contains(&c.name)) {
                    c.name.insert(0, LATER);
                }
                Ok(())
            }
        }
    }

    /// `bind_over_table` of an index's or a partition's key, and the collation it derives.
    pub fn bind_key(&mut self, t: &Arc<Table>, n: &pb::Node, clause: Clause) -> Result<(Expr, KeyCollation)> {
        let rel = table_rel(t, &t.name, Some(self.cat.schema_name(t.schema).to_string()));
        self.bind_key_over(rel, n, clause)
    }

    /// `bind_key` over `rel`.
    pub(crate) fn bind_key_over(&mut self, rel: ScopeRel, n: &pb::Node, clause: Clause) -> Result<(Expr, KeyCollation)> {
        self.apart(Scope { rels: vec![rel] }, |b| {
            let e = b.in_clause(clause, |b| b.bind_expr(n))?;
            let coll = match b.collation_of(&e)? {
                _ if !e.ty().collatable() => KeyCollation::Default,
                Coll::None | Coll::Conflict(..) => KeyCollation::Conflict,
                Coll::Implicit(c) | Coll::Explicit(c, _) if c == "default" => KeyCollation::Default,
                Coll::Implicit(c) | Coll::Explicit(c, _) => KeyCollation::Of(c),
            };
            Ok((e, coll))
        })
    }

    // ── coercion ──

    /// The columns of composite type `r` the text being bound knows: in a stored definition those it had
    /// when that was made, and where each is now.
    pub(crate) fn known_fields(&mut self, r: &crate::types::RowType) -> Result<Vec<KnownField>> {
        use decisions::{Answer, Ask, Mode};
        let now = || r.fields.iter().enumerate().map(|(i, (name, ty))| KnownField { name: name.clone(), ty: ty.clone(), now: Some(i) }).collect();
        if r.oid < crate::catalog::FIRST_USER_OID || matches!(self.mode, Mode::Free) {
            return Ok(now());
        }
        let ask = Ask::Fields { ty: r.oid };
        let numbers = self.rowtype_attnums(r.oid).map(|x| x.1).unwrap_or_else(|| (1..=r.fields.len() as i16).collect());
        let Mode::Stored(d) = &self.mode else {
            let fields = r.fields.iter().zip(numbers).map(|((name, ty), n)| (name.clone(), ty.clone(), n)).collect();
            self.write_down(ask, Answer::Fields(fields))?;
            return Ok(now());
        };
        let Answer::Fields(was) = d.answer(&ask)? else {
            return Err(crate::error::internal("a stored definition doesn't know a type's columns"));
        };
        let at = |n: &i16| numbers.iter().position(|x| x == n).filter(|i| *i < r.fields.len());
        Ok(was.iter().map(|(name, ty, n)| KnownField { name: name.clone(), ty: ty.clone(), now: at(n) }).collect())
    }

    /// The column of composite type `r` that `name` is.
    pub(crate) fn field_at(&mut self, r: &crate::types::RowType, name: &str) -> Result<Option<usize>> {
        Ok(self.known_fields(r)?.iter().find(|f| f.name == name).and_then(|f| f.now))
    }

    /// Field `i`, of type `ty`, of `e`, when that is a ROW() of a stored definition some of whose columns have other types
    /// now (`stale_rows`): its item, while this one's type is what it was. (eval_const_expressions takes a FieldSelect of a
    /// RowExpr apart, `rowtype_field_matches`; what is left of the row fails as it is run.)
    pub(crate) fn stale_item(&self, e: &Expr, i: usize, ty: &DataType) -> Option<Expr> {
        let row = self.stale_rows.iter().rev().find(|r| r.raises.same_as(e))?;
        row.items.get(i).filter(|x| x.ty() == *ty).cloned()
    }

    /// All the items of such a ROW() `e`.
    pub(crate) fn stale_items(&self, e: &Expr) -> Option<Vec<Expr>> {
        self.stale_rows.iter().rev().find(|r| r.raises.same_as(e)).filter(|r| !r.items.is_empty()).map(|r| r.items.clone())
    }

    /// Nothing of the ROW() `e` is left but what `stale_item` gave.
    pub(crate) fn taken_apart(&mut self, e: &Expr) {
        if let Some(at) = self.stale_rows.iter().rposition(|r| r.raises.same_as(e)) {
            self.stale_rows.remove(at);
        }
    }

    /// `(e).*`: the columns of the composite value `e` the text knows, by their names in it.
    pub(crate) fn star_of(&mut self, e: Expr) -> Result<Vec<(String, Expr)>> {
        let DataType::Row(r) = e.ty() else {
            return Err(Error::new(code::WRONG_OBJECT_TYPE, format!("type {} is not composite", e.ty().display())));
        };
        let (mut out, mut whole) = (Vec::new(), false);
        for f in self.known_fields(&r)? {
            let Some(i) = f.now else { continue };
            self.note_field_select(&e, i);
            let x = match &e {
                Expr::Row(items, _) => items[i].clone(),
                _ => self.stale_item(&e, i, &r.fields[i].1).unwrap_or_else(|| {
                    whole = true;
                    Expr::Field(Box::new(e.clone()), i, r.fields[i].1.clone())
                }),
            };
            out.push((f.name, x));
        }
        if !whole {
            self.taken_apart(&e);
        }
        Ok(out)
    }

    /// `known_fields` for a ROW() coerced to `r`, and ExecInitExprRec's error when they have other types
    /// now.
    fn fields_then(&mut self, r: &crate::types::RowType) -> Result<(Vec<KnownField>, Option<Error>)> {
        let mut then = self.known_fields(r)?;
        let mut stale = None;
        for f in &mut then {
            let Some(now) = f.now.map(|i| &r.fields[i].1) else { continue };
            if f.ty.oid() != 0 && now.oid() != 0 && f.ty.oid() != now.oid() {
                stale.get_or_insert_with(|| {
                    Error::new(
                        code::DATATYPE_MISMATCH,
                        format!("ROW() column has type {} instead of type {}", f.ty.without_typmod().display(), now.without_typmod().display()),
                    )
                });
            }
            // (One that is a composite itself is as it is now.)
            if matches!(f.ty, DataType::Row(_)) {
                f.ty = now.clone();
            }
        }
        Ok((then, stale))
    }

    /// A literal of type `to` read as it was when the stored definition it is in was made: its composites
    /// by their columns then, and what a setting, the clock or the catalog says in it as it said then
    /// (`Literals`). PostgreSQL stores the value.
    fn read_literal(&mut self, s: &str, to: &DataType, explicit: bool) -> Result<Value> {
        use decisions::{Literals, Mode};
        let known = match &self.mode {
            _ if !Literals::matter_in(to) => return parse_value_ex(s, to, self.literal_fmt(), explicit),
            // (Of an older build's definition too: a date that its owner's settings can't read is read by `Literals`.)
            Mode::Free if !crate::catalog::old_defs::reading() => return parse_value_ex(s, to, self.literal_fmt(), explicit),
            Mode::Free | Mode::Record(_) => None,
            Mode::Stored(d) => Some(d.clone()),
        };
        let (then, was) = self.literal_type(to)?;
        let literals = Arc::new(Literals::new(self.cat.clone(), known));
        let fmt = FormatCtx { literals: Some(literals.clone()), settings: 0, ..self.literal_fmt().clone() };
        let v = parse_value_ex(s, &then, &fmt, explicit)?;
        for (ask, answer) in literals.noted() {
            self.write_down(ask, answer)?;
        }
        Ok(was.carry(v))
    }

    /// Type `t` with the columns its composites had then, and how a value of it becomes one of `t`.
    fn literal_type(&mut self, t: &DataType) -> Result<(DataType, WasOf)> {
        Ok(match t {
            DataType::Array(e) => {
                let (then, was) = self.literal_type(e)?;
                (DataType::array_of(then), WasOf::Array(Box::new(was)))
            }
            DataType::Row(r) if r.oid >= crate::catalog::FIRST_USER_OID => {
                let (mut fields, mut was) = (Vec::new(), Vec::new());
                for f in self.known_fields(r)? {
                    let ty = f.now.map_or(&f.ty, |i| &r.fields[i].1);
                    let (then, inner) = self.literal_type(ty)?;
                    fields.push((f.name, then));
                    was.push((f.now, inner));
                }
                let then = crate::types::RowType { fields, ..(**r).clone() };
                (DataType::Row(Arc::new(then)), WasOf::Row(r.fields.len(), was))
            }
            t => (t.clone(), WasOf::Same),
        })
    }

    /// coerce_record_to_complex: in a cast or an INSERT / UPDATE target as written, only a
    /// ROW() (or a whole-row reference) makes a record of another type a composite, whatever
    /// the record turns out to hold. (Routine results and PL/pgSQL values convert as their
    /// own code does.)
    pub(crate) fn record_to_composite(e: &Expr, to: &DataType) -> Result<()> {
        let from = e.ty();
        if matches!(to, DataType::Row(t) if t.oid != 0)
            && matches!(from, DataType::Record | DataType::Row(_))
            && from.row_oid().is_none()
            && !matches!(e, Expr::Row(..))
        {
            return Err(Error::new(
                code::CANNOT_COERCE,
                format!("cannot cast type record to {}", to.display()),
            ));
        }
        Ok(())
    }

    /// Convert `e` to `to` if a cast is allowed in `cc`; `err` builds the error otherwise.
    pub fn coerce_with(
        &mut self,
        e: Expr,
        to: &DataType,
        cc: CastContext,
        err: &dyn Fn(&str) -> Error,
    ) -> Result<Expr> {
        // (A value made a composite whose fields are of domains owes them their checks:
        // `with_field_domains`. Nothing to do where no composite type has such a field, or
        // the value is of the type already.)
        if self.cat.no_field_domains() || !matches!(to, DataType::Row(_) | DataType::Array(_)) || e.ty() == *to {
            return self.coerce_unchecked(e, to, cc, err);
        }
        // (A ROW() is coerced field by field, each to its domain: nothing more to check. A
        // literal is read by the type's input function as the statement is analyzed: where
        // it is written, for the error's position.)
        let row = matches!(e, Expr::Row(..));
        let literal = match &e {
            Expr::Const(Value::Text(s), DataType::Unknown) => Some(self.lit_locs.get(&(s.as_ptr() as usize)).copied().unwrap_or(-1)),
            Expr::Const(_, DataType::Unknown) => Some(-1),
            _ => None,
        };
        let out = self.coerce_unchecked(e, to, cc, err)?;
        if row {
            return Ok(out);
        }
        self.with_field_domains(out, to, literal)
    }

    /// The type `tn` names (`resolve_type_name`), with its modifiers, and the domain; noted as what a stored
    /// definition refers to (`note_type_ref`). Every type a statement or an expression names is looked up here.
    pub(crate) fn named_type(&mut self, tn: &pb::TypeName) -> Result<(DataType, Option<u32>)> {
        let (ty, domain) = self.type_named(tn)?;
        if self.refs.is_some() {
            let named = match (&ty, domain) {
                // (`d[]` names the domain d: its array type has no name of its own here.)
                (_, Some(d)) => match self.cat.domain_type(d) {
                    Some((x, true)) if !tn.array_bounds.is_empty() => x.oid,
                    _ => d,
                },
                (DataType::Array(e), None) if !tn.array_bounds.is_empty() => {
                    crate::catalog::system::type_oid(&self.cat, e)
                }
                (t, None) => crate::catalog::system::type_oid(&self.cat, t),
            };
            self.note_type_ref(tn.location, named);
        }
        Ok((ty, domain))
    }

    fn type_named(&mut self, tn: &pb::TypeName) -> Result<(DataType, Option<u32>)> {
        use decisions::{Ask, Mode};
        let parts = ast::names(&tn.names);
        let [.., name] = parts.as_slice() else { return resolve_type_name(&self.cat, self.names_path(), tn) };
        let ask = || Ask::Type { schema: parts.len().checked_sub(2).map(|i| parts[i].clone()), name: name.clone() };
        if let Mode::Stored(d) = &self.mode {
            let base = types::type_answered(&self.cat, d.answer(&ask())?)?;
            return types::resolve_type_name_as(&self.cat, tn, base);
        }
        let found = resolve_type_name(&self.cat, self.names_path(), tn)?;
        if matches!(self.mode, Mode::Record(_)) {
            let base = type_from_names(&self.cat, self.names_path(), &parts, tn.location)?;
            let answer = types::type_answer(&self.cat, name, &base)?;
            self.write_down(ask(), answer)?;
        }
        Ok(found)
    }

    /// The statement being bound uses this object (`depend`).
    pub(crate) fn depend_on(&mut self, class: u32, oid: u32) {
        if let Some(deps) = &mut self.deps
            && !deps.contains(&(class, oid))
        {
            deps.push((class, oid));
        }
    }

    /// It uses this type, when a user made it, or the domain.
    pub(crate) fn depend_on_type(&mut self, ty: &DataType, domain: Option<u32>) {
        if self.deps.is_some()
            && let Some(oid) = crate::catalog::depend::user_type(&self.cat, ty, domain)
        {
            self.depend_on(crate::catalog::depend::TYPE, oid);
        }
    }

    /// The btree operator class a name in the text means.
    pub(crate) fn named_opclass(&mut self, names: &[String]) -> Result<Option<crate::catalog::userobj::ClassInfo>> {
        use decisions::{Answer, Ask, Mode, gone};
        let ask = || Ask::Opclass { schema: names.len().checked_sub(2).map(|i| names[i].clone()), name: names.last().cloned().unwrap_or_default() };
        if let Mode::Stored(d) = &self.mode {
            return match d.answer(&ask())? {
                Answer::Objects(v) if let [Some(oid)] = v[..] => self.cat.opclass_info(oid).map(Some).ok_or_else(|| gone("operator class", oid)),
                _ => Ok(None),
            };
        }
        let found = self.cat.find_opclass(403, names, self.names_path())?;
        self.write_down(ask(), found.as_ref().map_or(Answer::Nothing, |c| Answer::Objects(vec![Some(c.oid)])))?;
        Ok(found)
    }

    /// The collation a name in the text means.
    pub(crate) fn named_collation(&mut self, names: &[String]) -> Result<Option<crate::types::collation::CollationDef>> {
        use crate::types::collation::{def_by_oid, identity, resolve};
        use decisions::{Answer, Ask, Mode, gone};
        let ask = || Ask::Collation { schema: names.len().checked_sub(2).map(|i| names[i].clone()), name: names.last().cloned().unwrap_or_default() };
        if let Mode::Stored(d) = &self.mode {
            return match d.answer(&ask())? {
                Answer::User(oid) => def_by_oid(&self.cat, *oid).map(Some).ok_or_else(|| gone("collation", *oid)),
                Answer::Builtin(name, _) => Ok(crate::types::collation::def_by_name(&self.cat, name)),
                _ => Ok(None),
            };
        }
        let found = resolve(&self.cat, self.names_path(), names)?;
        if matches!(self.mode, Mode::Record(_)) {
            let answer = match &found {
                Some(d) if d.oid >= crate::catalog::FIRST_USER_OID => Answer::User(d.oid),
                Some(d) => Answer::Builtin(identity(d), vec![d.oid]),
                None => Answer::Nothing,
            };
            self.write_down(ask(), answer)?;
        }
        Ok(found)
    }

    /// The kind of objects a literal of type `ty` names (its element type's, for an array), by the
    /// type's oid.
    fn names_objects(ty: &DataType) -> Option<u32> {
        use DataType as T;
        let e = ty.elem().unwrap_or(ty);
        matches!(
            e,
            T::Regclass | T::Regtype | T::Regproc | T::Regprocedure | T::Regoper | T::Regoperator | T::Regnamespace | T::Regrole | T::Regconfig | T::Regdictionary | T::Regcollation
        )
        .then(|| ty.oid())
    }

    /// The value of a literal that names objects (`'t'::regclass`), in a stored definition.
    fn object_literal(&mut self, ty: &DataType, s: &str) -> Result<Option<Value>> {
        use decisions::{Answer, Ask, Mode};
        let (Mode::Stored(d), Some(class)) = (&self.mode, Self::names_objects(ty)) else { return Ok(None) };
        match d.answer(&Ask::Object { class, name: s.to_string() })? {
            Answer::Objects(v) => {
                if matches!(ty.elem().unwrap_or(ty), DataType::Regclass) {
                    v.iter().flatten().for_each(|o| crate::catalog::planepoch::note(*o));
                }
                Ok(Some(match ty.elem() {
                    None => v.first().copied().flatten().map_or(Value::Null, Value::Oid),
                    Some(e) => {
                        let items = v.iter().map(|o| o.map_or(Value::Null, Value::Oid)).collect();
                        Value::Array(Arc::new(crate::types::array::ArrayValue::from_vec(e.clone(), items)))
                    }
                }))
            }
            // (An array of a shape of its own: read as it is written.)
            _ => Ok(None),
        }
    }

    fn object_answer(&mut self, ty: &DataType, s: &str, v: &Value) -> Result<()> {
        use decisions::{Answer, Ask, Mode};
        let (Mode::Record(_), Some(class)) = (&self.mode, Self::names_objects(ty)) else { return Ok(()) };
        let oid = |v: &Value| if let Value::Oid(o) = v { Some(*o) } else { None };
        let answer = match v {
            // (Refused: `Decisions::storable`.)
            Value::Array(a) if a.dims.len() > 1 || a.dims.iter().any(|d| d.1 != 1) => Answer::Nothing,
            Value::Array(a) => Answer::Objects(a.items.iter().map(oid).collect()),
            v => Answer::Objects(vec![oid(v)]),
        };
        self.write_down(Ask::Object { class, name: s.to_string() }, answer)
    }

    /// The user's relation a name in the text means (None: a system one, `named_system`, or none).
    pub(crate) fn named_relation(&mut self, schema: Option<&str>, name: &str) -> Result<Option<crate::catalog::Relation>> {
        let path = self.names_path().clone();
        self.relation_named(schema, name, &path)
    }

    /// `named_relation` of a FROM item or a target.
    pub(crate) fn named_relation_of(&mut self, rv: &pb::RangeVar) -> Result<Option<crate::catalog::Relation>> {
        let path = self.relation_path(rv);
        let schema = (!rv.schemaname.is_empty()).then_some(rv.schemaname.as_str());
        self.relation_named(schema, &rv.relname, &path).map_err(|e| ast::with_pos(e, rv.location))
    }

    fn relation_named(&mut self, schema: Option<&str>, name: &str, path: &crate::catalog::names::SearchPath) -> Result<Option<crate::catalog::Relation>> {
        use decisions::{Answer, Ask, Mode};
        let ask = || Ask::Relation { schema: schema.map(str::to_string), name: name.to_string() };
        if let Mode::Stored(d) = &self.mode {
            let Answer::Relation(oid, _) = d.answer(&ask())? else { return Ok(None) };
            return self.cat.relation_by_oid(*oid).map(Some).ok_or_else(|| decisions::gone("relation", *oid));
        }
        let found = self.cat.find(schema, name, path)?;
        if matches!(self.mode, Mode::Record(_)) {
            let system = || crate::catalog::system::SysTable::lookup(schema, name, path);
            let answer = match &found {
                Some(r) => Answer::Relation(r.oid(), decisions::columns_of(r)),
                None => system().map_or(Answer::Nothing, |t| Answer::Builtin(name.to_string(), vec![t.oid()])),
            };
            self.write_down(ask(), answer)?;
        }
        Ok(found)
    }

    /// The system relation a name means that `named_relation` found no user's for.
    pub(crate) fn named_system(&self, schema: Option<&str>, name: &str) -> Result<Option<crate::catalog::system::SysTable>> {
        use crate::catalog::system::SysTable;
        use decisions::{Answer, Ask, Mode};
        let Mode::Stored(d) = &self.mode else {
            return Ok(SysTable::lookup(schema, name, self.names_path()));
        };
        match d.answer(&Ask::Relation { schema: schema.map(str::to_string), name: name.to_string() })? {
            Answer::Builtin(_, oid) => Ok(oid.first().and_then(|o| SysTable::by_oid(*o))),
            _ => Ok(None),
        }
    }

    /// The first relation of the level is a statement's target, bound as a FROM item: it is none
    /// (`decisions::whose`).
    pub(crate) fn first_is_target(&mut self) {
        if let Some(r) = self.level().scope.rels.first_mut() {
            r.src = None;
            r.cols.iter_mut().for_each(|c| c.src = Some(-1));
        }
    }

    /// Whether the definition being bound knows column `attnum` of relation `oid`: one made since is no part of it.
    pub(crate) fn knows_column(&self, oid: u32, attnum: i16) -> bool {
        match &self.mode {
            decisions::Mode::Stored(d) => d.decisions().is_none_or(|d| d.knows_column(oid, attnum)),
            _ => true,
        }
    }

    /// Whether names are yet to be told apart. In a stored definition a renamed relation may have the name that
    /// another goes by: which one each reference means is decided.
    fn names_open(&self) -> bool {
        !matches!(self.mode, decisions::Mode::Stored(_))
    }

    fn check_disjoint(&self, one: &Scope, other: &Scope) -> Result<()> {
        if self.names_open() { one.check_disjoint(other) } else { Ok(()) }
    }

    /// Put `rel`'s columns the stored definition being bound didn't know out of reach of its names
    /// (`ask`: how it knows the relation), also one it has a name for by now: the lists of column names that are written into
    /// a definition grow with the table (`ddl::stored`). They are there otherwise: in a join's list of column names.
    pub(crate) fn hide_later_columns(&self, ask: &decisions::Ask, rel: &mut ScopeRel) -> Result<()> {
        if let decisions::Mode::Stored(d) = &self.mode
            && let decisions::Answer::Relation(_, cols) = d.answer(ask)?
        {
            for c in rel.cols.iter_mut().filter(|c| !c.hidden && c.attnum > 0 && !cols.contains(&c.attnum)) {
                c.name.insert(0, LATER);
            }
        }
        Ok(())
    }

    /// Run `f`, which binds (part of) `d`: names mean what they meant when that was made.
    pub(crate) fn in_def<T>(&mut self, d: &crate::catalog::Def, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.with_mode(d.mode(), f).0
    }

    /// Bind a stored definition's statement: its names mean what they meant when it was made.
    pub(crate) fn bind_def(&mut self, d: &crate::catalog::Def) -> Result<BoundQuery> {
        let (node, mode) = d.look()?.apart();
        decisions::beside_the_search(self, d, |b| b.bind_statement(&node).map(|_| ()));
        self.with_mode(mode, |b| b.bind_statement(&node)).0
    }

    /// Run `f` with names found by `mode`, which ends with it: `f`'s result, and the mode as `f` left
    /// it (what `Mode::Record` wrote down).
    pub(crate) fn with_mode<T>(&mut self, mode: decisions::Mode, f: impl FnOnce(&mut Self) -> Result<T>) -> (Result<T>, decisions::Mode) {
        use crate::types::cast::{CastWorld, replace_world};
        /// Puts the casts' world back, also when `f` panics.
        struct Back(CastWorld);
        impl Drop for Back {
            fn drop(&mut self) {
                replace_world(std::mem::take(&mut self.0));
            }
        }
        let world = match &mode {
            decisions::Mode::Free => CastWorld::Catalog,
            decisions::Mode::Record(_) => CastWorld::Noting(Vec::new()),
            decisions::Mode::Stored(d) => CastWorld::Frozen(d.casts().to_vec()),
        };
        let back = Back(replace_world(world));
        let stored = matches!(mode, decisions::Mode::Stored(_));
        let sealed = crate::catalog::seal::seal(stored);
        let _shown = matches!(mode, decisions::Mode::Free).then(crate::catalog::seal::hide_nothing);
        let following = self.following;
        self.following |= mode.renames();
        let outer = std::mem::replace(&mut self.mode, mode);
        // (Whoever made it had the rights on the schemas it names, and nobody is asked again.)
        let bound_before = self.bound_before;
        self.bound_before |= stored;
        // (Nor are its literals the statement's: a function's body is parsed by each planning.)
        let read_as = self.read_as.take();
        let text_at = std::mem::take(&mut self.text_at);
        // (A stored definition has no part in the statement that uses it, whoever binds it.)
        let reach = stored.then(|| self.leave_statement());
        let text = self.enter_text();
        let mut r = f(self);
        self.leave_text(text);
        if let Some(reach) = reach {
            self.back_in_statement(reach);
        }
        let mut mode = std::mem::replace(&mut self.mode, outer);
        self.bound_before = bound_before;
        self.read_as = read_as;
        self.following = following;
        self.text_at = text_at;
        drop(sealed);
        if stored && let Some(m) = crate::catalog::seal::take_broken() {
            r = Err(decisions::missed(m));
        }
        if let (decisions::Mode::Record(d), CastWorld::Noting(noted)) = (&mut mode, replace_world(CastWorld::Catalog)) {
            for c in noted {
                if !d.casts.contains(&c) {
                    d.casts.push(c);
                }
            }
        }
        drop(back);
        (r, mode)
    }

    /// `coerce_with` but for a composite's fields' domain checks.
    fn coerce_unchecked(
        &mut self,
        e: Expr,
        to: &DataType,
        cc: CastContext,
        err: &dyn Fn(&str) -> Error,
    ) -> Result<Expr> {
        // An explicit cast of an already typed expression to unknown needs a
        // conversion, unlike an unknown literal or an unspecified parameter.
        if matches!(to, DataType::Unknown) && cc == CastContext::Explicit && e.ty() != DataType::Unknown {
            let from = e.ty();
            if cast_context(&from, to).is_none() {
                return Err(err(&self.type_shown(&e)));
            }
            return Ok(Expr::Cast(Box::new(e), from, DataType::Unknown, true));
        }
        if matches!(to, DataType::Any | DataType::Unknown) || to.is_polymorphic() {
            if let (DataType::Any, Expr::Param(i, DataType::Unknown)) = (to, &e) {
                self.leave_untyped(*i);
            }
            return Ok(e);
        }
        let from = e.ty();
        if let Some(deps) = &mut self.deps
            && from != *to
        {
            let oid = crate::catalog::system::type_oid(&self.cat, to);
            if self.cat.user_type_name(oid).is_some() && !deps.contains(&(1247, oid)) {
                deps.push((1247, oid));
            }
        }
        // A reg* constant (a literal: what else is cast at run time) depends on the object it
        // names (find_expr_references).
        if self.deps.is_some()
            && matches!(from, DataType::Unknown)
            && let Expr::Const(v, _) = &e
            && !v.is_null()
            && let Some(class) = reg_class_of(to)
            && let named = v.as_str().map(str::to_string)
            && let Ok(Value::Oid(oid)) = match named.map(|s| self.object_literal(to, &s)).transpose()?.flatten() {
                Some(known) => Ok(known),
                None => cast_value(v.clone(), &from, to, self.literal_fmt(), true),
            }
            && if class == crate::catalog::depend::TYPE {
                self.cat.user_type_name(oid).is_some()
            } else {
                self.cat.class_of(oid) == Some(class)
            }
            && let Some(deps) = &mut self.deps
            && !deps.contains(&(class, oid))
        {
            deps.push((class, oid));
        }
        // Like coerce_to_target_type: the coercion goes under the COLLATE, which stays only on
        // a collatable result.
        if let Expr::Collate(..) = e
            && from != *to
        {
            let (mut inner, mut top) = (e, None);
            while let Expr::Collate(i, c, l) = inner {
                top.get_or_insert((c, l));
                inner = *i;
            }
            let r = self.coerce_with(inner, to, cc, err)?;
            return Ok(match top {
                Some((c, l)) if to.collatable() => Expr::Collate(Box::new(r), c, l),
                _ => r,
            });
        }
        match e {
            Expr::Param(i, DataType::Unknown) => {
                let base = to.without_typmod();
                if let Some(p) = self.params.get_mut(i) {
                    // For example, SELECT $1, $1::int resolves the first target to
                    // text only after the second target has fixed $1 as integer.
                    if !matches!(p, DataType::Unknown) && p.oid() != base.oid() {
                        return Err(ast::with_pos(
                            Error::new(
                                code::AMBIGUOUS_PARAMETER,
                                format!("inconsistent types deduced for parameter ${}", i + 1),
                            )
                            .detail(format!("{} versus {}", p.display(), base.display())),
                            self.unknown_params.get(i).and_then(|u| u.location).unwrap_or(-1),
                        ));
                    }
                    *p = base.clone();
                }
                let p = Expr::Param(i, base.clone());
                return if to.typmod() >= 0 {
                    Ok(Expr::Cast(
                        Box::new(p),
                        base,
                        to.clone(),
                        cc == CastContext::Explicit,
                    ))
                } else {
                    Ok(p)
                };
            }
            Expr::Const(v, DataType::Unknown) => {
                let v = match v {
                    Value::Null => Value::Null,
                    Value::Text(s) => {
                        // Like Postgres: input without the typmod (errors point at the
                        // literal), then a separate length coercion (errors don't).
                        let loc = self
                            .lit_locs
                            .get(&(s.as_ptr() as usize))
                            .copied()
                            .unwrap_or(-1);
                        let explicit = cc == CastContext::Explicit;
                        let base = match to {
                            // (An array's element modifier is a length coercion too.)
                            DataType::Array(e)
                                if e.typmod() >= 0 && !matches!(**e, DataType::Interval(_)) =>
                            {
                                DataType::array_of(e.without_typmod())
                            }
                            _ if to.typmod() < 0 || matches!(to, DataType::Interval(_)) => {
                                to.clone()
                            }
                            _ => to.without_typmod(),
                        };
                        // (In a stored text, a built-in object's bare name is that object.)
                        let builtin = match &base {
                            _ if !self.stored_call => None,
                            DataType::Regclass
                            | DataType::Regproc
                            | DataType::Regprocedure
                            | DataType::Regoper
                            | DataType::Regoperator
                            | DataType::Regconfig
                            | DataType::Regdictionary => pin::builtin_reg(&base.display(), &s),
                            _ => None,
                        };
                        let v = match self.object_literal(&base, &s)? {
                            Some(v) => v,
                            None => {
                                let v = self
                                    .read_literal(builtin.as_deref().unwrap_or(&s), &base, explicit)
                                    .map_err(|e| ast::with_pos(e, loc))?;
                                self.object_answer(&base, &s, &v)?;
                                v
                            }
                        };
                        // A range over a domain: its bounds went through the domain's input.
                        if let (DataType::Range(rt), Value::Range(r)) = (&base, &v)
                            && let Some(d) = rt.subtype_domain
                            && let Some(dc) = self.domain_coerce(d)?
                        {
                            for b in [&r.lower, &r.upper].into_iter().flatten() {
                                self.check_literal(&dc, b).map_err(|e| ast::with_pos(e, loc))?;
                            }
                        }
                        // A reg* literal of a stored definition names its object by oid.
                        if let Value::Oid(o) = &v
                            && loc >= 0
                            && let Some(class) = match base {
                                DataType::Regclass => Some(crate::catalog::depend::REL),
                                DataType::Regproc | DataType::Regprocedure => {
                                    Some(crate::catalog::depend::PROC)
                                }
                                DataType::Regtype => Some(crate::catalog::depend::TYPE),
                                DataType::Regconfig => Some(crate::catalog::depend::TSCONFIG),
                                DataType::Regdictionary => Some(crate::catalog::depend::TSDICT),
                                _ => None,
                            }
                            && let Some(log) = self.ref_log()
                        {
                            log.literals.push(refs::LitRef { loc, class, oid: *o, value: s.to_string() });
                        }
                        // The input function's NOTICEs point at the literal too.
                        for n in crate::types::tsearch::take_notices() {
                            self.ctx.notice(ast::with_pos(n, loc));
                        }
                        // (A base type's typmod isn't part of its equality.)
                        if base != *to || base.catalog_typmod() != to.catalog_typmod() {
                            return self.fold_cast(
                                Expr::Const(v, base.clone()),
                                base,
                                to.clone(),
                                explicit,
                            );
                        }
                        v
                    }
                    v => v,
                };
                return Ok(Expr::Const(v, to.clone()));
            }
            _ => {}
        }
        // A domain value passed as its base type: Postgres relabels it, and deparsing shows that.
        if self.deparse
            && from.same_base(to)
            && !matches!(e, Expr::Relabel(..))
            && self.domain_of(&e).is_some()
        {
            return Ok(Expr::Relabel(Box::new(e), to.clone()));
        }
        if from.same_base(to)
            && !matches!((&from, to), (DataType::Row(_), _) | (DataType::Record, _))
        {
            // (An array's length coercion is its elements': array_coerce over the element
            // type's.)
            fn scalar(t: &DataType) -> &DataType {
                match t {
                    DataType::Array(e) => scalar(e),
                    t => t,
                }
            }
            let (sf, st) = (scalar(&from), scalar(to));
            // (A char(n) constant passed as an unmodified bpchar, an operator's argument,
            // keeps its type, as coerce_type leaves a value of the target type: EXPLAIN shows
            // `'AB   '::character(5)`.)
            let kept_const = matches!(e, Expr::Const(..))
                && cc != CastContext::Explicit
                && matches!((sf, st), (DataType::Bpchar(n), DataType::Bpchar(-1)) if *n >= 0);
            if st.typmod() >= 0 && sf.typmod() != st.typmod()
                || matches!(st, DataType::Bpchar(_)) && sf.typmod() != st.typmod() && !kept_const
            {
                return self.fold_cast(e, from, to.clone(), cc == CastContext::Explicit);
            }
            // An explicit cast dropping the typmod (`numeric(18,3)::numeric`) still marks the
            // new typmod (coerce_type_typmod's RelabelType).
            if cc == CastContext::Explicit
                && from.typmod() >= 0
                && to.typmod() < 0
                && !matches!(e, Expr::Const(..))
            {
                return self.fold_cast(e, from, to.clone(), true);
            }
            return Ok(e);
        }
        if let (DataType::Enum(a, ..), DataType::Enum(b, ..)) = (&from, to)
            && a == b
        {
            return Ok(e);
        }
        if matches!(from, DataType::Unknown) {
            // A cast to unknown uses I/O conversion. Its result can be assigned
            // to a string, but implicit coercion of a SELECT target fails.
            if matches!(e, Expr::Cast(_, _, DataType::Unknown, _))
                && (cc == CastContext::Implicit || !to.is_string())
            {
                return Err(crate::error::internal(format!(
                    "failed to find conversion function from unknown to {}", to.display()
                )));
            }
            // An unknown-typed non-constant (e.g. an untyped subquery column): text input.
            return self.fold_cast(e, DataType::Text, to.clone(), cc == CastContext::Explicit);
        }
        if matches!(to, DataType::Record) && matches!(from, DataType::Row(_) | DataType::Record) {
            return Ok(e);
        }
        if let (DataType::Row(ff), DataType::Row(tf)) = (&from, to) {
            // (One type, though a rename may show in one of the two only.)
            let renamed = ff.oid == tf.oid && ff.fields.len() == tf.fields.len() && ff.fields.iter().zip(&tf.fields).all(|(a, b)| a.1 == b.1);
            if ff == tf || tf.oid == 0 || renamed {
                return Ok(e);
            }
            // A table's row as an ancestor's (ConvertRowtypeExpr): its fields by name. A
            // whole-row reference keeps the conversion (shown `(c.*)::parent`).
            if ff.oid != 0
                && ff.oid != tf.oid
                && tf.fields.iter().all(|(n, _)| ff.fields.iter().any(|(m, _)| m == n))
                && crate::sql::func::can_coerce(&from, to)
            {
                return Ok(match e {
                    e if is_whole_row(&e) => Expr::Cast(
                        Box::new(e),
                        from.clone(),
                        to.clone(),
                        cc == CastContext::Explicit,
                    ),
                    Expr::Row(items, _) if items.len() == ff.fields.len() => {
                        let mut out = Vec::with_capacity(tf.fields.len());
                        for (name, _) in &tf.fields {
                            let i = ff.fields.iter().position(|(m, _)| m == name).unwrap_or(0);
                            out.push(items[i].clone());
                        }
                        Expr::Row(out, to.clone())
                    }
                    // A constant converts now.
                    Expr::Const(v, _) if !self.deparse => {
                        let v = cast_value(v, &from, to, self.ctx.fmt(), true)?;
                        Expr::Const(v, to.clone())
                    }
                    // Successive conversions are one (the planner removes the redundant
                    // ConvertRowtypeExprs).
                    Expr::Cast(inner, f0, DataType::Row(mid), x)
                        if mid.oid != 0
                            && matches!(&f0, DataType::Row(r0) if r0.oid != 0)
                            && !self.deparse =>
                    {
                        Expr::Cast(inner, f0, to.clone(), x || cc == CastContext::Explicit)
                    }
                    e => Expr::Cast(
                        Box::new(e),
                        from.clone(),
                        to.clone(),
                        cc == CastContext::Explicit,
                    ),
                });
            }
            // ROW(...) to a named composite: field by field.
            if let Expr::Row(items, _) = e {
                self.fields_typed(&items);
                let columns = tf;
                let (tf, stale) = self.fields_then(tf)?;
                let cannot = |more: &str| {
                    Error::new(
                        code::CANNOT_COERCE,
                        format!("cannot cast type record to {}", to.display()),
                    )
                    .detail(format!("Input has too {more} columns."))
                };
                let n = items.len();
                let mut items = items.into_iter();
                let mut out = Vec::with_capacity(tf.len());
                // (The fields of domains: each column is coerced to its field's type, a
                // domain's with its constraints, coerce_record_to_complex; shown as the
                // casts they are, `ROW((x)::d, ..)::t`.)
                let field_domains = match to {
                    DataType::Row(r) => self.cat.row_field_domains(r),
                    _ => None,
                };
                for (i, f) in tf.iter().enumerate() {
                    let ft = &f.ty;
                    let item = items.next().ok_or_else(|| cannot("few"))?;
                    // (A column that can't be coerced: coerce_record_to_complex's error.)
                    let from_col = item.ty();
                    let col_err = |_: &str| {
                        Error::new(code::CANNOT_COERCE, format!("cannot cast type record to {}", to.display())).detail(
                            format!("Cannot cast type {} to {} in column {}.", from_col.display(), ft.display(), i + 1),
                        )
                    };
                    let domain = field_domains.as_ref().and_then(|d| d.get(f.now?).copied().flatten());
                    // (A literal for a field of an array of a domain is read as that array
                    // type, its elements checked now: `literal_domain_check`.)
                    let lit = (domain.is_some() && matches!(item, Expr::Const(Value::Text(_), DataType::Unknown))).then(|| item.clone());
                    let x = self.coerce_with(item, ft, cc, &col_err)?;
                    out.push(match (domain, &lit) {
                        (Some(d), Some(l)) if self.cat.domain_type(d).is_some_and(|(_, array)| array) => {
                            self.literal_domain_check(l, x, Some(d))?
                        }
                        (Some(d), _) => self.domain_check(x, d)?,
                        (None, _) => x,
                    });
                }
                if n > tf.len() {
                    return Err(cannot("many"));
                }
                // (The item of a dropped column is one of the row's still.)
                let constant = out.iter().all(|x| matches!(x, Expr::Const(..)));
                // (ExecInitExprRec, get_rule_expr: a column added since is null, one dropped isn't read.)
                if tf.len() != columns.fields.len() || tf.iter().enumerate().any(|(i, f)| f.now != Some(i)) {
                    let null = |ty: &DataType| Expr::null(if self.deparse { DataType::Void } else { ty.clone() });
                    let mut now: Vec<Expr> = columns.fields.iter().map(|(_, ty)| null(ty)).collect();
                    for (f, e) in tf.iter().zip(out) {
                        if let Some(i) = f.now {
                            now[i] = e;
                        }
                    }
                    out = now;
                }
                // (The tree keeps the row, and prints it.)
                if let Some(e) = stale.filter(|_| !self.deparse) {
                    let raises = crate::sql::expr::raising(e.clone(), to.clone());
                    // (One of constants alone is computed before a field of it is read.)
                    if constant {
                        out.clear();
                    }
                    self.stale_rows.push(StaleRow { error: e, raises: raises.clone(), items: out });
                    return Ok(raises);
                }
                // Constants make a constant of the type (eval_const_expressions).
                if !self.deparse
                    && let Some(vals) = out
                        .iter()
                        .map(|x| match x {
                            Expr::Const(v, _) => Some(v.clone()),
                            _ => None,
                        })
                        .collect::<Option<Vec<Value>>>()
                {
                    return Ok(Expr::Const(
                        Value::Record(std::sync::Arc::new(vals)),
                        to.clone(),
                    ));
                }
                // Postgres's tree keeps an explicit cast of a ROW() (`ROW(...)::t`).
                if cc == CastContext::Explicit {
                    let anon = DataType::row(
                        out.iter()
                            .enumerate()
                            .map(|(i, e)| (format!("f{}", i + 1), e.ty()))
                            .collect(),
                    );
                    return Ok(Expr::Cast(
                        Box::new(Expr::Row(out, anon.clone())),
                        anon,
                        to.clone(),
                        true,
                    ));
                }
                return Ok(Expr::Row(out, to.clone()));
            }
            return Ok(Expr::Cast(
                Box::new(e),
                from,
                to.clone(),
                cc == CastContext::Explicit,
            ));
        }
        if matches!(from, DataType::Record) && matches!(to, DataType::Row(r) if r.oid != 0) {
            return Ok(Expr::Cast(
                Box::new(e),
                from,
                to.clone(),
                cc == CastContext::Explicit,
            ));
        }
        let (fo, toid) = (
            crate::catalog::system::type_oid(&self.cat, &from),
            crate::catalog::system::type_oid(&self.cat, to),
        );
        let ask = decisions::Ask::Cast { from: fo, to: toid, how: cc };
        if let decisions::Mode::Stored(d) = &self.mode {
            use decisions::Answer;
            let made = |method: char, func: u32| crate::catalog::userobj::Cast {
                source: fo,
                target: toid,
                func,
                method,
                context: 'e',
                oid: 0,
                incast: 0,
                outcast: 0,
            };
            let explicit = cc == CastContext::Explicit;
            return match d.answer(&ask)? {
                Answer::Conversion => self.fold_cast(e, from, to.clone(), explicit),
                Answer::Relabel => self.user_cast_expr(e, &from, to, &made('b', 0), explicit),
                Answer::InOut => self.user_cast_expr(e, &from, to, &made('i', 0), explicit),
                Answer::User(f) if !self.cat.functions.contains_key(f) => Err(decisions::gone("function", *f)),
                Answer::User(f) => self.user_cast_expr(e, &from, to, &made('f', *f), explicit),
                _ => Err(err(&self.type_shown(&e))),
            };
        }
        if matches!(self.mode, decisions::Mode::Record(_)) {
            use decisions::Answer;
            let answer = match self.cat.user_cast(fo, toid) {
                Some(c) => {
                    let least = match c.context {
                        'i' => CastContext::Implicit,
                        'a' => CastContext::Assignment,
                        _ => CastContext::Explicit,
                    };
                    match c.method {
                        _ if least > cc => Answer::Nothing,
                        'f' => Answer::User(c.func),
                        'b' => Answer::Relabel,
                        _ => Answer::InOut,
                    }
                }
                None if cast_context(&from, to).is_some_and(|c| c <= cc) => Answer::Conversion,
                None => Answer::Nothing,
            };
            self.write_down(ask, answer)?;
        }
        if let Some(c) = self.cat.user_cast(fo, toid).cloned() {
            let ctx = match c.context {
                'i' => CastContext::Implicit,
                'a' => CastContext::Assignment,
                _ => CastContext::Explicit,
            };
            if ctx > cc {
                return Err(err(&self.type_shown(&e)));
            }
            return self.user_cast_expr(e, &from, to, &c, cc == CastContext::Explicit);
        }
        match cast_context(&from, to) {
            Some(c) if c <= cc => self.fold_cast(e, from, to.clone(), cc == CastContext::Explicit),
            _ => Err(err(&self.type_shown(&e))),
        }
    }

    /// A conversion by a made cast: its function, the same bits (WITHOUT FUNCTION) or I/O.
    fn user_cast_expr(
        &mut self,
        e: Expr,
        from: &DataType,
        to: &DataType,
        c: &crate::catalog::userobj::Cast,
        explicit: bool,
    ) -> Result<Expr> {
        match c.method {
            'f' => {
                let Some(f) = self.cat.functions.get(&c.func).cloned() else {
                    return Err(crate::error::unsupported(format!(
                        "a cast by built-in function {}",
                        c.func
                    )));
                };
                let arg_ty = f.args.first().map(|a| a.1.clone()).unwrap_or(from.clone());
                let arg = if arg_ty.oid() == from.oid() {
                    e
                } else {
                    binary_coercion(e, &arg_ty)
                };
                let mut args = vec![arg];
                if f.args.len() > 1 {
                    args.push(Expr::Const(Value::Int4(to.typmod()), DataType::Int4));
                }
                if f.args.len() > 2 {
                    args.push(Expr::Const(Value::Bool(explicit), DataType::Bool));
                }
                let ret = f.ret.clone();
                // (A FuncExpr: what's collecting dependencies records the function.)
                if let Some(d) = self.deps.as_mut()
                    && !d.contains(&(crate::catalog::depend::PROC, f.oid))
                {
                    d.push((crate::catalog::depend::PROC, f.oid));
                }
                let call = self.user_call(f, args, -1)?;
                Ok(if ret.oid() == to.oid() {
                    call
                } else {
                    binary_coercion(call, to)
                })
            }
            'b' => Ok(binary_coercion_as(e, to, explicit, !self.deparse)),
            _ => self.fold_cast(e, from.clone(), to.clone(), explicit),
        }
    }

    /// Whether `Expr::Outer(up, ..)`, read `depth` levels in, is a parameter of the function whose body that level is.
    fn is_parameter(&self, up: usize, depth: usize) -> bool {
        depth.checked_sub(up).and_then(|l| self.levels.get(l)).is_some_and(|l| l.fn_args.is_some())
    }

    /// The (non-array) domain a value has: a domain-typed column, or a cast to a domain.
    fn domain_of(&self, e: &Expr) -> Option<u32> {
        let (level, col) = match e {
            Expr::CoerceToDomain(_, d) => return (!d.array && d.fields.is_empty()).then_some(d.oid),
            Expr::Col(i, _) => (self.levels.len().checked_sub(1)?, *i),
            Expr::Outer(up, ..) if self.is_parameter(*up, self.levels.len()) => return None,
            Expr::Outer(up, i, _) => (self.levels.len().checked_sub(1 + *up)?, *i),
            _ => return None,
        };
        // (A subquery's column, and a domain CHECK's VALUE, say it themselves. The column a JOIN .. USING merges is there
        // twice, once without.)
        let of = |c: &ScopeCol| match self.cat.tables.get(&c.table) {
            Some(t) => t.columns.get(usize::try_from(c.attnum).ok()?.checked_sub(1)?)?.domain,
            None => c.domain,
        };
        let rels = &self.levels.get(level)?.scope.rels;
        let d = rels.iter().flat_map(|r| &r.cols).filter(|c| matches!(c.expr, Expr::Col(j, _) if j == col)).find_map(of)?;
        self.cat
            .domain_type(d)
            .filter(|(_, array)| !array)
            .map(|_| d)
    }

    /// `e`'s type as an error names it (format_type_be of exprType): the domain it is declared
    /// as, without a typmod, qualified when the search path doesn't see it.
    pub(crate) fn type_shown(&self, e: &Expr) -> String {
        self.cat.format_type(&e.ty().without_typmod(), self.declared_domain(e), &self.ctx.search_path)
    }

    /// The error of a call no function takes, or several do, whose message lists `args`' types.
    pub(crate) fn call_error<'e>(&self, mut e: Error, args: impl IntoIterator<Item = &'e Expr>) -> Error {
        if matches!(e.code, code::UNDEFINED_FUNCTION | code::AMBIGUOUS_FUNCTION) {
            let (types, shown): (Vec<DataType>, Vec<String>) = args.into_iter().map(|a| (a.ty(), self.type_shown(a))).unzip();
            e.message = e.message.replacen(&format!("({})", crate::sql::func::type_list(&types)), &format!("({})", shown.join(", ")), 1);
        }
        e
    }

    /// An error whose message ends in the type of `x` (`could not identify an equality operator
    /// for type ..`).
    pub(crate) fn type_error(&self, mut e: Error, x: &Expr) -> Error {
        if let Some(m) = e.message.strip_suffix(&x.ty().display()).or_else(|| e.message.strip_suffix(&x.ty().without_typmod().display())) {
            e.message = format!("{m}{}", self.type_shown(x));
        }
        e
    }

    /// The domain or array-of-domain type an expression is declared as (`exprType` when
    /// that is one): a cast to it, a column declared as it (of a table, or of a subquery,
    /// view, CTE or function whose output keeps it), a function declared to return it, an
    /// element or slice of an array of it, or a COALESCE / CASE / GREATEST / LEAST whose
    /// inputs all have it (select_common_type keeps a type they share).
    pub(crate) fn declared_domain(&self, e: &Expr) -> Option<u32> {
        self.declared_domain_at(e, self.levels.len())
    }

    fn declared_domain_at(&self, e: &Expr, depth: usize) -> Option<u32> {
        let common = |items: &mut dyn Iterator<Item = &Expr>| -> Option<u32> {
            let mut out = None;
            for x in items {
                let d = self.declared_domain_at(x, depth)?;
                if out.is_some_and(|o| o != d) {
                    return None;
                }
                out = Some(d);
            }
            out
        };
        let (level, col) = match e {
            // (A composite's fields' checks: the value is what it was.)
            Expr::CoerceToDomain(x, d) if !d.fields.is_empty() => return self.declared_domain_at(x, depth),
            Expr::CoerceToDomain(_, d) => return Some(d.oid),
            // (exprType of a CollateExpr: its argument's.)
            Expr::Collate(x, ..) => return self.declared_domain_at(x, depth),
            // A parameter declared (by Parse) or cast to a domain.
            Expr::Param(i, _) => return self.param_domains.iter().find(|(j, _)| j == i).map(|(_, d)| *d),
            Expr::Col(i, _) => (depth.checked_sub(1)?, *i),
            Expr::Outer(1, i, _) if let Some((_, domain)) = self.levels.get(depth.checked_sub(1)?)?.pl_vars.get(*i) => {
                return *domain;
            }
            // A value of the enclosing level, read through this level's parameters (`lift`):
            // what it is declared as there. (Its number is the parameter's, not a column's:
            // read as one, an array of a domain compared with the enclosing query's own
            // column of it had no `=`, and a LATERAL subquery's output lost the domain.)
            Expr::Outer(1, i, _)
                if let Some(p) = depth
                    .checked_sub(1)
                    .and_then(|l| self.levels.get(l))
                    .filter(|l| l.fn_args.is_none())
                    .and_then(|l| l.params.get(*i)) =>
            {
                return self.declared_domain_at(p, depth - 1);
            }
            // (A function's parameter is what it is declared as, whatever column of the caller's stands at its number.)
            Expr::Outer(up, i, _) if self.is_parameter(*up, depth) => return self.levels.get(depth.checked_sub(*up)?)?.pl_vars.get(*i)?.1,
            Expr::Outer(up, i, _) => (depth.checked_sub(1 + *up)?, *i),
            Expr::Call(f, ..) if f.oid >= crate::catalog::FIRST_USER_OID => return self.user_fn_domain(f),
            Expr::Call(f, args, _)
                if matches!(f.ret, crate::sql::func::Ret::Poly | crate::sql::func::Ret::PolyArray) =>
            {
                return self.poly_result_domain(f, args, depth);
            }
            // A polymorphic aggregate (array_agg).
            Expr::Agg(i, _) => {
                let a = self.levels.get(depth.checked_sub(1)?)?.st.aggs.get(*i)?;
                if a.user.is_some() {
                    return None;
                }
                let sig = &a.def.sig;
                return match &sig.ret {
                    crate::sql::func::Ret::Poly | crate::sql::func::Ret::PolyArray => {
                        self.poly_result_domain(sig, &a.args, depth)
                    }
                    // anyarray in, anyarray out: the argument's (flattened) array type.
                    crate::sql::func::Ret::Fixed(DataType::AnyArray) => {
                        let d = self.declared_domain_at(a.args.first()?, depth)?;
                        match self.cat.domain_type(d)? {
                            (_, true) => Some(d),
                            (x, false) => self.cat.domain_array_base(x),
                        }
                    }
                    _ => None,
                };
            }
            // A field of a composite type: the domain the type declares it as (`(r).f`, and
            // each column of `(r).*`).
            Expr::Field(base, i, _) => {
                let DataType::Row(r) = base.ty() else { return None };
                return self.cat.row_field_domains(&r)?.get(*i).copied().flatten();
            }
            // A set-returning function in the select list: a user function's declared result,
            // a polymorphic built-in's as its arguments fix it (unnest() of an array of a
            // domain is the domain).
            Expr::Srf(i, _) => {
                let c = self.levels.get(depth.checked_sub(1)?)?.st.srfs.get(*i)?;
                if c.func.oid >= crate::catalog::FIRST_USER_OID {
                    return self.user_fn_domain(&c.func);
                }
                return match c.func.ret {
                    crate::sql::func::Ret::Poly | crate::sql::func::Ret::PolyArray => self.poly_result_domain(&c.func, &c.args, depth),
                    _ => None,
                };
            }
            // lag / lead (without a default: with one they are anycompatible's, a base type)
            // and first_value / last_value / nth_value return their anyelement argument's type.
            Expr::Window(i, _) => {
                use crate::sql::plan::{WinFunc, WinKind};
                let w = self.levels.get(depth.checked_sub(1)?)?.st.windows.get(*i)?;
                return match &w.func {
                    WinFunc::Builtin(WinKind::Lag | WinKind::Lead) if w.args.len() <= 2 => self.declared_domain_at(w.args.first()?, depth),
                    WinFunc::Builtin(WinKind::FirstValue | WinKind::LastValue | WinKind::NthValue) => {
                        self.declared_domain_at(w.args.first()?, depth)
                    }
                    _ => None,
                };
            }
            // (NULLIF has its first argument's type as the `=` takes it: a domain over a
            // scalar becomes its base type, an array of a domain passed for anyarray stays.)
            Expr::NullIf(a, _, d, _) if d.args.first().is_some_and(DataType::is_polymorphic) => {
                return self.declared_domain_at(a, depth);
            }
            Expr::Coalesce(args, _) | Expr::MinMax(args, ..) => {
                return common(&mut args.iter());
            }
            // A call of a user function (its body run as a subquery).
            Expr::Subquery(sq) if sq.call.is_some() => {
                return self.user_fn_domain(&sq.call.as_ref()?.def);
            }
            Expr::Subquery(sq) => return self.sub_domains.get(&sq.id).copied(),
            Expr::Case { whens, else_, .. } => {
                // (A missing ELSE is a NULL of unknown type: no common domain.)
                let else_ = else_.as_deref()?;
                return common(&mut whens.iter().map(|(_, r)| r).chain([else_]));
            }
            // ARRAY[...] of a domain: its array type; of an array of one (a sub-array): that.
            Expr::Array(items, _) => {
                let d = common(&mut items.iter())?;
                return match self.cat.domain_type(d)? {
                    (_, true) => Some(d),
                    (x, false) => Some(x.array_oid).filter(|&a| a != 0),
                };
            }
            Expr::Subscript(base, subs, _) => {
                let d = self.declared_domain_at(base, depth)?;
                let slice = subs.iter().any(|s| s.2);
                return self.subscript_domain(d, slice);
            }
            _ => return None,
        };
        let cols = self
            .levels
            .get(level)?
            .scope
            .rels
            .iter()
            .flat_map(|r| &r.cols)
            .filter(|c| matches!(c.expr, Expr::Col(j, _) if j == col));
        for sc in cols {
            if let Some(d) = sc.domain {
                return Some(d);
            }
            if sc.table != 0 && sc.attnum > 0 {
                return self
                    .cat
                    .tables
                    .get(&sc.table)?
                    .columns
                    .get(usize::try_from(sc.attnum).ok()? - 1)?
                    .domain;
            }
        }
        None
    }

    /// The domain (or array-of-domain) type a polymorphic built-in's result is declared as
    /// (enforce_generic_type_consistency): an `anyelement` / `anycompatible` argument's
    /// type as it is, an `anyarray` argument's element type once a domain over an array is
    /// flattened to that array.
    fn poly_result_domain(
        &self,
        f: &crate::sql::func::FuncDef,
        args: &[Expr],
        depth: usize,
    ) -> Option<u32> {
        let e = self.poly_elem_domain(&mut f.args.iter().zip(args), depth)?;
        match f.ret {
            crate::sql::func::Ret::Poly => Some(e),
            _ => self.domain_array_oid(e),
        }
    }

    /// The oid of the array type of domain `d` (None: `d` is one).
    fn domain_array_oid(&self, d: u32) -> Option<u32> {
        match self.cat.domain_type(d)? {
            (x, false) => Some(x.array_oid).filter(|&a| a != 0),
            (_, true) => None,
        }
    }

    /// The domains user function `f` gives its result and its OUT parameters in a call with `args`, where those are polymorphic: as
    /// `poly_result_domain`, each family by its own arguments. `known`: whether an argument's type says anything (an unknown literal's doesn't).
    pub(crate) fn poly_fn_domains(&self, f: &crate::catalog::Function, args: &[Expr], known: &dyn Fn(usize) -> bool, depth: usize) -> PolyDomains {
        let compatible = |t: &DataType| matches!(t, DataType::AnyCompatible | DataType::AnyCompatibleNonArray | DataType::AnyCompatibleArray);
        let simple = |t: &DataType| matches!(t, DataType::AnyElement | DataType::AnyNonArray | DataType::AnyArray);
        let family = |second: bool| {
            let mine = |t: &DataType| if second { compatible(t) } else { simple(t) };
            let mut of = f.args.iter().map(|a| &a.1).zip(args).enumerate().filter(|(i, (t, _))| mine(t) && known(*i)).map(|(_, x)| x);
            self.poly_elem_domain(&mut of, depth)
        };
        let of = |t: &DataType| {
            let elem = if simple(t) { family(false)? } else if compatible(t) { family(true)? } else { return None };
            if matches!(t, DataType::AnyArray | DataType::AnyCompatibleArray) { self.domain_array_oid(elem) } else { Some(elem) }
        };
        PolyDomains {
            ret: f.ret_domain.or_else(|| of(&f.ret)),
            outs: f.out_cols.iter().enumerate().map(|(i, c)| f.out_domains.get(i).copied().flatten().or_else(|| of(&c.1))).collect(),
            args: f.args.iter().enumerate().map(|(i, a)| f.arg_domain(i).or_else(|| of(&a.1))).collect(),
        }
    }

    /// The domain a call of user function `f` gives, as it was resolved for the call.
    fn user_fn_domain(&self, f: &crate::sql::func::FuncDef) -> Option<u32> {
        f.ret_domain.or_else(|| self.cat.functions.get(&f.oid)?.ret_domain)
    }

    /// The domain a polymorphic call's element type is, by its parameters' types and its arguments; None: none, or they differ.
    fn poly_elem_domain(&self, params: &mut dyn Iterator<Item = (&DataType, &Expr)>, depth: usize) -> Option<u32> {
        // (Some(None): a type that's no domain.)
        let mut elem: Option<Option<u32>> = None;
        let mut mixed = false;
        for (t, a) in params {
            let d = self.declared_domain_at(a, depth);
            let e = match t {
                DataType::AnyElement
                | DataType::AnyNonArray
                | DataType::AnyCompatible
                | DataType::AnyCompatibleNonArray => d,
                DataType::AnyArray | DataType::AnyCompatibleArray => {
                    let arr = d.and_then(|d| match self.cat.domain_type(d)? {
                        (_, true) => Some(d),
                        (x, false) => self.cat.domain_array_base(x),
                    });
                    arr.and_then(|a| self.cat.domain_type(a).map(|(x, _)| x.oid))
                }
                _ => continue,
            };
            match elem {
                None => elem = Some(e),
                Some(x) if x != e => mixed = true,
                _ => {}
            }
        }
        elem.flatten().filter(|_| !mixed)
    }

    /// check_generic_type_consistency over the inputs' declared domains: an `anyelement`
    /// argument stands for its type as it is (a domain stays one), while `anyarray` and
    /// `anyrange` arguments are flattened to their base types first, so a domain over int4
    /// against an int4range's element type is no match (`int4range @> d` finds no operator).
    /// The inputs' types as `oper` / `func_get_detail` name them when it isn't consistent.
    pub(crate) fn poly_domain_conflict(&self, params: &[DataType], args: &[&Expr]) -> Option<Vec<String>> {
        // (Most calls take no polymorphic argument: nothing to look up.)
        if params.iter().filter(|p| p.is_polymorphic()).count() < 2 {
            return None;
        }
        let doms: Vec<Option<u32>> = args.iter().map(|a| self.declared_domain(a)).collect();
        if doms.iter().all(Option::is_none) {
            return None;
        }
        let base = |t: &DataType| crate::catalog::system::type_oid(&self.cat, &t.without_typmod());
        // The element type each polymorphic input fixes (a domain's oid when it is one).
        let mut elems: Vec<u32> = Vec::new();
        for ((p, a), d) in params.iter().zip(args).zip(&doms) {
            let t = a.ty();
            if matches!(t, DataType::Unknown) {
                continue;
            }
            let e = match p {
                DataType::AnyElement | DataType::AnyNonArray | DataType::AnyEnum => d.unwrap_or_else(|| base(&t)),
                DataType::AnyArray => {
                    // (Flattened: a domain over an array is its base array type, whose
                    // elements are a domain only when that is an array of one.)
                    let arr = d.and_then(|d| match self.cat.domain_type(d)? {
                        (_, true) => Some(d),
                        (x, false) => self.cat.domain_array_base(x),
                    });
                    match arr.and_then(|a| self.cat.domain_type(a)) {
                        Some((x, true)) => x.oid,
                        _ => base(t.elem()?),
                    }
                }
                DataType::AnyRange | DataType::AnyMultirange => match &t {
                    DataType::Range(rt) | DataType::Multirange(rt) => rt.subtype_domain.unwrap_or_else(|| base(&rt.subtype)),
                    _ => continue,
                },
                _ => continue,
            };
            elems.push(e);
        }
        if elems.windows(2).all(|w| w[0] == w[1]) {
            return None;
        }
        Some(
            args.iter()
                .zip(&doms)
                .map(|(a, d)| self.cat.format_type(&a.ty().without_typmod(), *d, self.names_path()))
                .collect(),
        )
    }

    /// The domain (or array-of-domain) type all of `items` are declared as.
    pub(crate) fn common_domain(&self, items: &[Expr]) -> Option<u32> {
        let mut out = None;
        for x in items {
            let d = self.declared_domain(x)?;
            if out.is_some_and(|o| o != d) {
                return None;
            }
            out = Some(d);
        }
        out
    }

    /// The domain type an element (or a slice) of a value of domain or array-of-domain type
    /// `d` has (transformContainerType: a domain over an array is subscripted as its base
    /// array type).
    pub(crate) fn subscript_domain(&self, d: u32, slice: bool) -> Option<u32> {
        let (dom, array) = self.cat.domain_type(d)?;
        if array {
            return Some(if slice { d } else { dom.oid });
        }
        // A domain over an array of a domain: the base array type's element domain.
        let base = self.cat.domain_array_base(dom)?;
        if slice {
            Some(base)
        } else {
            self.cat.domain_type(base).filter(|(_, a)| *a).map(|(x, _)| x.oid)
        }
    }

    /// `assign_collations_walker`: the collation `e` derives (explicit from a COLLATE, else
    /// implicit from its inputs or its type).
    /// The declared collation of column `attnum` of table (or system catalog) `table`,
    /// when not its type's.
    pub(crate) fn declared_collation(&self, table: u32, attnum: i16) -> Option<String> {
        declared_collation(&self.cat, table, attnum)
    }

    /// The collation a query's output column derives from its target `e` (None: not
    /// collatable).
    pub(crate) fn output_collation(&self, e: &Expr) -> Result<Option<Coll>> {
        // An unknown-typed literal becomes text (under COLLATE too).
        if matches!(e.ty(), DataType::Unknown) {
            return Ok(Some(match self.collation_of(e)? {
                Coll::None => Coll::Implicit("default".into()),
                c => c,
            }));
        }
        if !e.ty().collatable() {
            return Ok(None);
        }
        Ok(Some(self.collation_of(e)?))
    }

    pub(crate) fn collation_of(&self, e: &Expr) -> Result<Coll> {
        self.collation_at(e, self.levels.len())
    }

    /// `collation_of` with only the first `depth` levels (an outer reference's value is the
    /// level's param, an expression one level out).
    fn collation_at(&self, e: &Expr, depth: usize) -> Result<Coll> {
        crate::stack::guard(|| self.collation_node(e, depth, &mut |c| self.collation_at(c, depth)))
    }

    /// The collation of every node of `root` (by address), `collation_of` each, in one pass
    /// from the leaves up: for a walk over a whole tree that asks every node (a node tree's
    /// collations), where asking each in turn would redo its subtree. None: deriving it
    /// fails. The addresses are `root`'s nodes' only while `root` is borrowed.
    pub(crate) fn collations_below(&self, root: &Expr) -> HashMap<usize, Option<Coll>> {
        fn go(b: &Binder<'_, '_>, e: &Expr, depth: usize, map: &mut HashMap<usize, Option<Coll>>) {
            crate::stack::grow(|| {
                for c in e.children() {
                    go(b, c, depth, map);
                }
                let r = b.collation_node(e, depth, &mut |c| match map.get(&(c as *const Expr as usize)) {
                    Some(Some(k)) => Ok(k.clone()),
                    Some(None) => Err(crate::error::internal("collation")),
                    None => b.collation_at(c, depth),
                });
                map.insert(e as *const Expr as usize, r.ok());
            })
        }
        let mut map = HashMap::new();
        go(self, root, self.levels.len(), &mut map);
        map
    }

    /// `e`'s collation, its children's from `kid` (at the same depth).
    fn collation_node(
        &self,
        e: &Expr,
        depth: usize,
        kid: &mut dyn FnMut(&Expr) -> Result<Coll>,
    ) -> Result<Coll> {
        let col = match e {
            Expr::Collate(_, c, IMPLICIT_COLLATE) if let Some((a, b)) = conflict_of(c) => return Ok(Coll::Conflict(a.to_string(), b.to_string())),
            Expr::Collate(_, c, IMPLICIT_COLLATE) if c == NO_COLLATION => return Ok(Coll::None),
            Expr::Collate(_, c, IMPLICIT_COLLATE | OMITTED_COLLATE) => return Ok(Coll::Implicit(c.clone())),
            Expr::Collate(_, c, l) => return Ok(Coll::Explicit(c.clone(), written_at(*l))),
            // (A cast goes under a COLLATE: coerce_type's CollateExpr.)
            Expr::CoerceToDomain(x, _) if let Some((c, l)) = collate_under_casts(x) => return Ok(Coll::Explicit(c.to_string(), l)),
            // (A mark on a value that has the call's: a PL/pgSQL parameter's.)
            Expr::CoerceToDomain(x, d) if d.tag && let Expr::Collate(_, c, IMPLICIT_COLLATE | OMITTED_COLLATE) = &**x => return Ok(Coll::Implicit(c.clone())),
            // A domain declared with a collation gives its values that collation
            // (information_schema's text domains "C": `system::domain_collation`).
            Expr::CoerceToDomain(_, d)
                if let Some(c) = self.cat.domain_collation(d.oid) =>
            {
                return Ok(Coll::Implicit(c));
            }
            Expr::Const(v @ (Value::Text(_) | Value::Array(_)), _) => {
                if let Some((_, c)) = const_key(v).and_then(|k| self.const_colls.get(&k)) {
                    return Ok(c.clone());
                }
                None
            }
            // (One of a type without collation brings none.)
            Expr::Subquery(s) if matches!(s.kind, crate::sql::expr::SubqueryKind::Scalar | crate::sql::expr::SubqueryKind::Array { .. }) && s.ty.collatable() => {
                if let Some(c) = self.sub_colls.get(&s.id) {
                    return Ok(c.clone());
                }
                // (Its output's, noted when it isn't the type's own; the values passed into it
                // say nothing of it. A function's call is its arguments'.)
                if s.func.is_none() && s.call.is_none() {
                    return Ok(Coll::Implicit(s.ty.default_collation().unwrap_or_default().to_string()));
                }
                None
            }
            Expr::CaseTest(_) if let Some(c) = &self.case_test_coll => return Ok(c.clone()),
            Expr::Col(i, _) => depth.checked_sub(1).map(|l| (l, *i)),
            // A composite's field: the collation it is declared with (FieldSelect's
            // resultcollid, the attcollation).
            Expr::Field(inner, k, ty) if ty.collatable() => {
                if let Expr::Subquery(s) = &**inner
                    && let Some(c) = self.sub_field_colls.get(&(s.id, *k))
                {
                    return Ok(c.clone());
                }
                if let DataType::Row(rt) = inner.ty() {
                    kid(inner)?;
                    let c = crate::types::collation::field_collation(&self.cat, &rt, *k);
                    return Ok(Coll::Implicit(
                        c.unwrap_or_else(|| ty.default_collation().unwrap_or_default().to_string()),
                    ));
                }
                None
            }
            // An aggregate's, a window function's or a set-returning function's result: what its arguments derive.
            Expr::Agg(i, ty) | Expr::Window(i, ty) | Expr::Srf(i, ty) if ty.collatable() => {
                let st = depth
                    .checked_sub(1)
                    .and_then(|l| self.levels.get(l))
                    .map(|l| &l.st);
                let args = match e {
                    Expr::Agg(..) => st.and_then(|st| st.aggs.get(*i)).map(|a| a.args.clone()),
                    Expr::Srf(..) => st.and_then(|st| st.srfs.get(*i)).map(|s| s.args.clone()),
                    _ => st.and_then(|st| st.windows.get(*i)).map(|w| w.args.clone()),
                };
                let mut merged = Coll::None;
                for a in args.unwrap_or_default() {
                    merged = merged.merge(self.collation_at(&a, depth)?)?;
                }
                return Ok(match merged {
                    Coll::None => self.type_coll(ty, self.declared_domain_at(e, depth)),
                    m => m,
                });
            }
            // A PL/pgSQL variable: its collation (the function's input collation, or its
            // declared one).
            Expr::Outer(1, i, ty)
                if ty.collatable()
                    && let Some(c) = depth
                        .checked_sub(1)
                        .and_then(|l| self.levels.get(l))
                        .filter(|l| l.fn_args.is_some())
                        .and_then(|l| l.pl_vars.get(*i))
                        .and_then(|(coll, _)| coll.clone()) =>
            {
                return Ok(Coll::Implicit(c));
            }
            Expr::Outer(1, i, _)
                if let Some(Some(c)) = depth
                    .checked_sub(1)
                    .and_then(|l| self.levels.get(l))
                    .and_then(|l| l.param_colls.as_ref()?.get(*i)) =>
            {
                return Ok(if c == NO_COLLATION { Coll::None } else { Coll::Implicit(c.clone()) });
            }
            Expr::Outer(1, i, _)
                if let Some(p) = depth
                    .checked_sub(1)
                    .and_then(|l| self.levels.get(l))
                    .and_then(|l| l.params.get(*i)) =>
            {
                return self.collation_at(p, depth - 1);
            }
            Expr::Outer(up, i, _) => depth.checked_sub(1 + *up).map(|l| (l, *i)),
            _ => None,
        };
        let ty = e.ty();
        if !ty.collatable() && col.is_some() {
            return Ok(Coll::None);
        }
        if let Some((level, i)) = col {
            let sc = self.levels.get(level).and_then(|l| {
                l.scope
                    .rels
                    .iter()
                    .flat_map(|r| &r.cols)
                    .find(|c| matches!(c.expr, Expr::Col(j, _) if j == i))
            });
            // A subquery's, view's or CTE's column: what its query derived.
            if let Some(c) = sc.and_then(|sc| sc.collation.clone()) {
                return Ok(c);
            }
            let declared = sc.and_then(|sc| self.declared_collation(sc.table, sc.attnum));
            return Ok(Coll::Implicit(declared.unwrap_or_else(|| {
                ty.default_collation().unwrap_or_default().to_string()
            })));
        }
        // A ROW's fields are independent (their explicit collations may differ); a
        // composite has no collation (assign_collations_walker's RowExpr case).
        if let Expr::Row(items, _) = e {
            for x in items {
                kid(x)?;
            }
            return Ok(Coll::None);
        }
        // So are an ANY / ALL / EXISTS sublink's comparisons, one per column; its result
        // is a boolean.
        if let Expr::Subquery(s) = e
            && matches!(
                s.kind,
                crate::sql::expr::SubqueryKind::Any
                    | crate::sql::expr::SubqueryKind::All
                    | crate::sql::expr::SubqueryKind::RowCompare
                    | crate::sql::expr::SubqueryKind::Exists
            )
        {
            for x in &s.left {
                kid(x)?;
            }
            return Ok(Coll::None);
        }
        let mut merged = Coll::None;
        // (An assignment's subscripts come before its base and value.)
        let kids = match e {
            Expr::Assign {
                base, subs, value, ..
            } => {
                let mut k: Vec<&Expr> = subs.iter().flat_map(|(a, b, _)| a.iter().chain(b.iter())).collect();
                k.extend([&**base, &**value]);
                k
            }
            // (What a CASE compares says nothing of its result: its operand keeps its own collation.)
            Expr::Case { operand: Some(op), .. } => {
                kid(op)?;
                e.children().into_iter().filter(|k| !std::ptr::eq(*k, &**op)).collect()
            }
            _ => e.children().into_iter().filter(|k| !omitted(k)).collect(),
        };
        for c in kids {
            let k = kid(c)?;
            merged = merged.merge(k)?;
        }
        // (A CASE without an ELSE has a NULL of its type there, a name's under C.)
        if matches!(e, Expr::Cast(_, from, to, _) if array_to_names(from, to)) || matches!(e, Expr::Case { else_: None, ty: DataType::Name, .. }) {
            merged = merged.merge(Coll::Implicit("C".to_string()))?;
        }
        if !ty.collatable() {
            return Ok(Coll::None);
        }
        // A FULL JOIN USING column whose sides' collations conflict has none (its merged
        // COALESCE derives no collation, without an error).
        if matches!(merged, Coll::Conflict(..))
            && matches!(e, Expr::Coalesce(..))
            && self.is_merged_using(e, depth)
        {
            return Ok(Coll::None);
        }
        Ok(match merged {
            Coll::None => self.type_coll(&ty, self.declared_domain_at(e, depth)),
            m => m,
        })
    }

    /// The collation a value of type `ty`, declared as `domain`, has when nothing collatable went into it: its type's (typcollation).
    fn type_coll(&self, ty: &DataType, domain: Option<u32>) -> Coll {
        let own = || ty.default_collation().unwrap_or_default().to_string();
        Coll::Implicit(domain.and_then(|d| self.cat.typcollation(d)).unwrap_or_else(own))
    }

    /// The collations a function in FROM gives `cols`, where none is known yet: those its composite type's fields are declared
    /// with, else their domains' (its tuple descriptor's attcollation).
    pub(crate) fn function_cols_collation(&self, ret: &DataType, cols: &mut [OutCol]) {
        let row = match ret {
            DataType::Row(r) if r.oid != 0 && r.fields.len() == cols.len() => Some(r),
            _ => None,
        };
        for (i, c) in cols.iter_mut().enumerate().filter(|(_, c)| c.collation.is_none() && c.ty.collatable()) {
            let field = row.and_then(|r| crate::types::collation::field_collation(&self.cat, r, i));
            c.collation = field.or_else(|| self.cat.typcollation(c.domain?)).map(Coll::Implicit);
        }
        // (A domain's value is relabelled to its base type before anything compares it, and has the default then: `cast_default`.)
        for c in cols.iter_mut().filter(|c| c.collation == Some(Coll::None) && c.domain.is_some()) {
            c.collation = c.ty.default_collation().map(|d| Coll::Implicit(d.to_string()));
        }
    }

    /// Whether `e` is a FULL JOIN USING column of a level within `depth`.
    fn is_merged_using(&self, e: &Expr, depth: usize) -> bool {
        let text = format!("{e:?}");
        self.levels.iter().take(depth).any(|l| {
            l.scope
                .rels
                .iter()
                .filter(|r| r.anonymous && r.alias.is_empty())
                .flat_map(|r| &r.cols)
                .any(|c| matches!(c.expr, Expr::Coalesce(..)) && format!("{:?}", c.expr) == text)
        })
    }

    /// `fold_cast`; a column without a collation has its new type's after it (assign_collations_walker: nothing collatable went in).
    fn fold_cast(&mut self, e: Expr, from: DataType, to: DataType, explicit: bool) -> Result<Expr> {
        let bare = matches!(e, Expr::Col(..) | Expr::Outer(..)) && from.collatable() && from.oid() != to.oid() && matches!(self.collation_of(&e), Ok(Coll::None));
        let coll = if bare { to.default_collation() } else { None };
        let e = self.fold_cast_as_is(e, from, to, explicit)?;
        Ok(match coll {
            Some(c) if e.ty().collatable() => Expr::Collate(Box::new(e), c.to_string(), IMPLICIT_COLLATE),
            _ => e,
        })
    }

    fn fold_cast_as_is(&mut self, e: Expr, from: DataType, to: DataType, explicit: bool) -> Result<Expr> {
        // find_expr_references: a RelabelType (text / varchar to text, varchar, bpchar)
        // depends on its result's collation, its input's.
        if self.deps.is_some()
            && !self.cat.collations.is_empty()
            && matches!(from.without_typmod(), DataType::Text | DataType::Varchar(_))
            && matches!(to.without_typmod(), DataType::Text | DataType::Varchar(_) | DataType::Bpchar(_))
            && from.oid() != to.oid()
            && let Ok(Coll::Implicit(c) | Coll::Explicit(c, _)) = self.collation_of(&e)
            && let Some(oid) = crate::types::collation::identity_oid(&c)
            && let Some(d) = self.deps.as_mut()
            && !d.contains(&(crate::catalog::depend::COLLATION, oid))
        {
            d.push((crate::catalog::depend::COLLATION, oid));
        }
        // The cast's function (an array cast's: its elements') must be executable.
        if !self.deparse {
            let (f, t) = match (&from, &to) {
                (DataType::Array(a), DataType::Array(b)) => (a.oid(), b.oid()),
                _ => (from.oid(), to.oid()),
            };
            if f != t
                && let Some(('f', func)) = crate::catalog::system::builtin_cast_method(f, t)
                && func != 0
            {
                self.note_builtin_call(func);
            }
        }
        // (A typed value's cast is folded only when it is immutable, as eval_const_expressions does: `'now'::text::timestamptz` in a
        // function, a column's default or a prepared statement is another time at each run, `date '2026-06-01'::timestamptz` goes by the
        // time zone of the run. `$1::int[]` of a custom plan's text value stays a call of the stable array_in, which EXPLAIN shows over
        // the value as a cstring. A literal of unknown type takes its type as it is parsed.)
        if !self.deparse
            && matches!(e, Expr::Const(ref v, _) if !v.is_null())
            && !matches!(from, DataType::Unknown)
            && !crate::sql::expr::cast_folds(&from, &to)
        {
            self.kept_casts = true;
            return Ok(Expr::Cast(Box::new(e), from, to, explicit));
        }
        if let Expr::Const(v, _) = &e
            && !self.deparse
        {
            // (Run time, as `eval_now`'s, but for a literal's type, which is what the text says.)
            let open = !matches!(from, DataType::Unknown);
            let at_once = || {
                let _open = open.then(|| crate::catalog::seal::seal(false));
                // (Only a literal is part of the parse tree: a typed value's cast runs when the statement does.)
                let fmt = if open { self.ctx.fmt() } else { self.literal_fmt() };
                cast_value(v.clone(), &from, &to, fmt, explicit)
            };
            let v = match at_once() {
                Ok(v) => v,
                // A literal takes its type now (coerce_type: the parser runs the type's input
                // function); the rest (a length coercion, a cast function) is folded when
                // the statement is planned, and stays a call when that fails
                // (`fold_failed`).
                Err(err) => {
                    if !matches!(from, DataType::Unknown) {
                        let cast = Expr::Cast(Box::new(e), from, to, explicit);
                        self.fold_failed(&cast, err)?;
                        return Ok(cast);
                    }
                    let base = to.without_typmod();
                    if base == to {
                        return Err(err);
                    }
                    let v = cast_value(v.clone(), &from, &base, self.literal_fmt(), explicit)?;
                    let cast = Expr::Cast(Box::new(Expr::Const(v, base.clone())), base, to, explicit);
                    self.fold_failed(&cast, err)?;
                    return Ok(cast);
                }
            };
            let folded = Expr::Const(v, to);
            self.note_const_coll(&e, &folded);
            return Ok(folded);
        }
        // eval_const_expressions over a cast of a cast that leaves its value as it is (a
        // RelabelType once the length coercions known to fit are dropped: varchar_support
        // and the like, `costs::binary_coercible`): stacked RelabelTypes become the top one,
        // or nothing when that gives the value its own type back (applyRelabelType):
        // `v8::varchar(10)::text` is `(v8)::text`, `t::varchar::text` is `t`. And a length
        // coercion whose input was relabeled to its type first (`v8::text::varchar(10)`: the
        // parser hides that relabeling, coerce_type_typmod's hideInputCoercion) runs over the
        // inner value, of a length it doesn't know. Not in a tree kept for display.
        // (Among the built-in types whose modifier is the type's own here: a user-defined
        // base type's length coercion is its own function's, a domain's cast checks.)
        let modelled = |t: &DataType| {
            use DataType as T;
            matches!(
                t,
                T::Text | T::Varchar(_) | T::Bpchar(_) | T::Xml | T::Numeric(_) | T::Timestamp(_) | T::Timestamptz(_)
                    | T::Time(_) | T::Timetz(_) | T::Interval(_) | T::Bit(_) | T::Varbit(_) | T::Int4 | T::Oid | T::Cidr
                    | T::Inet | T::Regclass | T::Regtype | T::Regproc | T::Regprocedure | T::Regnamespace | T::Regrole
                    | T::Regconfig | T::Regdictionary | T::Regoper | T::Regoperator | T::Regcollation
            )
        };
        if !self.deparse
            && let Expr::Cast(_, a, b, _) = &e
            && *b == from
            && modelled(a)
            && modelled(b)
            && modelled(&to)
            && crate::sql::costs::binary_coercible(a, b)
        {
            let relabel = crate::sql::costs::binary_coercible(&from, &to);
            let strings = |t: &DataType| matches!(t, DataType::Text | DataType::Varchar(_));
            let coerced = !relabel && strings(a) && strings(&from) && to.typmod() >= 0 && !from.same_base(&to) && {
                crate::sql::costs::binary_coercible(&from, &to.without_typmod())
            };
            if relabel || coerced {
                let Expr::Cast(inner, a, ..) = e else { unreachable!("matched above") };
                return Ok(match () {
                    _ if relabel && a == to => *inner,
                    _ if relabel => Expr::Cast(inner, a, to, explicit),
                    _ => Expr::Cast(inner, a.without_typmod(), to, explicit),
                });
            }
        }
        Ok(Expr::Cast(Box::new(e), from, to, explicit))
    }

    /// `folded`, the constant `e` folds into, keeps the collation `e` derives when that
    /// isn't its type's default (a name's C through a cast to text, say).
    pub(crate) fn note_const_coll(&mut self, e: &Expr, folded: &Expr) {
        if !matches!(folded, Expr::Const(Value::Text(_) | Value::Array(_), ty) if ty.collatable()) || array_to_names(&e.ty(), &folded.ty()) {
            return;
        }
        if let Ok(c) = self.collation_of(e) {
            self.note_coll_of(folded, c);
        }
    }

    /// `folded`, a constant, keeps the collation `c` when that isn't its type's default.
    pub(crate) fn note_coll_of(&mut self, folded: &Expr, c: Coll) {
        let Expr::Const(v, ty) = folded else {
            return;
        };
        let Some(key) = const_key(v) else { return };
        if !ty.collatable() {
            return;
        }
        let default = ty.default_collation().unwrap_or_default();
        if matches!(&c, Coll::None) || matches!(&c, Coll::Implicit(n) if n == default) {
            return;
        }
        self.const_colls
            .insert(key, (v.clone(), c));
    }

    /// Explicit cast (`::`, CAST).
    pub fn cast_explicit(&mut self, e: Expr, to: &DataType) -> Result<Expr> {
        self.coerce_with(e, to, CastContext::Explicit, &|from| {
            Error::new(
                code::CANNOT_COERCE,
                format!("cannot cast type {from} to {}", to.display()),
            )
        })
    }

    /// `coerce_to_specific_type`: an assignment coercion, or "argument of X must be type …".
    pub(crate) fn coerce_specific(&mut self, e: Expr, to: &DataType, what: &str, n: &pb::Node) -> Result<Expr> {
        self.coerce_with(e, to, CastContext::Assignment, &|from| {
            Error::new(
                code::DATATYPE_MISMATCH,
                format!(
                    "argument of {what} must be type {}, not type {}",
                    to.display(),
                    from
                ),
            )
        })
        .map_err(|e| {
            if e.code == code::DATATYPE_MISMATCH {
                ast::with_pos(e, ast::location(n))
            } else {
                e
            }
        })
    }

    /// Implicit coercion for a function / operator argument.
    pub fn coerce_implicit(&mut self, e: Expr, to: &DataType) -> Result<Expr> {
        let literal = matches!(e, Expr::Const(_, DataType::Unknown));
        let out = self.coerce_with(e, to, CastContext::Implicit, &|from| {
            Error::new(
                code::DATATYPE_MISMATCH,
                format!("cannot cast type {from} to {}", to.display()),
            )
        })?;
        Ok(if literal { self.pass_marked_literal(out) } else { out })
    }

    /// An untyped literal an operator or function argument made a constant equal to a
    /// grouping key without columns: an occurrence of that key (parse analysis matches the
    /// transformed expressions), kept apart from folding as a written one is
    /// (`SelectState::pass_marks`): `HAVING 1 > ('2025-06-19' - d)` for a key
    /// `('2025-06-19'::date)`.
    fn pass_marked_literal(&self, e: Expr) -> Expr {
        let Some(lv) = self.levels.last() else { return e };
        if lv.st.pass_marks.is_empty()
            || lv.st.pass_depth == 0
            || lv.st.in_agg
            || matches!(lv.clause, Clause::Window)
            || !matches!(e, Expr::Const(..))
            || !lv.st.group_exprs.iter().any(|g| g.columns().is_empty() && g.same_as(&e))
        {
            return e;
        }
        Expr::SqlSyntax(Box::new(Expr::SqlSyntax(Box::new(e))))
    }

    /// Assignment coercion (INSERT / UPDATE targets).
    pub fn coerce_assign(&mut self, e: Expr, to: &DataType, column: &str) -> Result<Expr> {
        self.coerce_assign_to(e, to, None, column)
    }

    /// cookDefault's coercion of a DEFAULT or generation expression to column (or domain)
    /// `column`'s type, declared as `domain`: a mismatch is the "default expression"'s.
    pub fn coerce_default(&mut self, e: Expr, to: &DataType, domain: Option<u32>, column: &str) -> Result<Expr> {
        self.coerce_assign_to(e, to, domain, column).map_err(|mut err| {
            if err.code == code::DATATYPE_MISMATCH && err.message.starts_with("column \"") {
                err.message = err.message.replacen(" but expression ", " but default expression ", 1);
            }
            err
        })
    }

    /// Assignment coercion to a column declared as domain (or array-of-domain) type
    /// `to_domain` (of base type `to`), which a type mismatch names.
    pub fn coerce_assign_to(
        &mut self,
        e: Expr,
        to: &DataType,
        to_domain: Option<u32>,
        column: &str,
    ) -> Result<Expr> {
        let col = column.to_string();
        // A parameter the assignment types gets the column's domain (ParameterDescription
        // names it: transformAssignedExpr coerces to the domain).
        if let (Expr::Param(i, DataType::Unknown), Some(d)) = (&e, to_domain)
            && !self.param_domains.iter().any(|(j, _)| j == i)
        {
            self.param_domains.push((*i, d));
        }
        // (format_type_be: without typmods.)
        let shown = |b: &Self, t: &DataType, d: Option<u32>| match d {
            Some(d) => b.cat.format_type(t, Some(d), b.names_path()),
            None => t.without_typmod().display(),
        };
        let to_shown = shown(self, to, to_domain);
        self.coerce_with(e, to, CastContext::Assignment, &|from| {
            Error::new(
                code::DATATYPE_MISMATCH,
                format!(
                    "column \"{col}\" is of type {to_shown} but expression is of type {from}"
                ),
            )
            .hint("You will need to rewrite or cast the expression.")
        })
    }

    /// `WHERE` / `HAVING` / `ON` / `CASE WHEN` arguments must be boolean.
    /// coerce_bool, with the error at `n`'s position.
    pub fn coerce_bool_at(&mut self, e: Expr, what: &str, n: &pb::Node) -> Result<Expr> {
        self.coerce_bool(e, what)
            .map_err(|err| ast::with_pos(err, ast::location(n)))
    }

    pub fn coerce_bool(&mut self, e: Expr, what: &str) -> Result<Expr> {
        let what = what.to_string();
        self.coerce_with(e, &DataType::Bool, CastContext::Implicit, &|from| {
            Error::new(
                code::DATATYPE_MISMATCH,
                format!(
                    "argument of {what} must be type boolean, not type {from}"
                ),
            )
        })
    }

    /// `e`, an error of `unify` over the expressions of `nodes`, with select_common_type's
    /// position: the expression that could not be matched with those before it.
    pub(crate) fn unmatched_at<'n>(&mut self, e: Error, nodes: impl IntoIterator<Item = &'n pb::Node>) -> Error {
        match self.unmatched.take().and_then(|i| nodes.into_iter().nth(i)) {
            Some(n) => ast::with_pos(e, ast::location(n)),
            None => e,
        }
    }

    /// Resolve a common type for `exprs` (CASE, COALESCE, UNION, ARRAY[], VALUES) and coerce.
    pub fn unify(&mut self, exprs: Vec<Expr>, context: &str) -> Result<(Vec<Expr>, DataType)> {
        let types: Vec<DataType> = exprs.iter().map(|e| e.ty()).collect();
        let ty = match unify_types(&types, context) {
            Ok(ty) => ty,
            Err(e) => {
                self.unmatched = unmatched(&types, context);
                return Err(e);
            }
        };
        let ctx = context.to_string();
        let out = exprs
            .into_iter()
            .map(|e| {
                let t2 = ty.clone();
                let ctx = ctx.clone();
                self.coerce_with(e, &ty, CastContext::Implicit, &move |from| {
                    Error::new(
                        code::DATATYPE_MISMATCH,
                        format!(
                            "{ctx} could not convert type {from} to {}",
                            t2.display()
                        ),
                    )
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((out, ty))
    }
}

/// The names a binary-coercible conversion's call goes by (implicit / written as a cast).
pub(crate) const BINARY_COERCION: &str = "binary coercion";
pub(crate) const BINARY_COERCION_EXPLICIT: &str = "binary coercion (explicit)";

/// A binary-coercible conversion of `e` to `to` (RelabelType): the value's bits read as
/// the target type's.
pub(crate) fn binary_coercion(e: Expr, to: &DataType) -> Expr {
    binary_coercion_as(e, to, false, false)
}

/// `binary_coercion`, written as a cast when `explicit`; a constant is folded (the
/// planner's eval_const_expressions).
pub(crate) fn binary_coercion_as(e: Expr, to: &DataType, explicit: bool, fold: bool) -> Expr {
    if fold && let Expr::Const(v, _) = e {
        return Expr::Const(crate::types::cast::binary_reinterpret(v, to), to.clone());
    }
    let mut out = binary_coercion_call(e, to);
    if explicit && let Expr::Call(def, _, _) = &mut out {
        let mut d = (**def).clone();
        d.name = BINARY_COERCION_EXPLICIT;
        *def = Arc::new(d);
    }
    out
}

fn binary_coercion_call(e: Expr, to: &DataType) -> Expr {
    fn imp(a: &[Value], c: &crate::sql::func::FnCtx) -> Result<Value> {
        Ok(crate::types::cast::binary_reinterpret(a[0].clone(), c.ret))
    }
    let from = e.ty();
    let def = crate::sql::func::FuncDef {
        closed: false,
        oid: 0,
        name: BINARY_COERCION,
        args: vec![from],
        variadic: false,
        spread: false,
        ret: crate::sql::func::Ret::Fixed(to.clone()),
        strict: true,
        volatility: 'i',
        imp,
        min_args: 1,
        srf: None,
        out_cols: Vec::new(),
        arg_names: Vec::new(),
        defaults: Vec::new(),
        coll: None,
        ret_coll: None,
        ret_domain: None,
    };
    Expr::Call(Arc::new(def), vec![e], to.clone())
}

/// The first of `types` that `unify_types` cannot match with those before it (the expression
/// select_common_type's error points at).
pub fn unmatched(types: &[DataType], context: &str) -> Option<usize> {
    (1..types.len()).find(|&i| unify_types(&types[..=i], context).is_err())
}

/// common_type with enums and rows (which `common_type` doesn't know).
pub fn unify_types(types: &[DataType], context: &str) -> Result<DataType> {
    let known: Vec<&DataType> = types
        .iter()
        .filter(|t| !matches!(t, DataType::Unknown))
        .collect();
    match known.first() {
        Some(DataType::Enum(oid, ..))
            if known
                .iter()
                .all(|t| matches!(t, DataType::Enum(o, ..) if o == oid)) =>
        {
            Ok(known[0].clone())
        }
        Some(first @ (DataType::Row(_) | DataType::Record))
            if known
                .iter()
                .all(|t| matches!(t, DataType::Row(_) | DataType::Record)) =>
        {
            // The first row's field domains describe the common result
            // only if all alternatives agree (CASE, ARRAY, UNION).
            let mut ty = (*first).clone();
            if let DataType::Row(r) = &mut ty
                && r.domains.is_some()
                && known.iter().skip(1).any(|t| !matches!(t, DataType::Row(x) if x.domains == r.domains))
            {
                Arc::make_mut(r).domains = None;
            }
            Ok(ty)
        }
        _ => common_type(types, context),
    }
}

/// Whether a statement references ctid / xmin / xmax / cmin / cmax anywhere: its tables' scans carry
/// them then. Every node of it is looked at (`nodewalk::any`, generated from the parse tree's types):
/// pg_query's own walk is for the tables a statement names and skips most of an expression's children
/// (an aggregate's FILTER, `ARRAY[...]`, a CASE's argument, VALUES rows, ON CONFLICT, ...).
///
/// The walk recurses as deep as the tree goes: `text_len` is the length of the text the tree was
/// parsed from when that isn't the running statement's (a view's query, a policy's expression).
pub(crate) fn mentions_sys_column(n: &pb::Node, text_len: Option<usize>) -> bool {
    let walk = || {
        crate::sql::nodewalk::any(n, &mut |n| match ast::inner(n) {
            Some(pg_query::NodeEnum::ColumnRef(c)) => match c.fields.last().and_then(ast::inner) {
                Some(pg_query::NodeEnum::String(s)) => {
                    crate::exec::scan::SYS_COLS.iter().any(|(n, _)| *n == s.sval)
                }
                _ => false,
            },
            _ => false,
        })
    };
    match text_len {
        Some(len) => crate::stack::with_headroom(crate::stack::tree_headroom(len), walk),
        None => crate::stack::with_tree_headroom(walk),
    }
}

/// Scope entry for a table, with columns at row positions 0.. (the table's physical layout).
pub fn table_rel(t: &Arc<Table>, alias: &str, schema: Option<String>) -> ScopeRel {
    let cols = t
        .columns
        .iter()
        .enumerate()
        .map(|(i, c)| ScopeCol {
            name: c.name.clone(),
            expr: Expr::Col(i, c.ty.clone()),
            hidden: c.dropped,
            merged: false,
            table: t.oid,
            attnum: i as i16 + 1,
            collation: None,
            src: Some(-1),
            rowtype_col: None,
            domain: c.domain,
            opaque_record: false,
            renamed: false,
        })
        .collect();
    ScopeRel {
        alias: alias.to_string(),
        schema,
        cols,
        table: Some(t.clone()),
        key_col: None,
        anonymous: false,
        sys_col: None,
        sys_table: None,
        exists_col: None,
        qualified_only: false,
        src: None,
        shown: None,
        rel: None,
        nullable: false,
        lateral: 0,
        join_rte: false,
        in_join: false,
        whole_var: false,
        scalar_row: false,
        row_ty: None,
        target: false,
        own: false,
        excluded: false,
    }
}

/// Scope entry for a subquery / function result with the given output columns at `offset`.
pub fn derived_rel(alias: &str, cols: &[OutCol], offset: usize) -> ScopeRel {
    ScopeRel {
        alias: alias.to_string(),
        schema: None,
        cols: cols
            .iter()
            .enumerate()
            .map(|(i, c)| ScopeCol {
                name: c.name.clone(),
                expr: Expr::Col(offset + i, c.ty.clone()),
                hidden: false,
                merged: false,
                table: c.table,
                attnum: c.attnum,
                // Outside the query that made it, a column's collation is implicit.
                collation: c.collation.clone().map(Coll::implicit),
                src: None,
                rowtype_col: None,
                domain: c.domain,
                opaque_record: false,
                renamed: false,
            })
            .collect(),
        table: None,
        key_col: None,
        anonymous: false,
        sys_col: None,
        sys_table: None,
        exists_col: None,
        qualified_only: false,
        src: None,
        shown: None,
        rel: None,
        nullable: false,
        lateral: 0,
        join_rte: false,
        in_join: false,
        whole_var: false,
        scalar_row: false,
        row_ty: None,
        target: false,
        own: false,
        excluded: false,
    }
}

/// A map from lowercase names to positions, for checking duplicates.
pub fn check_unique_names<'n>(
    names: impl Iterator<Item = &'n str>,
    err: impl Fn(&str) -> Error,
) -> Result<()> {
    let mut seen = HashMap::new();
    for n in names {
        if seen.insert(n, ()).is_some() {
            return Err(err(n));
        }
    }
    Ok(())
}

/// The catalog a reg* type's values name objects of (none for regrole: roles are shared).
fn reg_class_of(t: &DataType) -> Option<u32> {
    use crate::catalog::depend as d;
    Some(match t {
        DataType::Regclass => d::REL,
        DataType::Regtype => d::TYPE,
        DataType::Regproc | DataType::Regprocedure => d::PROC,
        DataType::Regoper | DataType::Regoperator => d::OPERATOR,
        DataType::Regnamespace => d::NAMESPACE,
        DataType::Regconfig => d::TSCONFIG,
        DataType::Regdictionary => d::TSDICT,
        DataType::Regcollation => d::COLLATION,
        _ => return None,
    })
}

/// The location of a COLLATE the binder adds to carry a collation of implicit strength (a
/// virtual generated column's own).
pub(crate) const IMPLICIT_COLLATE: i32 = -2;

/// The location of a COLLATE over an argument that a call left out, its parameter's DEFAULT: the collation of the parameter's type, as an
/// implicit one. The planner puts such an argument in when the call has its collation, so it has no say in that (`omitted`).
pub(crate) const OMITTED_COLLATE: i32 = -3;

/// Whether `e` is an argument that the call left out (`OMITTED_COLLATE`).
pub(crate) fn omitted(e: &Expr) -> bool {
    matches!(e, Expr::Collate(_, _, OMITTED_COLLATE))
}

/// In the location of a COLLATE: it is written further in, in an argument of a merged call or a branch of a CASE, and what was around it is
/// gone (`from_within`). A cast to a domain goes under a COLLATE only where that is written; here it is over it, and gives the domain's.
const WITHIN_COLLATE: i32 = 1 << 30;

/// Where the COLLATE at location `l` is written.
fn written_at(l: i32) -> i32 {
    if l < 0 { l } else { l & !WITHIN_COLLATE }
}

/// `e` as it may come to stand for what it is written in, a call that is merged or a CASE that folds: the COLLATE it is, if any, isn't
/// written there (`WITHIN_COLLATE`).
pub(crate) fn from_within(e: Expr) -> Expr {
    match e {
        Expr::Collate(x, c, l) if l >= 0 => Expr::Collate(x, c, l | WITHIN_COLLATE),
        // (An argument the call left out has no say in the call, but is what the call gives now.)
        Expr::Collate(x, c, OMITTED_COLLATE) => Expr::Collate(x, c, IMPLICIT_COLLATE),
        Expr::Cast(x, from, to, explicit) if to.collatable() => Expr::Cast(Box::new(from_within(*x)), from, to, explicit),
        Expr::Relabel(x, t) if t.collatable() => Expr::Relabel(Box::new(from_within(*x)), t),
        // (Written under a cast to a domain, it is over that.)
        Expr::CoerceToDomain(x, d) => match collate_under_casts(&x).map(|(c, l)| (c.to_string(), l)) {
            Some((c, l)) if l >= 0 => Expr::Collate(Box::new(Expr::CoerceToDomain(Box::new(without_collate(*x)), d)), c, l | WITHIN_COLLATE),
            _ => Expr::CoerceToDomain(Box::new(from_within(*x)), d),
        },
        e => e,
    }
}

/// `e` without the COLLATE `collate_under_casts` finds.
fn without_collate(e: Expr) -> Expr {
    match e {
        Expr::Collate(x, ..) => *x,
        Expr::Cast(x, from, to, explicit) => Expr::Cast(Box::new(without_collate(*x)), from, to, explicit),
        Expr::Relabel(x, t) => Expr::Relabel(Box::new(without_collate(*x)), t),
        Expr::CoerceToDomain(x, d) => Expr::CoerceToDomain(Box::new(without_collate(*x)), d),
        e => e,
    }
}

/// The COLLATE clause `e` is once the casts over it are put under it.
pub(crate) fn collate_under_casts(e: &Expr) -> Option<(&str, i32)> {
    match e {
        Expr::Collate(_, _, l) if *l >= WITHIN_COLLATE => None,
        Expr::Collate(_, c, l) if *l > IMPLICIT_COLLATE => Some((c, *l)),
        Expr::Cast(x, _, t, _) | Expr::Relabel(x, t) if t.collatable() => collate_under_casts(x),
        Expr::CoerceToDomain(x, _) => collate_under_casts(x),
        _ => None,
    }
}

/// The address of a constant's text or array, by which `const_colls` knows it.
fn const_key(v: &Value) -> Option<usize> {
    match v {
        Value::Text(t) => Some(t.as_ptr() as usize),
        Value::Array(a) => Some(Arc::as_ptr(a) as usize),
        _ => None,
    }
}

/// Whether an array is cast to names from another type: each element goes through a function whose result has name's own
/// collation, C, which the array's derives beside its own (assign_collations: ArrayCoerceExpr's elemexpr).
fn array_to_names(from: &DataType, to: &DataType) -> bool {
    matches!((from, to), (DataType::Array(f), DataType::Array(t)) if matches!(**t, DataType::Name) && !matches!(**f, DataType::Name))
}

/// A derived collation (parse_collate.c's strength and collation).
#[derive(Clone, Debug, PartialEq)]
pub enum Coll {
    None,
    Implicit(String),
    /// Implicit collations that disagree (the first two).
    Conflict(String, String),
    /// From a COLLATE clause (and where it is).
    Explicit(String, i32),
}

/// `Binder::declared_collation` in `cat`.
pub(crate) fn declared_collation(cat: &crate::catalog::Catalog, table: u32, attnum: i16) -> Option<String> {
    let n = usize::try_from(attnum).ok()?.checked_sub(1)?;
    match cat.tables.get(&table) {
        Some(t) => t.columns.get(n)?.collation.clone(),
        None if table < crate::catalog::FIRST_USER_OID => crate::catalog::system::sys_column_collation(table, n + 1).map(str::to_string),
        // (A view that is written to, or that a rule or a trigger is of: a SELECT from one has what its query derives.)
        None => {
            cat.views.get(&table)?.collation(cat, n)
        }
    }
}

/// The collation the expression of an index's or a partition's key derives (`Binder::bind_key`).
#[derive(Clone, Debug, PartialEq)]
pub enum KeyCollation {
    /// The database's, or its type has none.
    Default,
    /// Of a string type whose columns' collations conflict: it has none.
    Conflict,
    /// Another one, by name.
    Of(String),
}

impl Coll {
    /// The collation as a column of a query's output carries it: implicit, and none when
    /// the inputs conflicted.
    pub(crate) fn implicit(self) -> Coll {
        match self {
            Coll::Explicit(c, _) => Coll::Implicit(c),
            Coll::Conflict(..) => Coll::None,
            c => c,
        }
    }

    pub(crate) fn merge(self, other: Coll) -> Result<Coll> {
        Ok(match (self, other) {
            (Coll::Explicit(a, _), Coll::Explicit(b, at)) if a != b => {
                return Err(ast::with_pos(
                    Error::new(
                        code::COLLATION_MISMATCH,
                        format!(
                            "collation mismatch between explicit collations \"{}\" and \"{}\"",
                            crate::types::collation::label(&a),
                            crate::types::collation::label(&b)
                        ),
                    ),
                    at,
                ));
            }
            (a @ Coll::Explicit(..), _) | (_, a @ Coll::Explicit(..)) => a,
            (c @ Coll::Conflict(..), _) | (_, c @ Coll::Conflict(..)) => c,
            // A non-default implicit collation beats the default one.
            (Coll::Implicit(a), Coll::Implicit(b)) if a == "default" => Coll::Implicit(b),
            (Coll::Implicit(a), Coll::Implicit(b)) if a != b && b != "default" => Coll::Conflict(a, b),
            (Coll::None, b) => b,
            (a, _) => a,
        })
    }
}

/// The error a function's statement fails with as it is planned, when the function is called: `plan` was made with the calling
/// statement, which doesn't look into it (`fold::first_error`). None too: nothing in it is a constant left to fold.
pub(crate) fn planning_error(plan: &std::sync::Arc<Plan>, folds: &[(Expr, Error)], ctx: &ExecCtx) -> Option<Error> {
    if folds.is_empty() && !fold::const_params(plan) {
        return None;
    }
    fold::first_error(&settled(plan), folds, ctx)
}

/// A statement's plan with the constants its empty relations keep for their readers settled
/// (`analyzejoins::settle_kept_cols`): every output of the statement is read.
fn settled(plan: &Plan) -> std::borrow::Cow<'_, Plan> {
    if !crate::sql::paths::analyzejoins::has_kept_cols(plan) {
        return std::borrow::Cow::Borrowed(plan);
    }
    let mut p = plan.clone();
    let all = vec![true; plan_width(plan)];
    crate::sql::paths::analyzejoins::settle_kept_cols(&mut p, &all);
    std::borrow::Cow::Owned(p)
}

/// CreateCommandName of a SELECT with locking clauses: by the first one's strength.
pub(crate) fn lock_tag(clauses: &[pb::Node]) -> Option<&'static str> {
    use pg_query::protobuf::LockClauseStrength as S;
    let Some(pg_query::NodeEnum::LockingClause(l)) = clauses.first().and_then(ast::inner) else {
        return None;
    };
    Some(match S::try_from(l.strength).unwrap_or(S::LcsForupdate) {
        S::LcsForkeyshare => "SELECT FOR KEY SHARE",
        S::LcsForshare => "SELECT FOR SHARE",
        S::LcsFornokeyupdate => "SELECT FOR NO KEY UPDATE",
        _ => "SELECT FOR UPDATE",
    })
}
