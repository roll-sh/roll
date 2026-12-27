//! Every expression a plan node holds, once, to read or to change.
//!
//! A pass that moves expressions (`paths::deepen`: a value of the query around, one row
//! further out), puts values in, or asks what a plan reads, is wrong where it misses a field,
//! and a check that misses the same one can't tell. A window frame's offset was missed so: its
//! `o.x PRECEDING` read the nested loop's row. The nodes and what they are made of are taken
//! apart field by field here, none left out with `..`, so a new field doesn't compile until it
//! is said what it is; and both forms come from one text.
//!
//! An expression some node holds more than once, for another reader (a scan's filter as it was
//! written, an index's conditions, a Memoize's keys), is a copy: what changes one changes all
//! (`node_exprs_mut`), who counts what a node evaluates asks for the first of them only, and who
//! asks what it reads leaves out those nothing runs (`Held`).

use super::expr::Expr;
use super::plan::*;
use std::sync::Arc;

fn shared<T: ?Sized>(a: &Arc<T>) -> &T {
    a
}

fn unshared<T: Clone>(a: &mut Arc<T>) -> &mut T {
    Arc::make_mut(a)
}

fn unshared_list(a: &mut Arc<[Expr]>) -> &mut [Expr] {
    if Arc::get_mut(a).is_none() {
        *a = a.to_vec().into();
    }
    Arc::get_mut(a).expect("just made")
}

/// Which of the places a plan node holds expressions in (some hold one more than once).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Held {
    /// What it evaluates, each expression once.
    Once,
    /// With the copies its run reads: a scan's index conditions, a Memoize's keys. What the
    /// node reads of rows outside is in these.
    Run,
    /// And those kept for the planner and EXPLAIN alone: clauses as they were written, before
    /// they moved. They may name rows the node is no longer passed: to be changed with the rest,
    /// never to be asked.
    All,
}

macro_rules! node_walker {
    ($(#[$doc:meta])* $name:ident ($($m:tt)?) $arc:ident $list:ident) => {
        $(#[$doc])*
        pub(crate) fn $name<'p>(p: &'p $($m)? Plan, held: Held, f: &mut dyn FnMut(&'p $($m)? Expr)) {
            fn sort_keys<'p>(keys: &'p $($m)? [SortKey], f: &mut dyn FnMut(&'p $($m)? Expr)) {
                for SortKey { expr, desc: _, nulls_first: _, using: _ } in keys {
                    f(expr);
                }
            }
            fn quals<'p>(quals: &'p $($m)? [IndexQual], f: &mut dyn FnMut(&'p $($m)? Expr)) {
                for IndexQual { col: _, expr, orig, lossy: _ } in quals {
                    f(expr);
                    f(orig);
                }
            }
            fn bounds<'p>(b: &'p $($m)? IndexBounds, f: &mut dyn FnMut(&'p $($m)? Expr)) {
                let IndexBounds { eq, any, lower, upper, order, colls: _, pads: _, skip } = b;
                eq.into_iter().chain(any).for_each(&mut *f);
                lower.into_iter().chain(upper).for_each(|(e, _)| f(e));
                sort_keys(order, f);
                if let Some(s) = skip {
                    let SkipScan { cols: _, bounds: b } = &$($m)? **s;
                    bounds(b, f);
                }
            }
            fn bitmap<'p>(q: &'p $($m)? BitmapQual, f: &mut dyn FnMut(&'p $($m)? Expr)) {
                match q {
                    BitmapQual::Index { index: _, quals: qs, pred, bounds: b } => {
                        quals(qs, f);
                        pred.into_iter().for_each(&mut *f);
                        bounds(b, f);
                    }
                    BitmapQual::And(v) | BitmapQual::Or(v) => v.into_iter().for_each(|q| bitmap(q, f)),
                }
            }
            fn scan<'p>(s: &'p $($m)? ScanPlan, held: Held, f: &mut dyn FnMut(&'p $($m)? Expr)) {
                let ScanPlan {
                    filter, sample, fdw, current_of, written, phv_quals, pred_implied, index, access,
                    // (Over the table's own row, or what the planner costs by.)
                    excl: _, part: _, part_excl: _, useful: _, params: _,
                    table: _, with_key: _, reverse: _, mark: _, lock_order: _, limit: _, sys: _, alias: _, col_aliases: _,
                    secured, phv_proj: _, check_as: _, rti: _, reltarget: _, rtindex: _, est: _, probed: _,
                } = s;
                filter.into_iter().for_each(&mut *f);
                if let Some(t) = sample {
                    let TableSample { method: _, percent, repeatable } = &$($m)? **t;
                    f(percent);
                    repeatable.into_iter().for_each(&mut *f);
                }
                if let Some(w) = fdw {
                    let FdwPushdown { order, limit, offset, has_limit: _, target: _, wholerow: _, copy_mark: _, member: _, direct } = $arc(w);
                    limit.into_iter().chain(offset).for_each(&mut *f);
                    sort_keys(order, f);
                    if let Some(d) = direct {
                        let DirectMember { update: _, sets, returned: _, returning: _ } = $arc(d);
                        sets.into_iter().for_each(|(_, e)| f(e));
                    }
                }
                if held == Held::Once {
                    return;
                }
                current_of.into_iter().for_each(&mut *f);
                if held == Held::All {
                    written.into_iter().chain(phv_quals).for_each(&mut *f);
                    if let Some(l) = secured {
                        $arc(l).into_iter().flatten().for_each(&mut *f);
                    }
                    if let Some(i) = pred_implied {
                        let (_, implied) = $arc(i);
                        implied.into_iter().for_each(&mut *f);
                    }
                }
                if let Some((_, b)) = index {
                    bounds(b, f);
                }
                match access {
                    Access::Unplanned | Access::Seq => {}
                    Access::Index { only: _, quals: qs, ordered: _, loops: _ } => quals(qs, f),
                    Access::Bitmap(b, _) => bitmap($arc(b), f),
                    Access::Tid { quals: qs, removed } => qs.into_iter().chain(removed).for_each(&mut *f),
                    Access::TidRange(qs) => qs.into_iter().for_each(&mut *f),
                }
            }
            // (A function's body has the arguments as its nearest row, and reads no other.)
            fn srfs<'p>(calls: &'p $($m)? [SrfCall], f: &mut dyn FnMut(&'p $($m)? Expr)) {
                for SrfCall { func: _, args, ty: _, ncols: _, body: _, domains: _ } in calls {
                    args.into_iter().for_each(&mut *f);
                }
            }
            match p {
                Plan::One
                | Plan::CteScan { id: _, ncols: _, name: _, alias: _, cols: _, rti: _ }
                | Plan::WorkScan { id: _, ncols: _, name: _, alias: _, cols: _ }
                | Plan::EnrScan { name: _, ncols: _, alias: _, cols: _ }
                | Plan::Recursive { id: _, base: _, recursive: _, all: _, ncols: _ }
                | Plan::With { ctes: _, body: _, names: _ }
                | Plan::Append { inputs: _, inh: _, alias: _, pw: _, tree: _ }
                | Plan::SetOp { kind: _, all: _, left: _, right: _, nondet: _, sub: _, turned: _, tree: _ }
                | Plan::Context { input: _, frame: _, perms: _, volatile: _, scan: _, custom: _, definer: _ }
                | Plan::LockRows { input: _, marks: _, width: _ }
                | Plan::Foreign(_) => {}
                Plan::Empty { ncols: _, cols: _, info } => {
                    if held == Held::All && let Some(i) = info {
                        let DummyInfo { rels: _, ec: _, table: _, unplanned: _, qual_false, kept, kept_cols } = $arc(i);
                        qual_false.into_iter().chain(kept).for_each(&mut *f);
                        kept_cols.into_iter().for_each(|(_, e)| f(e));
                    }
                }
                Plan::Values { rows, ncols: _, rti: _ } => rows.into_iter().flatten().for_each(f),
                Plan::Scan(s) => scan(s, held, f),
                Plan::SysScan { table: _, filter, path, alias: _, mark: _ } => {
                    filter.into_iter().for_each(&mut *f);
                    if held != Held::Once && let Some(sp) = path {
                        let SysPath { scan: s, ordered: _ } = $arc(sp);
                        scan(s, held, f);
                    }
                }
                Plan::FunctionScan { calls, ordinality: _, alias: _, cols: _, rti: _ } => srfs(calls, f),
                Plan::PlCall { func: _, args, ncols: _, coll: _, scan: _, row: _ } => args.into_iter().for_each(f),
                Plan::Barrier { input: _, alias: _, cols: _, secure: _, sorted: _, path: _, rti: _, copies: own } => {
                    if held == Held::All {
                        own.into_iter().for_each(f);
                    }
                }
                Plan::Filter { input: _, pred } => f(pred),
                Plan::Project { input: _, exprs } => exprs.into_iter().for_each(f),
                Plan::ProjectSet { input: _, exprs, srfs: calls } => {
                    exprs.into_iter().for_each(&mut *f);
                    srfs(calls, f);
                }
                Plan::Agg { input: _, groups, sets: _, aggs } => {
                    groups.into_iter().for_each(&mut *f);
                    let mut more = Vec::new();
                    for a in aggs {
                        // (A user aggregate's own functions are over its state.)
                        let AggCall { def: _, args, distinct: _, filter, order_by, direct, ty: _, arg_types: _, cmp: _, json_ctor: _, user: _ } = a;
                        args.into_iter().chain(filter).for_each(&mut *f);
                        more.push((direct, order_by));
                    }
                    for (direct, order_by) in more {
                        direct.into_iter().for_each(&mut *f);
                        sort_keys(order_by, f);
                    }
                }
                Plan::Window { input: _, calls } => {
                    let mut more = Vec::new();
                    for c in calls {
                        let WindowCall {
                            func, args, partition_by, order_by, frame, input_target,
                            ty: _, ignore_nulls: _, subquery: _, sub_top: _, name: _, sort_refs: _,
                        } = c;
                        args.into_iter().for_each(&mut *f);
                        if let WinFunc::Agg(a) = func {
                            let AggCall { def: _, args, distinct: _, filter, order_by, direct, ty: _, arg_types: _, cmp: _, json_ctor: _, user: _ } = a;
                            filter.into_iter().for_each(&mut *f);
                            // (The call's own arguments, again.)
                            if held == Held::All {
                                args.into_iter().chain(direct).for_each(&mut *f);
                                sort_keys(order_by, f);
                            }
                        }
                        sort_keys(partition_by, f);
                        sort_keys(order_by, f);
                        more.push((frame, input_target));
                    }
                    for (Frame { unit: _, start, end, exclude: _, between: _ }, target) in more {
                        for b in [start, end] {
                            match b {
                                FrameBound::Preceding(e) | FrameBound::Following(e) => f(e),
                                FrameBound::UnboundedPreceding | FrameBound::CurrentRow | FrameBound::UnboundedFollowing => {}
                            }
                        }
                        if held == Held::All && let Some(t) = target {
                            $list(t).into_iter().for_each(&mut *f);
                        }
                    }
                }
                Plan::Sort { input: _, keys } => sort_keys(keys, f),
                Plan::Limit { input: _, limit, offset, with_ties, sorted: _ } => {
                    limit.into_iter().chain(offset).for_each(&mut *f);
                    with_ties.into_iter().for_each(|k| sort_keys(k, f));
                }
                Plan::Distinct { input: _, on, order: _, hashed: _, nondet: _ } => on.into_iter().flatten().for_each(f),
                Plan::Join { kind: _, left: _, right: _, cond, hash, params, nleft: _, nright: _, meta } => {
                    cond.into_iter().for_each(&mut *f);
                    if let Some((l, r)) = hash {
                        l.into_iter().chain(r).for_each(&mut *f);
                    }
                    params.into_iter().for_each(&mut *f);
                    if held == Held::Once {
                        return;
                    }
                    let JoinMeta {
                        memoize, from_call, ec_written, on_written, risen: Risen { quals: risen, among: _ }, lateral_quals, bound_pushed, sort_left_out,
                        // (Trees, not expressions: whoever walks the inputs walks them.)
                        fdw_alt: _, par_alt: _, ord_alt: _, ord_alt_start: _,
                        kept: _, method: _, material: _, inner_unique: _, rows: _, semi: _, indexed: _, scansel: _, swapped: _,
                        presorted: _, unique_outer: _, unique_inner: _, hash_buckets: _, hash_inner: _, hash_bucket: _,
                        hash_carried: _, outer_first: _, pushed: _, merge_dirs: _, hash_swapped: _, semi_carried: _,
                        key_flipped: _, written_kind: _, phv_eval: _, phv_join: _, lifted_by: _, alias_cols: _, tlist: _,
                        explicit: _, from_top: _, bound: _, phv_outer_width: _, lateral_sub: _, lateral_held: _,
                        lateral_flat: _, par_alt_cost: _,
                    } = &$($m)? **meta;
                    if let Some(Memo { keys, binary: _, singlerow: _, rescan: _, tlist: _ }) = memoize {
                        keys.into_iter().for_each(&mut *f);
                    }
                    if held == Held::Run {
                        return;
                    }
                    if let Some(c) = from_call {
                        let FromCall { def: _, call, schema: _, alias: _, cols: _, rows: _, cost: _, width: _ } = $arc(c);
                        call.into_iter().for_each(&mut *f);
                    }
                    ec_written.into_iter().chain(on_written).chain(risen).chain(lateral_quals).chain(bound_pushed).for_each(&mut *f);
                    sort_keys(sort_left_out, f);
                }
                // (A statement that writes is no input of a join or a sub-select: no value of a
                // row outside reaches it. What it evaluates over its rows.)
                Plan::Insert(i) => {
                    if let Some(OnConflict { action: ConflictAction::Update { sets, filter, .. }, .. }) = &$($m)? i.on_conflict {
                        sets.into_iter().for_each(|(_, e)| f(e));
                        filter.into_iter().for_each(&mut *f);
                    }
                    (&$($m)? i.returning).into_iter().for_each(f);
                }
                Plan::Update(u) => {
                    (&$($m)? u.sets).into_iter().for_each(|(_, e)| f(e));
                    (&$($m)? u.returning).into_iter().for_each(f);
                }
                Plan::Delete(d) => (&$($m)? d.returning).into_iter().for_each(f),
                Plan::Merge(m) => {
                    for a in &$($m)? m.actions {
                        (&$($m)? a.cond).into_iter().for_each(&mut *f);
                        match &$($m)? a.cmd {
                            MergeCmd::Update { sets, .. } => sets.into_iter().for_each(|(_, e)| f(e)),
                            MergeCmd::Insert { values, .. } => values.into_iter().for_each(&mut *f),
                            MergeCmd::Delete { .. } | MergeCmd::Nothing => {}
                        }
                    }
                    (&$($m)? m.returning).into_iter().for_each(f);
                }
            }
        }
    };
}

node_walker! {
    /// The expressions of plan node `p` itself, in the order EXPLAIN meets them: which, `held`.
    each_expr () shared shared
}

node_walker! {
    /// `each_expr`, to change them.
    each_expr_mut (mut) unshared unshared_list
}

/// What a plan node evaluates: each expression once.
pub(crate) fn node_exprs<'p>(p: &'p Plan, out: &mut Vec<&'p Expr>) {
    each_expr(p, Held::Once, &mut |e| out.push(e));
}

/// Every expression plan node `p` holds, for a change: all its copies.
pub(crate) fn node_exprs_mut(p: &mut Plan, f: &mut dyn FnMut(&mut Expr)) {
    each_expr_mut(p, Held::All, &mut |e| f(e));
}
