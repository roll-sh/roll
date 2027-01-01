//! What a table prescribes for the rows written to it (`TableRules`: defaults, CHECKs, domains, generated columns, index
//! expressions, triggers), kept bound for a session's next statements on it.
//!
//! PostgreSQL keeps a table's constraints parsed in its relation cache; here each statement that runs no kept plan bound them
//! anew, which for a table with CHECKs over functions was most of the work of an INSERT. They are kept under what a kept plan is
//! kept under (`session::litplan`), and stricter:
//! - only under the same catalog version, settings, search_path, role and row_security, compared where they are taken, and never in
//!   a transaction with DDL of its own, undone or not;
//! - only for a statement that is planned to run, as its own (`Binder::takes_rules`);
//! - bound by a binder of their own, which runs no function, and only if that leaves nothing else behind: it is taken apart field by
//!   field (`left`), and what is outside it is watched (`keepable`);
//! - nothing in them has an id that results are cached by, but for bare calls of PL/pgSQL functions and the like, which get new ones
//!   in each copy (`copy`);
//! - no answer about rights: whoever runs the statement is asked as ever. Row security isn't in them: each statement adds its own.
//!
//! Builds with assertions bind the rules the usual way at every use and compare.

use super::perms::Perms;
use super::{Binder, Level, SelectState};
use crate::catalog::planepoch::{self, Named};
use crate::catalog::{FIRST_USER_OID, Table};
use crate::error::Result;
use crate::exec::ExecCtx;
use crate::sql::expr::{DomainCoerce, Expr, FnShow, Subquery};
use crate::sql::plan::{BoundIndex, BoundTrigger, LeftCall, PartLevel, TableRules};
use std::collections::HashMap;
use std::sync::Arc;

/// A session keeps the rules of this many tables (then all go).
const MAX_TABLES: usize = 64;

/// What the rules are bound under.
#[derive(PartialEq)]
struct Env {
    version: u64,
    settings: u64,
    path: crate::catalog::names::RawPath,
    role: u32,
    row_security: bool,
}

enum Slot {
    /// A statement bound them once: the next one's are kept.
    Seen,
    /// They can't be kept.
    Not,
    Kept(Arc<Kept>),
}

/// What a statement finds for its table.
enum Found {
    Kept(Arc<Kept>),
    /// It binds the rules itself.
    Anew,
    /// They are to be kept now.
    Keep,
}

struct Kept {
    rules: TableRules,
    /// They have calls with ids (`bare_call`).
    calls: bool,
    left: Left,
    /// What their binding named (`planepoch::naming`): a plan that is kept depends on that too.
    named: Named,
}

/// What binding them leaves in a binder besides, which each statement that takes them gets.
#[derive(Debug, PartialEq)]
struct Left {
    /// `Perms::gen_funcs`: EXECUTE on them is asked by each statement.
    gen_funcs: Vec<u32>,
    /// `Binder::planned_in_analysis` went up by so many.
    planned: usize,
    /// `Binder::user_fn_loc`, `fn_args_used`.
    user_fn_loc: Option<i32>,
    fn_args_used: bool,
}

/// A session's.
#[derive(Default)]
pub struct KeptRules {
    env: Option<Env>,
    tables: HashMap<u32, Slot>,
    /// Statements that took kept ones, and why the last ones that aren't kept aren't (tests).
    pub uses: u64,
    pub why: String,
}

impl KeptRules {
    pub fn clear(&mut self) {
        (self.env, self.tables) = (None, HashMap::new());
    }
}

impl Binder<'_, '_> {
    /// `table_rules` of the table a statement writes: kept ones, if there are any for it.
    pub(super) fn statement_rules(&mut self, t: &Arc<Table>) -> Result<TableRules> {
        let Some(env) = self.takes_rules(t) else { return self.table_rules(t) };
        let store = &self.ctx.sess.kept_rules;
        let found = {
            let mut s = store.borrow_mut();
            if s.env.as_ref() != Some(&env) || s.tables.len() >= MAX_TABLES && !s.tables.contains_key(&t.oid) {
                s.tables.clear();
                s.env = Some(env);
            }
            match s.tables.get(&t.oid) {
                Some(Slot::Kept(k)) if Arc::ptr_eq(&k.rules.table, t) => Found::Kept(k.clone()),
                Some(Slot::Not) => Found::Anew,
                None => {
                    s.tables.insert(t.oid, Slot::Seen);
                    Found::Anew
                }
                Some(_) => Found::Keep,
            }
        };
        let kept = match found {
            Found::Kept(k) => k,
            Found::Anew => return self.table_rules(t),
            Found::Keep => match keepable(t, &self.cat, self.ctx) {
                // (Nothing ran that could have changed what they are kept under.)
                Ok(k) if store.borrow().env == self.takes_rules(t) => {
                    let k = Arc::new(k);
                    store.borrow_mut().tables.insert(t.oid, Slot::Kept(k.clone()));
                    k
                }
                Ok(_) => return self.table_rules(t),
                Err(why) => {
                    tracing::debug!(target: "pg_engine::kept_rules", table = %t.name, why, "a table's rules aren't kept");
                    let mut s = store.borrow_mut();
                    s.tables.insert(t.oid, Slot::Not);
                    s.why = why;
                    drop(s);
                    return self.table_rules(t);
                }
            },
        };
        store.borrow_mut().uses += 1;
        #[cfg(debug_assertions)]
        self.check_kept(t, &kept)?;
        let Left { gen_funcs, planned, user_fn_loc, fn_args_used } = &kept.left;
        self.needs_gen_funcs(gen_funcs.clone());
        self.planned_in_analysis += planned;
        self.user_fn_loc = self.user_fn_loc.or(*user_fn_loc);
        self.fn_args_used |= fn_args_used;
        planepoch::note_all(&kept.named);
        Ok(match kept.calls {
            true => copy(&kept.rules, self),
            false => kept.rules.clone(),
        })
    }

    /// The environment to take kept rules under, for a statement that may.
    fn takes_rules(&self, t: &Table) -> Option<Env> {
        let sess = self.ctx.sess;
        // (Being shown, stored, checked or followed through a rename, analyzed without being planned, read for its dependencies, or
        // bound for a row: none of these is a statement about to run. Nor may they have another's names, rights or literals.)
        let plain = !(self.deparse
            || self.unplanned
            || self.nothing_runs
            || self.skip_procs
            || self.defer_procs
            || self.creating
            || self.following
            || self.closed_bodies
            || self.as_written
            || self.for_a_row
            || self.persistent
            || self.rule_validate
            || self.bound_before
            || self.fmgr_call)
            && self.deps.is_none()
            && self.refs.is_none()
            && self.path.is_none()
            && self.read_as.is_none()
            && self.definer.is_none()
            && self.fn_levels.is_empty()
            && matches!(self.mode, super::decisions::Mode::Free);
        if !plain || t.oid < FIRST_USER_OID || t.temporary || self.cat.view.is_some() || sess.security_restricted() {
            return None;
        }
        let txn = self.ctx.txn.borrow();
        if txn.has_own_catalog() || !txn.reads_every_index() || txn.catalog_version() != self.cat.version {
            return None;
        }
        let settings = sess.settings.borrow();
        Some(Env {
            version: self.cat.version,
            settings: settings.generation(),
            path: sess.shared_search_path(),
            role: sess.current_role(&self.cat),
            row_security: settings.hot().row_security,
        })
    }

    /// The kept rules are those the statement's own binder makes now.
    #[cfg(debug_assertions)]
    fn check_kept(&mut self, t: &Arc<Table>, kept: &Kept) -> Result<()> {
        let none = Perms::new(self.ctx.bound(self.cat.version));
        let had = (std::mem::replace(&mut self.perms, none), std::mem::take(&mut self.planned_in_analysis), self.user_fn_loc.take(), std::mem::take(&mut self.fn_args_used));
        let (own, named) = planepoch::naming(|| self.table_rules(t));
        let perms = std::mem::replace(&mut self.perms, had.0);
        let gen_funcs = asked(perms).unwrap_or_else(|what| panic!("binding the rules of {}: {what}", t.name));
        let left = Left { gen_funcs, planned: self.planned_in_analysis, user_fn_loc: self.user_fn_loc, fn_args_used: self.fn_args_used };
        (self.planned_in_analysis, self.user_fn_loc, self.fn_args_used) = (had.1, had.2, had.3);
        let own = own?;
        assert_eq!((&named, &left), (&kept.named, &kept.left), "what binding the kept rules of {} leaves", t.name);
        let (a, b) = (text(&kept.rules), text(&own));
        assert!(a == b, "kept rules of {}:\n{a}\nbound now:\n{b}", t.name);
        Ok(())
    }
}

/// The rules of `t` over `cat`, bound by a binder of their own; or why they can't be kept: binding them leaves something else behind,
/// would run a function, or fails.
fn keepable(t: &Arc<Table>, cat: &Arc<crate::catalog::Catalog>, ctx: &ExecCtx) -> std::result::Result<Kept, String> {
    let at = ctx.notices.borrow().len();
    let now = (ctx.checks_now.borrow().len(), ctx.domains_now.borrow().len());
    let session = crate::types::datetime::read_by_session();
    let mut b = Binder::new(ctx, Vec::new());
    if b.cat.version != cat.version {
        return Err("another catalog".into());
    }
    // (What planning runs, and what it evaluates of an SQL function, is left as a call instead: `left_calls` says so.)
    (b.skip_procs, b.merges_calls) = (true, true);
    let ((rules, reads), named) = planepoch::naming(|| crate::exec::collected_notices(|| crate::sql::literals::recording(|| b.table_rules(t))));
    if ctx.notices.borrow().len() > at {
        ctx.notices.borrow_mut().truncate(at);
        return Err("a notice".into());
    }
    if !reads.is_empty() || crate::types::datetime::read_by_session() != session {
        return Err("the clock, a setting or a size read".into());
    }
    if (ctx.checks_now.borrow().len(), ctx.domains_now.borrow().len()) != now {
        return Err("an execution's own".into());
    }
    let rules = rules.map_err(|e| format!("an error: {}", e.message))?;
    let left = left(b)?;
    let calls = ids(&rules)?;
    Ok(Kept { rules, calls, left, named })
}

/// What binder `b` has besides the rules it bound; or the names of the other fields that aren't as in a new binder.
/// (Without `..`: a field added later has to be decided about here.)
fn left(b: Binder) -> std::result::Result<Left, String> {
    let Binder {
        ctx: _,
        bound_before,
        path,
        creating,
        bound_names: _,
        read_as,
        cat: _,
        params,
        unknown_params,
        param_domains,
        levels,
        ctes,
        cte_levels,
        future_ctes,
        fn_levels,
        transitions,
        lit_locs: _,
        unmatched,
        const_colls,
        sub_colls,
        sub_field_colls,
        case_test_coll,
        sub_domains,
        sublink_nodes,
        natural_using,
        join_inner,
        keep_unknown,
        want_sys,
        deparse,
        mutable_default,
        defer_plan,
        lock_pending,
        perms,
        expanded,
        check_as,
        target_read,
        target_refs,
        target_noted,
        own_target,
        view_roles,
        view_texts,
        definer,
        rls_stack,
        view_stack,
        written_views,
        ruled,
        hidden_rtes,
        rel_vars,
        lateral_vars,
        whole_var_ref,
        no_params,
        unplanned,
        unscanned,
        arm_limit,
        from_lens,
        setop_leaves,
        setop_coerced,
        defer_level,
        deferred,
        defer_top,
        top_step,
        planned_in_analysis,
        unplanned_subs,
        defer_fold,
        defer_procs,
        skip_procs: _,
        nothing_runs,
        call_row,
        procs,
        proc_memo,
        from_stmt,
        outer_reads,
        fold_err,
        agg_refs,
        sql_fn_statement,
        persistent,
        insert_locs,
        insert_domains,
        fmgr_call,
        param_consts,
        kept_casts,
        keep_site,
        as_planned,
        where_site,
        unreachable,
        in_merge,
        in_conflict,
        merge_action,
        dml_inh,
        user_fn_loc,
        fold_args,
        fn_args_used,
        caller_vars_used,
        inline_body,
        expr_top,
        inlining,
        bodies,
        cte_refs,
        fn_perms,
        fn_folds,
        known_folds,
        deps,
        rowtype_deps,
        view_rowtypes,
        view_raised,
        rule_src,
        rule_events,
        rule_target,
        written_through,
        rule_validate,
        view_lock,
        pushed_lock,
        view_events,
        refs,
        next_id: _,
        cur_rtindex,
        last_rt_flat,
        last_written,
        last_hash_keys,
        qual_root,
        cols_read,
        late_exists,
        mode,
        closed_bodies,
        following,
        own_scopes,
        open_domains,
        late_domain,
        for_a_row,
        ran_body,
        as_written,
        in_check,
        left_calls,
        merges_calls: _,
        text_at,
        body_here,
        body_later,
        stale_rows,
        rows_of,
        op_scope,
        stored_call,
    } = b;
    // (`cat`, `ctx`: given. `next_id` goes up for calls that are inlined too: `ids` looks for those that stayed. `bound_names` is a cache of the
    // path's. `lit_locs` says where string literals stood by their addresses, for errors as they take a type, which those of a bound rule have.
    // `skip_procs` and `merges_calls` were set for it.)
    let clean = [
        ("bound_before", !bound_before),
        ("path", path.is_none()),
        ("creating", !creating),
        ("read_as", read_as.is_none()),
        ("params", params.is_empty()),
        ("unknown_params", unknown_params.is_empty()),
        ("param_domains", param_domains.is_empty()),
        ("levels", levels.len() == 1 && levels.iter().all(|l| level(l).is_ok())),
        ("ctes", ctes.is_empty()),
        ("cte_levels", cte_levels.is_empty()),
        ("future_ctes", future_ctes.is_empty()),
        ("fn_levels", fn_levels.is_empty()),
        ("transitions", transitions == super::Transitions::Unseen),
        ("unmatched", unmatched.is_none()),
        ("const_colls", const_colls.is_empty()),
        ("sub_colls", sub_colls.is_empty()),
        ("sub_field_colls", sub_field_colls.is_empty()),
        ("case_test_coll", case_test_coll.is_none()),
        ("sub_domains", sub_domains.is_empty()),
        ("sublink_nodes", sublink_nodes.is_empty()),
        ("natural_using", natural_using.is_empty()),
        ("join_inner", join_inner.is_empty()),
        ("keep_unknown", !keep_unknown),
        ("want_sys", !want_sys),
        ("deparse", !deparse),
        ("mutable_default", !mutable_default),
        ("defer_plan", defer_plan.borrow().is_empty()),
        ("lock_pending", lock_pending.is_none()),
        ("expanded", !expanded),
        ("check_as", check_as.is_none()),
        ("target_read", !target_read),
        ("target_refs", target_refs.is_none()),
        ("target_noted", !target_noted),
        ("own_target", own_target == (false, Vec::new())),
        ("view_roles", view_roles.is_empty()),
        ("view_texts", view_texts.is_empty()),
        ("definer", definer.is_none()),
        ("rls_stack", rls_stack.is_empty()),
        ("view_stack", view_stack.is_empty()),
        ("written_views", written_views.is_empty()),
        ("ruled", ruled.is_empty()),
        ("hidden_rtes", hidden_rtes == 0),
        ("rel_vars", rel_vars.is_empty()),
        ("lateral_vars", lateral_vars.is_empty()),
        ("whole_var_ref", !whole_var_ref),
        ("no_params", !no_params),
        ("unplanned", !unplanned),
        ("unscanned", unscanned == 0),
        ("arm_limit", arm_limit.is_none()),
        ("from_lens", from_lens.is_empty()),
        ("setop_leaves", setop_leaves.is_none()),
        ("setop_coerced", !setop_coerced),
        ("defer_level", defer_level.is_none()),
        ("deferred", !deferred),
        ("defer_top", defer_top.is_none()),
        ("top_step", top_step.is_none()),
        ("unplanned_subs", unplanned_subs.is_empty()),
        ("defer_fold", !defer_fold),
        ("defer_procs", !defer_procs),
        ("nothing_runs", !nothing_runs),
        ("call_row", call_row == Default::default()),
        ("procs", !procs.folded && !procs.deferred && !procs.ends && procs.calls.is_none()),
        ("proc_memo", proc_memo.is_none()),
        ("from_stmt", from_stmt.is_none()),
        ("outer_reads", outer_reads.is_none()),
        ("fold_err", fold_err.is_none()),
        ("agg_refs", agg_refs.is_none()),
        ("sql_fn_statement", !sql_fn_statement),
        ("persistent", !persistent),
        ("insert_locs", insert_locs.is_empty()),
        ("insert_domains", insert_domains.is_empty()),
        ("fmgr_call", !fmgr_call),
        ("param_consts", !param_consts),
        ("kept_casts", !kept_casts),
        ("keep_site", !keep_site),
        ("as_planned", !as_planned),
        ("where_site", matches!(where_site, super::custom::Sites::None)),
        ("unreachable", unreachable.is_empty()),
        ("in_merge", !in_merge),
        ("in_conflict", !in_conflict),
        ("merge_action", merge_action.is_none()),
        ("dml_inh", !dml_inh),
        ("fold_args", !fold_args),
        ("caller_vars_used", !caller_vars_used),
        ("inline_body", !inline_body),
        ("expr_top", expr_top == usize::MAX),
        ("inlining", inlining.is_empty()),
        ("bodies", bodies.is_empty()),
        ("cte_refs", cte_refs.is_none()),
        ("fn_perms", fn_perms.is_none()),
        ("fn_folds", fn_folds.is_none()),
        ("known_folds", known_folds.is_empty()),
        ("deps", deps.is_none()),
        ("rowtype_deps", rowtype_deps.is_empty()),
        ("view_rowtypes", view_rowtypes.is_none()),
        ("view_raised", view_raised.is_empty()),
        ("rule_src", rule_src.is_none()),
        ("rule_events", rule_events.is_empty()),
        ("rule_target", rule_target.is_none()),
        ("written_through", written_through.is_empty()),
        ("rule_validate", !rule_validate),
        ("view_lock", !view_lock),
        ("pushed_lock", pushed_lock.is_none()),
        ("view_events", view_events == 0),
        ("refs", refs.is_none()),
        ("cur_rtindex", cur_rtindex == 0),
        ("last_rt_flat", last_rt_flat == 0),
        ("last_written", last_written == Default::default()),
        ("last_hash_keys", last_hash_keys.is_none()),
        ("qual_root", !qual_root),
        ("cols_read", cols_read.is_none()),
        ("late_exists", late_exists.is_empty()),
        ("mode", matches!(mode, super::decisions::Mode::Free)),
        ("closed_bodies", !closed_bodies),
        ("following", !following),
        ("own_scopes", !own_scopes),
        ("open_domains", open_domains.is_empty()),
        ("late_domain", late_domain.is_none()),
        ("for_a_row", !for_a_row),
        ("ran_body", !ran_body),
        ("as_written", !as_written),
        ("in_check", !in_check),
        ("left_calls", left_calls.is_empty()),
        ("text_at", text_at == 0),
        ("body_here", !body_here),
        ("body_later", !body_later),
        ("stale_rows", stale_rows.is_empty()),
        ("rows_of", rows_of.is_none()),
        ("op_scope", op_scope == super::OpScope::Path),
        ("stored_call", !stored_call),
    ];
    let not: Vec<&str> = clean.iter().filter(|c| !c.1).map(|c| c.0).collect();
    match not.is_empty() {
        false => Err(format!("left in the binder: {}", not.join(", "))),
        true => Ok(Left { gen_funcs: asked(perms)?, planned: planned_in_analysis, user_fn_loc, fn_args_used }),
    }
}


/// What `table_rules` leaves in the `Perms` of a binder that had none: the functions of generated columns, which the statement asks
/// EXECUTE for (`needs_gen_funcs`). Anything else would have to be handed on too: whatever is added to `Perms` is decided about here.
fn asked(perms: Perms) -> std::result::Result<Vec<u32>, String> {
    // (`over`: what it was bound over.)
    let Perms { rels, funcs, call_marks, gen_funcs, locks, unread, named_locks, command, row_mark, temporary, scanned, scans, modifying_cte, over: _, folds } = perms;
    let clean = [
        ("rels", rels.is_empty()),
        ("call_marks", call_marks.is_empty()),
        ("gen_funcs", gen_funcs.is_empty()),
        ("locks", locks.is_empty()),
        ("unread", unread.is_empty()),
        ("named_locks", named_locks == 0),
        ("command", command.is_none()),
        ("row_mark", row_mark.is_none()),
        ("temporary", !temporary),
        ("scanned", scanned.is_empty()),
        ("scans", scans.is_empty()),
        ("modifying_cte", !modifying_cte),
        ("folds", folds.is_empty()),
    ];
    let not: Vec<&str> = clean.iter().filter(|c| !c.1).map(|c| c.0).collect();
    match not.is_empty() {
        true => Ok(funcs),
        false => Err(format!("left in its perms: {}", not.join(", "))),
    }
}

/// Likewise of a query level.
fn level(x: &Level) -> std::result::Result<(), &'static str> {
    let Level { scope, params, st, clause, barrier, fn_args, param_colls, pl_vars, fn_name, fn_quals, fn_aliases, var_conflict, inline_args, rt_len, pullups, sublinks, rt_flat, reads, on_reads, written, hash_keys } = x;
    let clean = [
        ("scope", scope.rels.is_empty()),
        ("params", params.is_empty()),
        ("st", state(st).is_ok()),
        ("clause", *clause == Level::new().clause),
        ("barrier", !*barrier),
        ("fn_args", fn_args.is_none()),
        ("param_colls", param_colls.is_none()),
        ("pl_vars", pl_vars.is_empty()),
        ("fn_name", fn_name.is_empty()),
        ("fn_quals", fn_quals.is_empty()),
        ("fn_aliases", fn_aliases.is_empty()),
        ("var_conflict", var_conflict.is_none()),
        ("inline_args", !*inline_args),
        ("rt_len", *rt_len == 0),
        ("pullups", pullups.is_empty()),
        ("sublinks", sublinks.is_empty()),
        ("rt_flat", *rt_flat == 0),
        ("reads", *reads == 0),
        ("on_reads", *on_reads == 0),
        ("written", *written == Default::default()),
        ("hash_keys", hash_keys.is_none()),
    ];
    clean.iter().find(|c| !c.1).map_or(Ok(()), |c| Err(c.0))
}

/// Likewise of a query level its state.
fn state(x: &SelectState) -> std::result::Result<(), &'static str> {
    let SelectState { as_written, aggs, windows, srfs, named_windows, used_windows, window_defs, window_of, in_agg, pass_marks, pass_depth, sub_params, in_window, srf_banned, group_exprs, group_targets, group_literal, group_text, grouping_sets, self_ref, agg_loc, group_srfs } = x;
    let clean = [
        ("as_written", !*as_written),
        ("aggs", aggs.is_empty()),
        ("windows", windows.is_empty()),
        ("srfs", srfs.is_empty()),
        ("named_windows", named_windows.is_empty()),
        ("used_windows", used_windows.is_empty()),
        ("window_defs", window_defs.is_empty()),
        ("window_of", *window_of == 0),
        ("in_agg", !*in_agg),
        ("pass_marks", pass_marks.is_empty()),
        ("pass_depth", *pass_depth == 0),
        ("sub_params", sub_params.is_empty()),
        ("in_window", !*in_window),
        ("srf_banned", srf_banned.is_none()),
        ("group_exprs", group_exprs.is_empty()),
        ("group_targets", group_targets.is_empty()),
        ("group_literal", group_literal.is_empty()),
        ("group_text", group_text.is_empty()),
        ("grouping_sets", !*grouping_sets),
        ("self_ref", !*self_ref),
        ("agg_loc", agg_loc.is_none()),
        ("group_srfs", *group_srfs == 0),
    ];
    clean.iter().find(|c| !c.1).map_or(Ok(()), |c| Err(c.0))
}

/// The expressions of `rules`: those a copy has for itself, and those it shares. (Without `..`, as `left`.)
fn exprs(rules: &TableRules) -> std::result::Result<(Vec<&Expr>, Vec<&Expr>), &'static str> {
    let TableRules {
        table: _,
        defaults,
        late,
        late_domains,
        untouched,
        generated,
        checks,
        checks_anew,
        left_calls,
        checks_epoch: _,
        indexes,
        unbuilt: _,
        domain_checks,
        triggers,
        rls_checks,
        view,
        view_checks,
        part_check,
    } = rules;
    if !late.is_empty() || !late_domains.is_empty() {
        return Err("a definition that can't be bound");
    }
    if checks_anew.contains(&crate::sql::plan::Anew::Bind) {
        return Err("a CHECK each execution binds");
    }
    if *view || !untouched.is_empty() || !rls_checks.is_empty() || !view_checks.is_empty() {
        return Err("a statement's own");
    }
    if indexes.iter().any(|i| i.as_owner) {
        return Err("an owner's operation");
    }
    let mut own: Vec<&Expr> = defaults.iter().chain(generated).flatten().collect();
    own.extend(checks.iter().map(|c| &c.1).chain(left_calls.iter().map(|c| &c.e)));
    for BoundIndex { index: _, keys, predicate, constraint: _, colls: _, by_class: _, col_list: _, as_owner: _ } in indexes {
        own.extend(keys.iter().chain(predicate));
    }
    for BoundTrigger { trig: _, func: _, when, ri: _ } in triggers {
        own.extend(when);
    }
    let mut shared = Vec::new();
    for PartLevel { parent: _, strategy: _, key, types: _, bound: _, siblings: _, colls: _, ops: _, unhashable: _, old_order: _, raw } in part_check.iter().flat_map(|p| p.iter()) {
        if raw.is_some() {
            return Err("a partition key with a support function of a user's");
        }
        shared.extend(key);
    }
    domain_checks.iter().flatten().for_each(|d| domain_exprs(d, &mut shared));
    Ok((own, shared))
}

fn domain_exprs<'a>(d: &'a DomainCoerce, out: &mut Vec<&'a Expr>) {
    out.extend(d.checks.iter().map(|c| &c.1));
    d.base.iter().chain(d.fields.iter().map(|f| &f.1)).for_each(|d| domain_exprs(d, out));
}

/// Whether there are bare calls in `rules`, whose copies get new ids; an error if anything else has an id that results are cached by.
fn ids(rules: &TableRules) -> std::result::Result<bool, &'static str> {
    // (Calls may be in it, and are found; else there is none.)
    fn look(e: &Expr, calls: Option<&mut bool>) -> bool {
        let (may, mut ok, mut found) = (calls.is_some(), true, false);
        e.walk(&mut |x| match x {
            Expr::Subquery(s) => {
                found = true;
                ok &= may && bare_call(s);
            }
            Expr::CoerceToDomain(_, d) => {
                let mut of = Vec::new();
                domain_exprs(d, &mut of);
                ok &= of.iter().all(|e| look(e, None));
            }
            _ => {}
        });
        calls.into_iter().for_each(|c| *c |= found);
        ok
    }
    let (own, shared) = exprs(rules)?;
    let mut calls = false;
    match own.iter().all(|e| look(e, Some(&mut calls))) && shared.iter().all(|e| look(e, None)) {
        true => Ok(calls),
        false => Err("a sub-select or a call with a plan of its own"),
    }
}

/// A call that runs its function, PL/pgSQL or native code (`Plan::PlCall`), with nothing else below it: no id and no plan. (Its
/// arguments are expressions of the rules, met by themselves.)
fn bare_call(s: &Subquery) -> bool {
    use crate::sql::plan::Plan;
    fn plain(p: &Plan) -> bool {
        let simple = |e: &Expr| {
            let mut ok = true;
            e.walk(&mut |x| ok &= !matches!(x, Expr::Subquery(_)));
            ok
        };
        match p {
            Plan::PlCall { args, scan: false, .. } => args.iter().all(simple),
            Plan::Project { input, exprs } => exprs.iter().all(simple) && plain(input),
            Plan::Limit { input, .. } => plain(input),
            _ => false,
        }
    }
    s.call.is_some() && s.left.is_empty() && s.ops.is_empty() && plain(&s.plan)
}

/// A statement's own copy: each call with a new id, the same one wherever that call stands (a CHECK and `left_calls`), and with an
/// estimate of its own.
fn copy(rules: &TableRules, b: &mut Binder) -> TableRules {
    let mut r = rules.clone();
    let mut new: HashMap<usize, usize> = HashMap::new();
    let mut renew = |e: &mut Expr| {
        let made = std::mem::replace(e, Expr::bool(false)).transform(&mut |x| {
            Ok(match x {
                Expr::Subquery(mut s) => {
                    s.id = *new.entry(s.id).or_insert_with(|| b.fresh_id());
                    s.call = s.call.map(|c| {
                        let FnShow { def, nargs, inline, cost, pgss, est: _, oper, gates: _ } = &*c;
                        let (def, pgss) = (def.clone(), pgss.clone());
                        Arc::new(FnShow { def, nargs: *nargs, inline: *inline, cost: *cost, pgss, est: Default::default(), oper: *oper, gates: Default::default() })
                    });
                    Expr::Subquery(s)
                }
                x => x,
            })
        });
        *e = made.expect("nothing fails in it");
    };
    r.defaults.iter_mut().chain(&mut r.generated).flatten().for_each(&mut renew);
    r.checks.iter_mut().for_each(|c| renew(&mut c.1));
    r.left_calls.iter_mut().for_each(|LeftCall { e, .. }| renew(e));
    r.indexes.iter_mut().flat_map(|i| i.keys.iter_mut().chain(&mut i.predicate)).for_each(&mut renew);
    r.triggers.iter_mut().filter_map(|t| t.when.as_mut()).for_each(&mut renew);
    r
}

/// The rules as text, to compare two bindings: ids by the order they come in. (All of them, without `..`; of what is the catalog's, its
/// oid.)
#[cfg(debug_assertions)]
fn text(r: &TableRules) -> String {
    use std::fmt::Write;
    let TableRules {
        table,
        defaults,
        late,
        late_domains,
        untouched,
        generated,
        checks,
        checks_anew,
        left_calls,
        checks_epoch,
        indexes,
        unbuilt,
        domain_checks,
        triggers,
        rls_checks,
        view,
        view_checks,
        part_check,
    } = r;
    let mut out = format!("{} {defaults:?} {generated:?} {checks:?} {checks_anew:?} {left_calls:?} {checks_epoch} {domain_checks:?} {view} {untouched:?}", table.oid);
    let _ = write!(out, " {} {} {} {view_checks:?}", late.len(), late_domains.len(), rls_checks.len());
    for (index, cols) in unbuilt {
        let _ = write!(out, " unbuilt {} {cols:?}", index.oid);
    }
    // (`col_list` is filled when it is asked for, from the others.)
    for BoundIndex { index, keys, predicate, constraint, colls, by_class, col_list: _, as_owner } in indexes {
        let by_class: Option<Vec<bool>> = by_class.as_ref().map(|c| c.iter().map(Option::is_some).collect());
        let _ = write!(out, " index {} {keys:?} {predicate:?} {constraint:?} {colls:?} {by_class:?} {as_owner}", index.oid);
    }
    for BoundTrigger { trig, func, when, ri } in triggers {
        let _ = write!(out, " trigger {} {} {when:?} {ri:?}", trig.oid, func.oid);
    }
    for PartLevel { parent, strategy, key, types, bound, siblings, colls, ops, unhashable, old_order, raw } in part_check.iter().flat_map(|p| p.iter()) {
        let colls: Vec<bool> = colls.iter().map(Option::is_some).collect();
        let _ = write!(out, " part {} {strategy:?} {key:?} {types:?} {bound:?} {siblings:?} {colls:?} {ops:?} {unhashable:?} {old_order} {}", parent.oid, raw.is_some());
    }
    crate::session::litplan::renumbered(&out)
}
