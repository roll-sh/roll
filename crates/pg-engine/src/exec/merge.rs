//! MERGE: each row of the source joined with the target runs the first WHEN clause that
//! applies to it (MATCHED, NOT MATCHED BY SOURCE, NOT MATCHED [BY TARGET]) and whose
//! condition holds, through the same row paths as INSERT / UPDATE / DELETE.

use super::dml::{
    Inserted, Owner, delete_row, insert_new, insert_routed, key_of, move_row, new_row,
    partition_ok, update_row_rls,
};
use super::scan::{Locked, NUM_SYS_COLS, Xltw, data_key, decode_table_row, sys_values};
use super::trigger::{self, AfterRow};
use super::{BoxNode, ExecCtx, Node, Row, eval_all};
use crate::catalog::trigger_type as tt;
use crate::error::{Error, Result, code};
use crate::sql::expr::{Expr, eval, eval_bool};
use crate::sql::plan::{MergeCmd, MergePlan, MergeWhen, RlsCheck, RowMark, Wait};
use crate::txn::locks::RowLockMode;
use crate::types::Value;
use std::collections::HashSet;

/// Whether column `at` of `p`'s rows is of the outer side of the full join below it (None: there is none).
fn full_join_over(p: &crate::sql::plan::Plan, at: usize) -> Option<bool> {
    use crate::sql::{expr::Expr, plan::{JoinKind, Plan}};
    match p {
        Plan::Join { kind: JoinKind::Full, nleft, .. } => Some(at < *nleft),
        Plan::Project { input, exprs } => match exprs.get(at)? {
            Expr::Col(c, _) => full_join_over(input, *c),
            _ => None,
        },
        Plan::Filter { input, .. } | Plan::Context { input, .. } => full_join_over(input, at),
        _ => None,
    }
}

/// Whether asking `c` again for the same row can be seen, or say something else: a sub-select in it, or a volatile function.
fn asks_anew(c: &crate::sql::expr::Expr) -> bool {
    let mut any = c.is_volatile();
    c.walk(&mut |x| any = any || matches!(x, crate::sql::expr::Expr::Subquery(_)));
    any
}

pub struct MergeNode {
    plan: Box<MergePlan>,
    /// The source joined with the target, read one row at a time (ExecMerge per tuple): each
    /// row's action, with its row triggers, runs before the next row is fetched. The join reads
    /// the target through the statement's snapshot, so it doesn't see what the actions write.
    source: BoxNode,
    /// Target rows updated or deleted so far (by their key in the join).
    touched: HashSet<Vec<u8>>,
    /// AFTER ROW events in the order the rows changed: of the target, an inheritance child
    /// or a partition rows were routed to.
    ordered: Vec<(Owner, AfterRow)>,
    /// The rows for the target's transition tables (as its rows).
    captured: Vec<AfterRow>,
    /// The target's triggers read transition tables.
    trans: bool,
    events: Vec<u16>,
    update_cols: Vec<usize>,
    /// The target's columns its actions assign: what a failing row's description may show.
    assigned: Vec<usize>,
    done: bool,
    /// A joined row whose target a concurrent update made no longer match, waiting for its
    /// WHEN NOT MATCHED [BY TARGET] action after the target's NOT MATCHED BY SOURCE one.
    pending: Option<Row>,
    /// With WHEN NOT MATCHED BY SOURCE its own copy of the join's condition, where its asking can be seen (ri_MergeJoinCondition): asked when a joined
    /// row comes, before any wait, and again after one, with the rows its sub-plans have.
    own_cond: Option<Expr>,
}

/// `e` with sub-plans of its own: what they keep is kept apart from what the join's condition, which it is a copy of, does. An EXISTS runs by row there
/// but with a RETURNING: a ModifyTable without one gives no rows, so fix_alternative_subplan takes it to be asked no times.
fn own_copy(e: &Expr, returning: bool) -> Result<Expr> {
    e.clone().transform(&mut |x| {
        Ok(match x {
            Expr::Subquery(mut s) => {
                crate::sql::paths::make_subquery_copy(&mut s);
                s.hashed = s.hashed.filter(|_| returning);
                // (Nothing of it is made a join.)
                s.joined = crate::sql::expr::Joined::No;
                Expr::Subquery(s)
            }
            x => x,
        })
    })
}

impl MergeNode {
    pub fn new(plan: Box<MergePlan>, ctx: &ExecCtx) -> Result<Self> {
        ctx.txn.borrow_mut().output_cid();
        // CheckValidResultRel: each UPDATE / DELETE action, on the target and its members.
        if !plan.rules.view {
            use crate::catalog::pubsub::RiCmd;
            let tables = std::iter::once(&plan.rules.table)
                .chain(plan.members.iter().map(|m| &m.rules.table));
            for t in tables {
                // (A foreign table among them: no MERGE, whatever the wrapper. Not when a
                // constant false join condition leaves only the dummy root result relation.)
                let excluded = matches!(
                    &plan.join_cond,
                    Some(crate::sql::expr::Expr::Const(crate::types::Value::Bool(false) | crate::types::Value::Null, _))
                );
                if t.foreign.is_some() && !excluded {
                    return Err(crate::error::Error::new(
                        crate::error::code::FEATURE_NOT_SUPPORTED,
                        format!("cannot execute MERGE on relation \"{}\"", t.name),
                    )
                    .detail("This operation is not supported for foreign tables."));
                }
                for a in &plan.actions {
                    let cmd = match a.cmd {
                        crate::sql::plan::MergeCmd::Update { .. } => RiCmd::Update,
                        crate::sql::plan::MergeCmd::Delete { .. } => RiCmd::Delete,
                        _ => continue,
                    };
                    super::dml::check_replica_identity(t, cmd, ctx)?;
                }
            }
        }
        let events = plan.events();
        let update_cols = plan.update_cols();
        for e in &events {
            trigger::statement(
                &plan.rules.triggers,
                &plan.rules.table,
                true,
                *e,
                if *e == tt::UPDATE { &update_cols } else { &[] },
                ctx,
            )?;
        }
        let trans = !plan.rules.view
            && events
                .iter()
                .any(|e| super::dml::reads_transition(&plan.rules.triggers, *e));
        let source = super::nodes::open(&plan.source, ctx)?;
        let mut assigned = update_cols.clone();
        for a in &plan.actions {
            if let MergeCmd::Insert { target, .. } = &a.cmd {
                assigned.extend(target);
            }
        }
        Ok(MergeNode {
            plan,
            source,
            touched: HashSet::new(),
            ordered: Vec::new(),
            captured: Vec::new(),
            trans,
            events,
            update_cols,
            assigned,
            done: false,
            own_cond: None,
            pending: None,
        })
    }

    /// Run the WHEN clause that applies to one joined row; the RETURNING row if it did
    /// something and the statement has RETURNING.
    fn merge_row(&mut self, mut row: Row, ctx: &ExecCtx) -> Result<Option<Row>> {
        let p = &self.plan;
        let rules = &p.rules;
        let t = rules.table.clone();
        let n = t.columns.len();
        let off = p.target;
        let kpos = off + n;
        let mut has_source = p.source_flag.is_none_or(|f| row[f] == Value::Bool(true));
        let mut has_target = !row[kpos].is_null();
        // (ExecMergeMatched: with WHEN NOT MATCHED BY SOURCE a joined row is matched if the ON condition, asked once more, says so. It has
        // sub-plans of its own, run now, before any wait: a recheck asks them with the rows they have.)
        if has_source
            && has_target
            && p.actions.iter().any(|a| a.when == MergeWhen::NotMatchedBySource && !matches!(a.cmd, MergeCmd::Nothing))
            && let Some(c) = p.join_cond.as_ref().filter(|c| asks_anew(c))
        {
            if self.own_cond.is_none() {
                self.own_cond = Some(own_copy(c, !p.returning.is_empty())?);
            }
            has_source = self.own_cond.as_ref().map_or(Ok(true), |c| eval_bool(c, &row, ctx))?;
        }
        let mut locked = false;
        // A row of an inheritance child: (member, its full row).
        let member = match row.get(kpos + 1 + crate::exec::scan::NUM_SYS_COLS - 1) {
            Some(Value::Oid(o)) if has_target && p.sys && *o != t.oid => {
                p.members.iter().position(|m| m.rules.table.oid == *o)
            }
            _ => None,
        };
        let mut child_old: Option<Row> = None;
        // (What was asked before a wait for the row: its policies, `asked`; its new version, and whether that was checked. All of it
        // stands if the row is still the same after the wait.)
        let (mut asked, mut ahead) = (false, None::<(Row, Option<RowLockMode>)>);
        // (Its system columns too, after its own, where a policy reads them.)
        let with_sys = |r: &Row, row: &Row| -> Row {
            match p.sys {
                true => r.iter().chain(&row[kpos + 1..kpos + 1 + NUM_SYS_COLS]).cloned().collect(),
                false => r.clone(),
            }
        };
        loop {
            let when = match (has_target, has_source) {
                (true, true) => MergeWhen::Matched,
                (true, false) => MergeWhen::NotMatchedBySource,
                (false, true) => MergeWhen::NotMatchedByTarget,
                (false, false) => return Ok(None),
            };
            let mut chosen = None;
            for a in p.actions.iter().filter(|a| a.when == when) {
                if match &a.cond {
                    Some(c) => eval_bool(c, &row, ctx)?,
                    None => true,
                } {
                    chosen = Some(a);
                    break;
                }
            }
            let Some(action) = chosen else {
                return Ok(None);
            };
            let ai = p
                .actions
                .iter()
                .position(|a| std::ptr::eq(a, action))
                .expect("an action");
            match &action.cmd {
                MergeCmd::Nothing => return Ok(None),
                MergeCmd::Insert {
                    target,
                    values,
                    rls_new,
                } => {
                    let src = eval_all(values, &row, ctx)?;
                    if let Some(routing) = p.route.clone() {
                        let new = new_row(rules, target, src, ctx)?;
                        let mut routed = Vec::new();
                        let r = insert_routed(&routing, super::dml::RowRls::of(rls_new), new, &mut routed, ctx);
                        self.ordered
                            .extend(routed.into_iter().map(|(k, a)| (Owner::Leaf(k), a)));
                        let Some((leaf, stored, key)) = r? else {
                            return Ok(None);
                        };
                        if self.trans {
                            self.captured.push(AfterRow {
                                event: tt::INSERT,
                                new: Some(stored.clone()),
                                ..Default::default()
                            });
                        }
                        crate::exec::dml::check_view_options(rules, &stored, (super::dml::leaf_of(&routing, leaf, ctx).rules.table.oid, &key), ctx)?;
                        ctx.processed.set(ctx.processed.get() + 1);
                        return self.returning(
                            row,
                            stored,
                            &key,
                            super::dml::leaf_of(&routing, leaf, ctx).rules.table.oid,
                            "INSERT",
                            ctx,
                        );
                    }
                    let mut queued = Vec::new();
                    let r = insert_new(rules, target, src, super::dml::RowRls::of(rls_new), None, &mut queued, ctx);
                    self.ordered
                        .extend(queued.into_iter().map(|a| (Owner::Root, a)));
                    return match r? {
                        Inserted::Stored(new, key) => {
                            if self.trans {
                                self.captured.push(AfterRow {
                                    event: tt::INSERT,
                                    new: Some(new.clone()),
                                    ..Default::default()
                                });
                            }
                            ctx.processed.set(ctx.processed.get() + 1);
                            self.returning(row, new, &key, t.oid, "INSERT", ctx)
                        }
                        _ => Ok(None),
                    };
                }
                MergeCmd::Update { .. } | MergeCmd::Delete { .. } => {}
            }
            let update = matches!(action.cmd, MergeCmd::Update { .. });
            if rules.view {
                // INSTEAD OF triggers do the work.
                let old: Row = row[off..off + n].to_vec();
                let (event, new) = match &action.cmd {
                    MergeCmd::Update { sets, .. } => {
                        let mut new = old.clone();
                        super::dml::assign(&mut new, sets, &row, ctx)?;
                        (tt::UPDATE, Some(new))
                    }
                    _ => (tt::DELETE, None),
                };
                let Some(stored) =
                    trigger::instead(&rules.triggers, &t, event, Some(&old), new, ctx)?
                else {
                    return Ok(None);
                };
                if update {
                    super::dml::check_view_options(rules, &stored, (t.oid, &[]), ctx)?;
                }
                ctx.processed.set(ctx.processed.get() + 1);
                return self.returning(
                    row,
                    if update { stored } else { old },
                    &[],
                    t.oid,
                    if update { "UPDATE" } else { "DELETE" },
                    ctx,
                );
            }
            // A child's row is changed in its own table, with its own rules.
            let (rules, t, cmd) = match member {
                Some(m) => (
                    &p.members[m].rules,
                    p.members[m].rules.table.clone(),
                    &p.members[m].cmds[ai],
                ),
                None => (rules, t.clone(), &action.cmd),
            };
            let dkey = key_of(&row[kpos])?;
            if self.touched.contains(&dkey) {
                return Err(second_time());
            }
            self_modified_check(&dkey, ctx)?;
            if !locked {
                locked = true;
                let oper = if update { Xltw::Update } else { Xltw::Delete };
                let read: Row = match member {
                    Some(_) => {
                        let bytes = ctx.txn.borrow().get(&dkey)?;
                        decode_table_row(&t, &bytes.ok_or_else(|| crate::error::internal("member row not found"))?)?
                    }
                    None => row[off..off + n].to_vec(),
                };
                let mut mode = RowLockMode::Update;
                match cmd {
                    MergeCmd::Update { sets, rls_existing, rls_new } => {
                        check_target_rls(rls_existing, with_sys(&read, &row), ctx)?;
                        let mut new = read.clone();
                        super::dml::assign(&mut new, sets, &row, ctx)?;
                        let cols = super::dml::updated_cols(rules, sets);
                        let (checked, by) = super::dml::check_ahead(rules, rls_new, p.route.is_some() && member.is_some(), &cols, &read, &mut new, ctx)?;
                        mode = by;
                        ahead = Some((new, checked.then_some(by)));
                    }
                    MergeCmd::Delete { rls_existing } => check_target_rls(rls_existing, with_sys(&read, &row), ctx)?,
                    _ => {}
                }
                asked = true;
                match super::scan::lock_row_with(&t, &dkey, mode, Wait::Block, oper, true, ctx
                // (A row moved to another partition fails as table_tuple_lock reports it,
                // "tuple to be locked was already moved ...", before ExecMergeMatched could.)
                )? {
                    Locked::Same => {
                        child_old = member.map(|_| read);
                    }
                    // (`self_modified_check` has looked just now.)
                    Locked::Later => return Err(super::dml::triggered_change("updated or deleted")),
                    Locked::Gone | Locked::Skipped => {
                        // Deleted concurrently: the source row no longer matches.
                        has_target = false;
                        for v in &mut row[off..=kpos] {
                            *v = Value::Null;
                        }
                        continue;
                    }
                    Locked::Newer(bytes) => {
                        (asked, ahead) = (false, None);
                        // Updated concurrently: re-check the join and the WHEN clauses
                        // against the new version.
                        // (pull_up_sublinks: of an outer join's condition only what reads nothing but its nullable
                        // side is made a join, below it. The target is that with WHEN NOT MATCHED [BY TARGET]; with
                        // BY SOURCE it isn't, and the sub-selects stay what they are, asked again by `holds`.)
                        let acts = |w: MergeWhen| p.actions.iter().any(|a| a.when == w && !matches!(a.cmd, MergeCmd::Nothing));
                        let (by_source, by_target) = (acts(MergeWhen::NotMatchedBySource), acts(MergeWhen::NotMatchedByTarget));
                        let mut others = Vec::new();
                        if let Some(c) = &p.join_cond {
                            crate::sql::binder::optimize::conjuncts(c.clone(), &mut others);
                        }
                        let (pulled, apart): (Vec<_>, Vec<_>) = others
                            .into_iter()
                            .partition(|c| !by_source && (!by_target || c.columns().iter().all(|&i| i >= off)));
                        let (found, pulled): (Vec<_>, Vec<_>) = pulled.into_iter().partition(|c| super::epq::finds(c) && !super::epq::asked_in_turn(c) && !super::epq::read_whole(c));
                        let own = [apart, pulled].concat();
                        let apart = |c: &crate::sql::expr::Expr| by_source || by_target && !c.columns().iter().all(|&i| i >= off);
                        let in_turn = super::epq::in_turn(&p.source, &own, true, &apart);
                        // (A row that wasn't matched has no recheck of the join.)
                        match has_source {
                            true => super::epq::begin(p.visible.iter().chain(&p.join_cond), &row, false, ctx)?,
                            false => ctx.begin_recheck(false),
                        }
                        let read = (!found.is_empty() || own.iter().any(super::epq::asked_in_turn)).then(|| row.clone());
                        let map = member.map(|m| &p.members[m].map[..]);
                        let fresh = super::epq::put_newer(&mut row, off, p.sys, (&t, map, &dkey), &bytes, ctx)?;
                        child_old = member.map(|_| fresh);
                        let holds = |c: &Option<crate::sql::expr::Expr>| c.as_ref().map_or(Ok(true), |c| eval_bool(c, &row, ctx));
                        // (As 18.6, a row that had no source row isn't checked again.)
                        let seen = !has_source || ctx.in_recheck(|| holds(&p.visible))?;
                        if !seen && by_source && !by_target {
                            // (Its join returns target rows only, and this one is no longer there for it.)
                            return Ok(None);
                        }
                        let mut again = true;
                        if seen && has_source {
                            for c in in_turn {
                                let ask = || eval_bool(c, &row, ctx);
                                let held = match &read {
                                    _ if apart(c) => ctx.in_recheck_apart(ask)?,
                                    Some(read) if super::epq::asked_in_turn(c) => super::epq::asked_again(c, read, &row, ctx)?,
                                    _ => ctx.in_recheck(ask)?,
                                };
                                if !held {
                                    again = false;
                                    break;
                                }
                            }
                        }
                        // (With WHEN NOT MATCHED BY SOURCE the MERGE asks the condition itself too, a copy with sub-plans of its own, the statement's
                        // (ri_MergeJoinCondition), beside the source row it had. Of the rows of the join run again EvalPlanQual takes the first: the
                        // target row whatever the condition says, unless the source is the outer side of a full join.)
                        let returned = by_source && !(by_target && full_join_over(&p.source, kpos) == Some(false));
                        let mut joined = seen
                            && (again || returned)
                            && (!by_source
                                || match &self.own_cond {
                                    Some(c) => eval_bool(c, &row, ctx)?,
                                    None => own.iter().try_fold(true, |all, c| Ok::<_, Error>(all && eval_bool(c, &row, ctx)?))?,
                                });
                        if joined {
                            joined = ctx.in_recheck(|| found.iter().try_fold(true, |all, c| Ok::<_, Error>(all && super::epq::holds(c, &row, ctx)?)))?;
                        }
                        if let (Some(read), true) = (&read, joined) {
                            joined = found.iter().try_fold(true, |all, c| Ok::<_, Error>(all && super::epq::found_again(c, read, &row, ctx)?))?;
                        }
                        if has_source && !joined {
                            let mut source_only = row.clone();
                            for v in &mut source_only[off..=kpos] {
                                *v = Value::Null;
                            }
                            if p.actions.iter().any(|a| a.when == MergeWhen::NotMatchedBySource) {
                                // The target row goes on to the WHEN NOT MATCHED BY SOURCE
                                // actions, and the source row, as if it had never matched,
                                // to WHEN NOT MATCHED [BY TARGET] after it
                                // (mt_merge_pending_not_matched). EXPLAIN ANALYZE counts the
                                // join's row twice when there are both kinds of actions.
                                has_source = false;
                                self.pending = Some(source_only);
                                if p.actions.iter().any(|a| a.when == MergeWhen::NotMatchedByTarget) {
                                    // (InstrUpdateTupleCount on the outer plan: the join
                                    // node shown, under the projections over it.)
                                    let mut node: &crate::sql::plan::Plan = &p.source;
                                    loop {
                                        let key = node as *const crate::sql::plan::Plan as usize;
                                        ctx.count(key, |s| s.rows += 1);
                                        match node {
                                            crate::sql::plan::Plan::Project { input, .. } => node = input,
                                            _ => break,
                                        }
                                    }
                                }
                            } else {
                                has_target = false;
                                row = source_only;
                            }
                        }
                        continue;
                    }
                }
            }
            let old: Row = match &child_old {
                Some(r) => r.clone(),
                None => row[off..off + n].to_vec(),
            };
            let owner = match member {
                Some(m) => Owner::Member(m),
                None => Owner::Root,
            };
            // The rows as the target's (its transition tables).
            let as_target = |r: &Row| match member {
                Some(m) => project(&p.members[m].map, r),
                None => r.clone(),
            };
            match cmd {
                MergeCmd::Update {
                    sets,
                    rls_existing,
                    rls_new,
                } => {
                    if !asked {
                        check_target_rls(rls_existing, with_sys(&old, &row), ctx)?;
                    }
                    let checked = ahead.as_ref().and_then(|(_, checked)| *checked);
                    let mut new = match ahead.take() {
                        Some((new, _)) => new,
                        None => {
                            let mut new = old.clone();
                            super::dml::assign(&mut new, sets, &row, ctx)?;
                            new
                        }
                    };
                    if trigger::any(&rules.triggers, true, true, tt::UPDATE, ctx) {
                        let cols: Vec<usize> = sets.iter().map(|(c, _)| *c).collect();
                        match trigger::before_row(
                            &rules.triggers,
                            &t,
                            tt::UPDATE,
                            Some(&old),
                            new,
                            &cols,
                            ctx,
                        )? {
                            Some(r) => new = r,
                            None => return Ok(None),
                        }
                    }
                    // Changed while the new values were computed, or by a BEFORE trigger.
                    self_modified_check(&dkey, ctx)?;
                    // A row leaving its partition moves through the partitioned target.
                    if let (Some(routing), Some(m), None) = (&p.route, member, checked) {
                        for (i, g) in rules.generated.iter().enumerate() {
                            if let Some(e) = g {
                                new[i] = eval(e, &new, ctx)?;
                            }
                        }
                        if !partition_ok(rules, &new, ctx)? {
                            let mut routed = Vec::new();
                            let r = move_row(rules, rls_new, routing, &dkey, &old, new, &mut routed, ctx);
                            self.ordered
                                .extend(routed.into_iter().map(|(k, a)| (Owner::Leaf(k), a)));
                            let Some((stored, table, key)) = r? else {
                                return Ok(None);
                            };
                            self.touched.insert(dkey.clone());
                            ctx.processed.set(ctx.processed.get() + 1);
                            // (MERGE's transition tables take a moved row as deleted and
                            // inserted.)
                            if self.trans {
                                self.captured.push(AfterRow {
                                    event: tt::DELETE,
                                    old: Some(as_target(&old)),
                                    ..Default::default()
                                });
                                self.captured.push(AfterRow {
                                    event: tt::INSERT,
                                    new: Some(as_target(&stored)),
                                    ..Default::default()
                                });
                            }
                            let stored = project(&p.members[m].map, &stored);
                            return self.returning(row, stored, &key, table, "UPDATE", ctx);
                        }
                    }
                    let stored = match checked {
                        Some(_) => super::dml::update_checked(rules, &dkey, &old, new, checked, ctx)?,
                        None => update_row_rls(rules, rls_new, &dkey, &old, new, ctx)?,
                    };
                    self.touched.insert(dkey.clone());
                    if self.trans {
                        self.captured.push(AfterRow {
                            event: tt::UPDATE,
                            old: Some(as_target(&old)),
                            new: Some(as_target(&stored)),
                            key: Vec::new(),
                        });
                    }
                    if trigger::any(&rules.triggers, true, false, tt::UPDATE, ctx) {
                        self.ordered.push((
                            owner,
                            AfterRow {
                                event: tt::UPDATE,
                                old: Some(old),
                                new: Some(stored.clone()),
                                key: super::dml::stored_key(&t, &stored, &dkey),
                            },
                        ));
                    }
                    ctx.processed.set(ctx.processed.get() + 1);
                    let key = if t.storage_pkey().is_some() {
                        data_key(&t, &stored, None)
                    } else {
                        dkey
                    };
                    let stored = match member {
                        Some(m) => project(&p.members[m].map, &stored),
                        None => stored,
                    };
                    return self.returning(row, stored, &key, t.oid, "UPDATE", ctx);
                }
                MergeCmd::Delete { rls_existing } => {
                    if !asked {
                        check_target_rls(rls_existing, with_sys(&old, &row), ctx)?;
                        // (The row was locked for the action that its version before had, perhaps an UPDATE: a DELETE waits for who has a key share. Nobody can
                        // have changed it since that lock: the version is the one just checked.)
                        super::scan::lock_row(&t, &dkey, RowMark::Update, Wait::Block, Xltw::Delete, ctx).map(|_| ())?;
                    }
                    if trigger::any(&rules.triggers, true, true, tt::DELETE, ctx)
                        && !trigger::before_delete(&rules.triggers, &t, &old, ctx)?
                    {
                        return Ok(None);
                    }
                    self_modified_check(&dkey, ctx)?;
                    delete_row(&t, &rules.indexes, &dkey, &old, ctx)?;
                    self.touched.insert(dkey.clone());
                    if self.trans {
                        self.captured.push(AfterRow {
                            event: tt::DELETE,
                            old: Some(as_target(&old)),
                            ..Default::default()
                        });
                    }
                    if trigger::any(&rules.triggers, true, false, tt::DELETE, ctx) {
                        self.ordered.push((
                            owner,
                            AfterRow {
                                event: tt::DELETE,
                                old: Some(old.clone()),
                                ..Default::default()
                            },
                        ));
                    }
                    ctx.processed.set(ctx.processed.get() + 1);
                    let old = match member {
                        Some(m) => project(&p.members[m].map, &old),
                        None => old,
                    };
                    return self.returning(row, old, &dkey, t.oid, "DELETE", ctx);
                }
                _ => unreachable!(),
            }
        }
    }

    /// RETURNING over the joined row with the target's columns replaced by `target`.
    fn returning(
        &self,
        mut row: Row,
        target: Row,
        key: &[u8],
        table: u32,
        action: &str,
        ctx: &ExecCtx,
    ) -> Result<Option<Row>> {
        let p = &self.plan;
        // EXPLAIN ANALYZE's "Tuples:" line, counted under the source's key.
        let i = match action {
            "INSERT" => 0,
            "UPDATE" => 1,
            _ => 2,
        };
        ctx.count(std::sync::Arc::as_ptr(&p.source) as usize, |s| s.merged[i] += 1);
        if p.returning.is_empty() {
            return Ok(None);
        }
        let off = p.target;
        let n = target.len();
        let sys = (p.sys && !key.is_empty()).then_some(off + n + 1);
        let old = (p.old_new.is_some() && action == "UPDATE")
            .then(|| super::dml::image(&row, off + n, sys).split_off(off));
        row.splice(off..off + n, target);
        if p.sys && !key.is_empty() {
            let xid = ctx.txn.borrow_mut().cur_xid();
            let at = off + n + 1;
            if action == "DELETE" {
                // (The version deleted, as it was read, and who deleted it.)
                row[at + 3] = Value::Oid(xid as u32);
            } else {
                for (i, v) in sys_values(key, xid, 0, table).into_iter().enumerate() {
                    row[at + i] = v;
                }
                if (p.old_new.is_some() || p.returning.iter().any(|e| e.columns().contains(&at)))
                    && let Some(tid) = super::dml::tid_at(key, ctx)?
                {
                    row[at] = tid;
                }
            }
        }
        row.push(Value::Text(action.into()));
        let (old, new) = match action {
            _ if p.old_new.is_none() => (None, None),
            "INSERT" => (
                None,
                Some(super::dml::image(&row, off + n, sys).split_off(off)),
            ),
            "UPDATE" => (
                old,
                Some(super::dml::image(&row, off + n, sys).split_off(off)),
            ),
            _ => (
                Some(super::dml::image(&row, off + n, sys).split_off(off)),
                None,
            ),
        };
        let row = super::dml::with_old_new(row, p.old_new, old.as_deref(), new.as_deref());
        Ok(Some(eval_all(&p.returning, &row, ctx)?))
    }
}

/// A child's row in its parent's column order.
fn project(map: &[Option<usize>], child: &[Value]) -> Row {
    map.iter()
        .map(|m| m.and_then(|j| child.get(j).cloned()).unwrap_or(Value::Null))
        .collect()
}

/// Row-level security USING checks of the target row an UPDATE / DELETE action changes: a
/// row that fails is an error, not skipped.
fn check_target_rls(checks: &[RlsCheck], row: Row, ctx: &ExecCtx) -> Result<()> {
    for c in checks {
        if !eval_bool(&c.expr, &row, ctx)? {
            let msg = match &c.policy {
                Some(p) => format!(
                    "target row violates row-level security policy \"{p}\" (USING expression) for table \"{}\"",
                    c.table
                ),
                None => format!(
                    "target row violates row-level security policy (USING expression) for table \"{}\"",
                    c.table
                ),
            };
            return Err(Error::new(code::INSUFFICIENT_PRIVILEGE, msg));
        }
    }
    Ok(())
}

impl Node for MergeNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let _target = super::dml::DmlTarget::push(self.plan.rules.table.clone(), self.assigned.iter().copied());
        if self.done {
            return Ok(None);
        }
        loop {
            ctx.check()?;
            if let Some(row) = self.pending.take() {
                if let Some(out) = self.merge_row(row, ctx)? {
                    return Ok(Some(out));
                }
                continue;
            }
            let Some(row) = self.source.next(ctx)? else {
                self.done = true;
                super::dml::check_statement_rechecks(ctx)?;
                trigger::batch(ctx, || self.finish(ctx))?;
                return Ok(None);
            };
            if let Some(out) = self.merge_row(row, ctx)? {
                return Ok(Some(out));
            }
        }
    }
}

impl MergeNode {
    /// The AFTER events: each table's row events in the order the rows changed, then the
    /// target's statement events (in the reverse order).
    fn finish(&mut self, ctx: &ExecCtx) -> Result<()> {
        let p = &self.plan;
        let events: Vec<u16> = self.events.iter().rev().copied().collect();
        let mut runs: Vec<trigger::Run> = Vec::new();
        let mut cur: Option<Owner> = None;
        let ordered = std::mem::take(&mut self.ordered);
        let leaves = super::dml::leaves_of(p.route.as_deref(), ordered.iter().filter_map(|(o, _)| if let Owner::Leaf(k) = o { Some(*k) } else { None }), ctx);
        for (o, a) in ordered {
            if cur != Some(o) {
                cur = Some(o);
                runs.push(match o {
                    Owner::Root => trigger::Run {
                        trigs: &p.rules.triggers,
                        table: &p.rules.table,
                        set_cols: &self.update_cols,
                        rows: Vec::new(),
                        root: true,
                    },
                    Owner::Member(m) => trigger::Run {
                        trigs: &p.members[m].rules.triggers,
                        table: &p.members[m].rules.table,
                        set_cols: &p.members[m].update_cols,
                        rows: Vec::new(),
                        root: false,
                    },
                    Owner::Leaf(k) => {
                        let l = &leaves[&k];
                        trigger::Run {
                            trigs: &l.rules.triggers,
                            table: &l.rules.table,
                            set_cols: &[],
                            rows: Vec::new(),
                            root: false,
                        }
                    }
                });
            }
            runs.last_mut().expect("a run").rows.push(a);
        }
        trigger::fire_runs(
            &p.rules.triggers,
            &p.rules.table,
            &events,
            &self.update_cols,
            &self.captured,
            runs,
            ctx,
        )
    }
}

fn second_time() -> Error {
    Error::new(
        code::CARDINALITY_VIOLATION,
        "MERGE command cannot affect row a second time",
    )
    .hint("Ensure that not more than one source row matches any one target row.")
}

/// A target row this transaction changed after the statement's snapshot (TM_SelfModified):
/// by MERGE itself (or another part of its statement), or by a later command (a trigger's).
fn self_modified_check(dkey: &[u8], ctx: &ExecCtx) -> Result<()> {
    match super::dml::self_modified(dkey, ctx) {
        super::dml::SelfModified::No => Ok(()),
        super::dml::SelfModified::ByThis => Err(second_time()),
        super::dml::SelfModified::ByLater => {
            Err(super::dml::triggered_change("updated or deleted"))
        }
    }
}
