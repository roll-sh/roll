//! Outer joins inside a join group (deconstruct_jointree's SpecialJoinInfos,
//! make_outerjoininfo, join_is_legal): a tree of inner, left (right), semi and anti joins
//! is one group of FROM items; each non-inner join records which items must be on either
//! side of it (its minimal left and right sets), so the search may reorder joins the
//! outer-join identities allow and no others. A clause carries the items it needs joined
//! before it can be checked (its own, and for one that reads an outer join's nullable
//! side, that join's: Postgres 15's check_outerjoin_delay).

use super::*;

/// A non-inner join of the group (SpecialJoinInfo).
#[derive(Clone, Debug)]
pub(super) struct Sj {
    /// Left, Semi or Anti (a right join is a left one the other way round).
    pub kind: JoinKind,
    pub syn_l: u32,
    pub syn_r: u32,
    pub min_l: u32,
    pub min_r: u32,
    /// The join's condition is strict for some item of its left side.
    pub lhs_strict: bool,
}

/// A join node of the tree, bottom-up: its kind, its sides' items, its condition's
/// conjuncts (over the group's row) and the items joined by inner joins below it.
struct RawJoin {
    kind: JoinKind,
    l: u32,
    r: u32,
    conds: Vec<Expr>,
    inner: u32,
    /// The items below it (its clauses' syntactic scope, qualscope).
    scope: u32,
    /// Columns of ON conditions the binder already pushed into the nullable side.
    pushed: Vec<usize>,
    /// Columns the join's row carries for clauses an equivalence class with a constant
    /// absorbed (`JoinMeta::kept`): still needed up to where they meet, and still the join's
    /// clause_relids (make_outerjoininfo takes the quals as written).
    kept: Vec<usize>,
    /// Per condition: a semi join's equality rebuilt from a hash key the other way round
    /// from how it was written (`JoinMeta::hash_swapped`).
    swapped: Vec<bool>,
    /// Inside a LATERAL subquery pulled up: its clauses may read the left side's items
    /// (the lateral references), outside their syntactic scope.
    framed: bool,
}

/// What `gather_group` makes of a join tree.
pub(super) struct Group {
    pub leaves: Vec<(Plan, usize)>,
    /// The clauses, and per clause: the outer join it is the condition of (not pushed
    /// down), the items it needs, the items whose nulls it must see.
    pub clauses: Vec<(Expr, bool)>,
    pub meta: Vec<(Option<usize>, u32, u32)>,
    pub sjs: Vec<Sj>,
    /// The LATERAL items: each one's index, and the values (over the group's row) it reads
    /// from the items before it, as its `Outer(1, k)`.
    pub laterals: Vec<(usize, Vec<Expr>)>,
    /// PlaceHolderVars evaluated at joins of the group (`plan::phv_projection`): each one's
    /// column of the group's row, its expression (over that row) and the items under the
    /// projection (its syntactic scope), innermost first.
    pub phvs: Vec<(usize, Expr, u32, u32)>,
    /// Per join of the tree with `JoinMeta::kept` columns: those (group) columns.
    pub kept: Vec<Vec<usize>>,
    /// A LATERAL subquery pulled up into the tree (`JoinMeta::lateral_flat`): its
    /// relations are items of the group.
    pub flat: bool,
    /// The tree's joinlist (deconstruct_jointree's): JOIN syntax of more items than
    /// join_collapse_limit keeps its sides as sub-lists.
    pub joinlist: Vec<JItem>,
}

/// `e` (inside a LATERAL subquery pulled up, `frame` its join's values over the group's
/// row) over the group's row: its lateral references the values they read.
fn subst_frame(e: Expr, frame: &[Expr]) -> Expr {
    if frame.is_empty() {
        return e;
    }
    e.transform(&mut |x| {
        Ok(match x {
            Expr::Outer(1, k, t) => Expr::passed(frame, k, &t).unwrap_or(Expr::Outer(1, k, t)),
            x => x,
        })
    })
    .unwrap()
}

/// Whether a FROM item reads the values `Outer(1, …)` stands for (its own LATERAL joins'
/// right sides and sub-selects with parameters a frame further in).
fn reads_frame(p: &Plan) -> bool {
    fn expr(e: &Expr, d: usize) -> bool {
        let mut found = false;
        e.walk(&mut |x| match x {
            Expr::Outer(l, ..) if *l == d => found = true,
            Expr::Subquery(s) => found |= plan(&s.plan, d + usize::from(!s.params.is_empty())),
            _ => {}
        });
        found
    }
    fn plan(p: &Plan, d: usize) -> bool {
        let mut es = Vec::new();
        crate::sql::explain::node_exprs(p, &mut es);
        if let Plan::Scan(sp) = p {
            es.extend(sp.written.iter().chain(&sp.phv_quals).chain(&sp.current_of));
        }
        if es.iter().any(|e| expr(e, d)) {
            return true;
        }
        match p {
            Plan::Join { left, right, params, .. } if !params.is_empty() => plan(left, d) || plan(right, d + 1),
            _ => crate::sql::explain::plan_children(p).into_iter().any(|c| plan(c, d)),
        }
    }
    plan(p, 1)
}

fn rebuild_eq(a: Expr, b: Expr, bad: bool) -> Option<Expr> {
    let ty = a.ty();
    // (A cross-type integer `=`: its own operator.)
    let eq = if ty.without_typmod() != b.ty().without_typmod() {
        crate::sql::func::planner_op("=", &ty, &b.ty()).ok()?.def
    } else {
        match equality_for(&ty) {
            Some(d) => d,
            None => crate::sql::func::family_op("=", &ty).ok()?.def,
        }
    };
    let e = Expr::Call(eq, vec![a, b], DataType::Bool);
    Some(if bad {
        crate::sql::binder::indeterminate_eq(e)
    } else {
        e
    })
}

/// Phase one: the items (leaves) at their offsets in the group's row, and the joins
/// bottom-up. Semi / anti joins' right sides get offsets past the row (`virt`): their
/// columns don't come out. Returns (items, items joined by inner joins).
/// `frame`: inside a LATERAL subquery pulled up, its join's values (over the group's row),
/// which its lateral references (`Outer(1, k)`) read; else empty.
#[allow(clippy::too_many_arguments)]
fn walk(
    p: &Plan,
    off: usize,
    virt: &mut usize,
    leaves: &mut Vec<(Plan, usize)>,
    joins: &mut Vec<RawJoin>,
    laterals: &mut Vec<(usize, Vec<Expr>)>,
    phvs: &mut Vec<(usize, Expr, u32, u32)>,
    frame: &[Expr],
    flat: &mut bool,
    // join_collapse_limit and from_collapse_limit, and the subtree's joinlist
    // (deconstruct_recurse's), appended.
    limit: Limits,
    jl: &mut Vec<JItem>,
) -> (u32, u32) {
    // A pulled-up subquery's join computing PlaceHolderVars: its items are the group's,
    // its PlaceHolderVars columns of the group's row.
    if let Some((input, exprs, n)) = crate::sql::plan::phv_projection(p)
        && leaves.len() < 32
    {
        let j0 = joins.len();
        let (m, inner) = walk(input, off, virt, leaves, joins, laterals, phvs, frame, flat, limit, jl);
        for (i, e) in exprs.iter().enumerate() {
            let e = subst_frame(e.clone().shift_cols(off as isize), frame);
            // (A column an outer join below nulls is read above that join: the
            // PlaceHolderVar is evaluated where the join is, its varnullingrels.)
            let mut force = 0u32;
            for g in e.columns() {
                // (Another PlaceHolderVar's column: nulled by a join over the items that one is evaluated at.)
                let at = match leaves.iter().position(|(lp, o)| g >= *o && g < o + crate::sql::binder::plan_width(lp)) {
                    Some(l) => 1u32 << l.min(31),
                    None => match phvs.iter().any(|(c, ..)| *c == g) {
                        true => phv_eval_at(phvs, &leaves_of(leaves)).iter().find(|(c, _)| *c == g).map_or(0, |x| x.1),
                        false => 0,
                    },
                };
                for j in &joins[j0..] {
                    if j.kind != JoinKind::Inner && j.r & at != 0 {
                        force |= j.l | j.r;
                    }
                }
            }
            phvs.push((off + n + i, e, m, force));
        }
        return (m, inner);
    }
    if let Plan::Join {
        kind,
        left,
        right,
        cond,
        hash,
        params,
        nleft,
        meta,
        ..
    } = p
        && (params.is_empty() || matches!(kind, JoinKind::Inner | JoinKind::Left) || *kind == JoinKind::Semi && super::any_subquery(right))
        && *kind != JoinKind::Full
        && leaves.len() < 32
        // (A function called in FROM: one relation, its Function Scan.)
        && meta.from_call.is_none()
    {
        let nl = *nleft;
        let (mut ljl, mut rjl) = (Vec::new(), Vec::new());
        // (JOIN syntax, every outer, semi and anti join too: one list with its sides'
        // items within join_collapse_limit. A FROM list's comma: its items', a subquery's
        // FROM list or JOIN syntax among them within from_collapse_limit.)
        let jx = *kind != JoinKind::Inner || super::join_expr(meta);
        let llim = if jx { limit.item() } else { limit.left_of_comma(left) };
        let (l, li) = walk(left, off, virt, leaves, joins, laterals, phvs, frame, flat, llim, &mut ljl);
        let roff = if matches!(kind, JoinKind::Semi | JoinKind::Anti) {
            let ro = *virt;
            *virt += crate::sql::binder::plan_width(right);
            ro
        } else {
            off + nl
        };
        let map = |c: usize| if c < nl { off + c } else { roff + (c - nl) };
        let mut moved = Vec::new();
        // (What an IN's sub-select compares, moved into it as it was bound: a clause of the semi join as written, so what it
        // reads of the left side is in the join's min_lefthand.)
        let mut compared: Vec<usize> = Vec::new();
        // (Inside a LATERAL subquery pulled up, whose join's row is dissolved: a side that is passed a row of its
        // own by a join in it gets what it reads of that one, further out, in its own too.)
        let folded = (!frame.is_empty() && !params.is_empty() && crate::exec::reads_enclosing(right, 1)).then(|| {
            let mut right = (**right).clone();
            let read = super::super::deepen::folded(&mut right, params.len());
            let params: Vec<Expr> = params.iter().cloned().chain(read.into_iter().map(|(k, t)| Expr::Outer(1, k, t))).collect();
            (Arc::new(right), params)
        });
        let (right, params) = folded.as_ref().map_or((right, params), |(r, p)| (r, p));
        let (r, ri) = if params.is_empty() {
            walk(right, roff, virt, leaves, joins, laterals, phvs, frame, flat, limit.item(), &mut rjl)
        } else if meta.lateral_flat {
            // A LATERAL subquery pulled up: its relations are the group's, its lateral
            // references the left side's values (create_lateral_join_info gives the items
            // reading them their lateral_relids).
            *flat = true;
            let inner_frame: Vec<Expr> = params.iter().map(|e| subst_frame(e.clone().remap_cols(&map), frame)).collect();
            walk(right, roff, virt, leaves, joins, laterals, phvs, &inner_frame, flat, limit.item(), &mut rjl)
        } else {
            // A LATERAL item: its values from the left side, which it must be joined to
            // the inside of a nested loop of. (A scan's clauses over them are the join's, as
            // `lift` makes them, which doesn't look below a semi or anti join: its paths take
            // the values they are passed from the clauses moved into them only.)
            let item = match &**right {
                Plan::Scan(_) if matches!(kind, JoinKind::Inner | JoinKind::Left) => {
                    let (r, q) = super::lift::lateral_quals((**right).clone(), params, &vec![(0, 0); params.len()], nl);
                    moved = q;
                    r
                }
                r => r.clone(),
            };
            if *kind == JoinKind::Semi
                && let Plan::Filter { pred, .. } = &item
            {
                pred.walk(&mut |x| {
                    if let Expr::Outer(1, k, _) = x
                        && let Some(e) = params.get(*k)
                    {
                        compared.extend(subst_frame(e.clone().remap_cols(&map), frame).columns());
                    }
                });
            }
            let i = leaves.len();
            rjl.push(JItem::Leaf(i));
            // (One whose references went otherwise stays an item parameterized by them.)
            if moved.is_empty() || super::lift::reads_outer(&item) {
                laterals.push((i, params.iter().map(|e| subst_frame(e.clone().remap_cols(&map), frame)).collect()));
            }
            leaves.push((item, roff));
            (1u32 << i.min(31), 0)
        };
        if jx {
            jl.extend(super::join_expr_list(ljl, rjl, limit.join));
        } else {
            jl.extend(super::comma_list(left, ljl, rjl, limit));
        }
        let mut conds: Vec<Expr> = moved.into_iter().map(|e| subst_frame(e.remap_cols(&map), frame)).collect();
        if let Some(c) = cond {
            let mut parts = Vec::new();
            conjuncts(c.clone(), &mut parts);
            for e in parts {
                conds.push(subst_frame(e.remap_cols(&map), frame));
            }
        }
        let mut swapped = vec![false; conds.len()];
        if let Some((lk, rk)) = hash {
            for (i, (a, b)) in lk.iter().zip(rk).enumerate() {
                let (a, bad, coll) = crate::sql::binder::hash_key_operand(a);
                let (b, _, _) = crate::sql::binder::hash_key_operand(b);
                let (a, b) = (a.shift_cols(off as isize), b.shift_cols(roff as isize));
                // (An outer join's clause as written; an inner or semi join's comes from
                // its equivalence class.)
                let (a, b) = if matches!(kind, JoinKind::Left | JoinKind::Right | JoinKind::Full)
                    && meta.hash_swapped.get(i) == Some(&true)
                {
                    (b, a)
                } else {
                    (a, b)
                };
                match rebuild_eq(subst_frame(a, frame), subst_frame(b, frame), bad) {
                    Some(e) => {
                        conds.push(crate::sql::binder::eq_under(e, coll));
                        swapped.push(*kind == JoinKind::Semi && meta.hash_swapped.get(i) == Some(&true));
                    }
                    // (A key not rebuilt as a clause: the tree isn't taken as a group.)
                    None => super::GATHER_FAILED.with(|f| f.set(true)),
                }
            }
        }
        let inner = if *kind == JoinKind::Inner {
            l | r | li | ri
        } else {
            li | ri
        };
        let (k, jl, jr) = match kind {
            JoinKind::Right => (JoinKind::Left, r, l),
            k => (*k, l, r),
        };
        joins.push(RawJoin {
            kind: k,
            l: jl,
            r: jr,
            conds,
            inner,
            scope: l | r,
            pushed: meta.pushed.iter().map(|&c| map(c)).chain(compared).collect(),
            kept: meta.kept.iter().map(|&c| map(c)).collect(),
            swapped,
            framed: !frame.is_empty(),
        });
        return (l | r, inner);
    }
    // A WHERE clause left above a join below (its rows' filter): its conjuncts are the
    // tree's clauses there. (Or above a pulled-up subquery's join computing
    // PlaceHolderVars: a clause pushed down onto the subquery.)
    if let Plan::Filter { input, pred } = p
        && (matches!(&**input, Plan::Join { kind, params, .. } if *kind != JoinKind::Full && params.is_empty())
            || crate::sql::plan::phv_projection(input).is_some())
        && absorbable(pred)
    {
        let (m, inner) = walk(input, off, virt, leaves, joins, laterals, phvs, frame, flat, limit, jl);
        // (A pulled-up subquery's WHERE over outer joins of its own: its items are one
        // unit to an outer join above, which can't be commuted past the clauses.)
        let has_outer = joins.iter().any(|j| j.kind != JoinKind::Inner && j.r & m != 0);
        let inner = if has_outer { inner | m } else { inner };
        let mut conds = Vec::new();
        conjuncts(pred.clone(), &mut conds);
        joins.push(RawJoin {
            kind: JoinKind::Inner,
            l: 0,
            r: 0,
            conds: conds.into_iter().map(|e| subst_frame(e.shift_cols(off as isize), frame)).collect(),
            inner: 0,
            scope: m,
            pushed: Vec::new(),
            kept: Vec::new(),
            swapped: Vec::new(),
            framed: !frame.is_empty(),
        });
        return (m, inner);
    }
    let i = leaves.len();
    jl.push(JItem::Leaf(i));
    leaves.push((p.clone(), off));
    // (Inside a LATERAL subquery pulled up, an item still reading its lateral references
    // (its scans' clauses over them are the tree's, `lift`): a LATERAL item of the group,
    // reading the join's values.)
    if !frame.is_empty() && reads_frame(p) {
        laterals.push((i, frame.to_vec()));
    }
    (1u32 << i.min(31), 0)
}

/// distribute_qual_to_rels: a clause of a LATERAL subquery pulled up that reads items
/// outside its syntactic scope (the left side's, through its lateral references) belongs to
/// the nearest join level above whose scope has them all, ahead of that level's own clauses
/// (deconstruct_recurse's lateral_clauses). Under a LEFT JOIN LATERAL that is the outer join
/// itself: the clause is its ON clause, never a restriction of the left side (which would
/// lose the null-extended rows).
fn postpone_lateral_clauses(joins: &mut [RawJoin], items: &dyn Fn(&Expr) -> u32) {
    let mut moved: Vec<Vec<Expr>> = vec![Vec::new(); joins.len()];
    for ji in 0..joins.len() {
        let (scope, framed, kind) = (joins[ji].scope, joins[ji].framed, joins[ji].kind);
        if !framed || kind != JoinKind::Inner || scope == 0 {
            continue;
        }
        let conds = std::mem::take(&mut joins[ji].conds);
        let mut keep = Vec::new();
        for e in conds {
            let it = items(&e);
            let to = (it & !scope != 0)
                .then(|| (ji + 1..joins.len()).find(|&o| joins[o].scope & scope == scope && it & !joins[o].scope == 0))
                .flatten();
            match to {
                Some(o) => moved[o].push(e),
                None => keep.push(e),
            }
        }
        // (An inner join's `swapped` flags are only read for semi joins.)
        joins[ji].swapped.truncate(keep.len());
        joins[ji].conds = keep;
    }
    for (j, m) in joins.iter_mut().zip(moved) {
        if m.is_empty() {
            continue;
        }
        let n = m.len();
        j.conds.splice(0..0, m);
        j.swapped.splice(0..0, std::iter::repeat_n(false, n));
    }
}

/// The conditions over one item that read a PlaceHolderVar of values from outside its item (ph_lateral: `o.id` handed
/// through a LATERAL item's sub-select over t). The item can't check them by itself, and they aren't of the item the value
/// comes from: an outer join's own condition is that join's, reading the value itself where no join below has nulled the
/// PlaceHolderVar's row yet (pullup_replace_vars takes the Var there, not the PlaceHolderVar); one of an inner join inside
/// an outer join's nullable side is that outer join's too, which leaves out the same rows of it.
fn place_lateral_placeholders(
    joins: &mut [RawJoin],
    phvs: &[(usize, Expr, u32, u32)],
    phv_at: &[(usize, u32)],
    lateral: &[u32],
    items: &dyn Fn(&Expr) -> u32,
) {
    if lateral.iter().all(|l| *l == 0) {
        return;
    }
    let reads = |e: &Expr| {
        let cols = e.columns();
        (0..phvs.len()).any(|k| lateral[k] & !phv_at[k].1 != 0 && cols.contains(&phvs[k].0)) && items(e).count_ones() == 1
    };
    for ji in 0..joins.len() {
        if joins[ji].kind != JoinKind::Inner || joins[ji].scope == 0 {
            continue;
        }
        let scope = joins[ji].scope;
        let nullable = |j: &RawJoin| matches!(j.kind, JoinKind::Left | JoinKind::Anti) && scope & !j.r == 0;
        let Some(o) = (ji + 1..joins.len()).find(|&o| nullable(&joins[o])) else { continue };
        let (out, keep): (Vec<Expr>, Vec<Expr>) = std::mem::take(&mut joins[ji].conds).into_iter().partition(&reads);
        joins[ji].conds = keep;
        joins[ji].swapped.truncate(joins[ji].conds.len());
        joins[o].swapped.resize(joins[o].conds.len(), false);
        joins[o].swapped.extend(std::iter::repeat_n(false, out.len()));
        joins[o].conds.extend(out);
    }
    for ji in 0..joins.len() {
        if !matches!(joins[ji].kind, JoinKind::Left | JoinKind::Anti) {
            continue;
        }
        let side = joins[ji].r;
        // (Its row nulled by an outer join inside the side: the column, as that join gives it.)
        let nulled = |at: u32| joins[..ji].iter().any(|j| matches!(j.kind, JoinKind::Left) && at & j.r != 0 && j.scope & !side == 0);
        let direct: Vec<usize> = (0..phvs.len()).filter(|&k| lateral[k] & joins[ji].l != 0 && phv_at[k].1 & !side == 0 && !nulled(phv_at[k].1)).collect();
        if direct.is_empty() {
            continue;
        }
        let conds: Vec<Expr> = std::mem::take(&mut joins[ji].conds)
            .into_iter()
            .map(|e| {
                if !reads(&e) {
                    return e;
                }
                e.transform(&mut |x| {
                    Ok(match x {
                        Expr::Col(g, t) => match direct.iter().find(|&&k| phvs[k].0 == g) {
                            Some(&k) => phvs[k].1.clone(),
                            None => Expr::Col(g, t),
                        },
                        x => x,
                    })
                })
                .expect("a value put in")
            })
            .collect();
        joins[ji].conds = conds;
    }
}

/// `place_lateral_placeholders` once self-join elimination made one item of two: a clause between them that
/// reads a PlaceHolderVar of a value from outside (`c.e = a.k`, a.k = g.x, a and c one table now) is over one
/// item only from here on, and needs g's too, which the PlaceHolderVar doesn't say. It reads the value itself now, and is
/// the condition of the lowest outer or semi join that has the item on its right side and the value on its left; left an
/// inner join's it would be checked above an outer join, and take the rows without a match away. With both on one side of
/// every such join it is an inner join's clause between the two.
pub(super) fn place_merged_clauses(
    clauses: &mut [(Expr, bool)],
    meta: &mut [(Option<usize>, u32, u32)],
    sjs: &mut [Sj],
    phvs: &[(usize, Expr, u32, u32)],
    leaf_of: &[usize],
) {
    let at = phv_eval_at(phvs, leaf_of);
    let lateral = phv_lateral(phvs, leaf_of);
    if lateral.iter().all(|l| *l == 0) {
        return;
    }
    let items = |e: &Expr| {
        e.columns().iter().fold(0u32, |m, &g| {
            m | match leaf_of.get(g) {
                Some(&l) if l != usize::MAX => 1u32 << l.min(31),
                _ => at.iter().find(|(c, _)| *c == g).map_or(0, |x| x.1),
            }
        })
    };
    for ((e, on), m) in clauses.iter_mut().zip(meta.iter_mut()) {
        let it = items(e);
        let read: Vec<usize> = {
            let cols = e.columns();
            (0..phvs.len()).filter(|&k| lateral[k] & !at[k].1 != 0 && cols.contains(&phvs[k].0)).collect()
        };
        // (Where the values come from that aren't the item's.)
        let from = read.iter().fold(0u32, |m, &k| m | lateral[k] & !at[k].1);
        // (Checked above an outer join that nulls the item: the PlaceHolderVar, NULL there with it.)
        if *on || m.0.is_some() || m.2 != 0 || it.count_ones() != 1 || from == 0 {
            continue;
        }
        let above = sjs.iter().position(|s| matches!(s.kind, JoinKind::Left | JoinKind::Anti | JoinKind::Semi) && it & !s.syn_r == 0 && from & !s.syn_r != 0);
        *e = std::mem::replace(e, Expr::Const(crate::types::Value::Null, crate::types::DataType::Unknown))
            .transform(&mut |x| {
                Ok(match x {
                    Expr::Col(g, t) => match read.iter().find(|&&k| phvs[k].0 == g) {
                        Some(&k) => phvs[k].1.clone(),
                        None => Expr::Col(g, t),
                    },
                    x => x,
                })
            })
            .expect("a value put in");
        let now = items(e) | it;
        let Some(j) = above else {
            let below: Vec<Sj> = sjs.iter().filter(|s| it & s.syn_r == 0).cloned().collect();
            let (req, nullable) = delay(now, &below);
            *m = (None, req, nullable);
            continue;
        };
        // (make_outerjoininfo: the join needs what its condition reads, and the outer joins below that null it.)
        let (left, right) = (sjs[j].syn_l, sjs[j].syn_r);
        let (mut min_l, mut min_r) = (sjs[j].min_l | now & left, sjs[j].min_r | now & right);
        for o in &sjs[..j] {
            if min_l & o.syn_r != 0 && o.syn_r & !left == 0 {
                min_l |= o.syn_l | o.syn_r;
            }
            if min_r & o.syn_r != 0 && o.syn_r & !right == 0 {
                min_r |= o.syn_l | o.syn_r;
            }
        }
        (sjs[j].min_l, sjs[j].min_r) = (min_l & !min_r, min_r);
        *on = true;
        *m = (Some(j), if sjs[j].kind == JoinKind::Semi { now } else { now | min_l | min_r }, 0);
    }
    // (Every clause of an outer join is checked where the join is.)
    for m in meta.iter_mut() {
        if let Some(j) = m.0
            && sjs[j].kind != JoinKind::Semi
        {
            m.1 |= sjs[j].min_l | sjs[j].min_r;
        }
    }
}

/// A filter whose clauses can move into a join group: no volatile function, no sublink.
pub(in crate::sql::paths) fn absorbable(pred: &Expr) -> bool {
    let mut ok = !pred.is_volatile();
    pred.walk(&mut |x| {
        if matches!(x, Expr::Subquery(_) | Expr::Agg(..) | Expr::Window(..) | Expr::Srf(..)) {
            ok = false;
        }
    });
    ok
}

/// A clause a relation's scan can check: no value made above the joins.
pub(in crate::sql::paths) fn item_clause(e: &Expr) -> bool {
    let mut ok = true;
    e.walk(&mut |x| ok &= !matches!(x, Expr::Agg(..) | Expr::Window(..) | Expr::Srf(..) | Expr::Grouping(..)));
    ok
}

/// The items for which a clause can't be true when all their columns are NULL
/// (find_nonnullable_rels).
fn strict_items(e: &Expr, item: &dyn Fn(usize) -> u32) -> u32 {
    match e {
        Expr::Col(g, _) => item(*g),
        Expr::And(args) => args.iter().fold(0, |m, a| m | strict_items(a, item)),
        Expr::Or(args) => {
            let mut it = args.iter().map(|a| strict_items(a, item));
            let first = it.next().unwrap_or(0);
            it.fold(first, |m, x| m & x)
        }
        Expr::Call(d, args, _) if d.strict => args.iter().fold(0, |m, a| m | strict_items(a, item)),
        Expr::Cast(x, ..) | Expr::Relabel(x, _) | Expr::Not(x) | Expr::SqlSyntax(x) => strict_items(x, item),
        Expr::IsNull(x, true) => strict_items(x, item),
        Expr::ArrayOp { left, right, all, op } if op.strict && (!*all || crate::sql::paths::reducejoins::saop_nonempty(right)) => {
            strict_items(left, item)
        }
        Expr::InList(x, ..) => strict_items(x, item),
        _ => 0,
    }
}

/// check_outerjoin_delay: the items a pushed-down clause needs, given the outer joins
/// below it, and the items it reads that those joins null.
fn delay(mut req: u32, sjs: &[Sj]) -> (u32, u32) {
    let mut nullable = 0;
    if req == 0 {
        return (0, 0);
    }
    loop {
        let mut more = false;
        for s in sjs {
            if req & s.min_r != 0 {
                let scope = s.min_l | s.min_r;
                if scope & !req != 0 {
                    req |= scope;
                    more = true;
                }
                nullable |= s.min_r;
            }
        }
        if !more {
            return (req, nullable);
        }
    }
}

/// The join tree at `p` as one group (None: not a tree of outer joins worth it, or too
/// many items).
pub(super) fn gather_group(p: &Plan, extra: &[Expr], limit: Limits) -> Option<Group> {
    let width = crate::sql::binder::plan_width(p);
    let mut virt = width;
    let mut leaves = Vec::new();
    let mut joins = Vec::new();
    let mut laterals = Vec::new();
    let mut phvs = Vec::new();
    super::GATHER_FAILED.with(|f| f.set(false));
    let mut flat = false;
    let mut joinlist = Vec::new();
    walk(p, 0, &mut virt, &mut leaves, &mut joins, &mut laterals, &mut phvs, &[], &mut flat, limit, &mut joinlist);
    if leaves.len() < 2 || leaves.len() > MAX_ITEMS || super::GATHER_FAILED.with(|f| f.replace(false)) {
        return None;
    }
    let gw = leaves
        .iter()
        .map(|(pl, off)| off + crate::sql::binder::plan_width(pl))
        .chain(phvs.iter().map(|(c, _, _, _)| c + 1))
        .max()
        .unwrap_or(width)
        .max(width);
    let mut leaf_of = vec![usize::MAX; gw];
    for (i, (pl, off)) in leaves.iter().enumerate() {
        for x in leaf_of
            .iter_mut()
            .take((off + crate::sql::binder::plan_width(pl)).min(gw))
            .skip(*off)
        {
            *x = i;
        }
    }
    // (A PlaceHolderVar's column stands for the items it is evaluated at.)
    let phv_at = phv_eval_at(&phvs, &leaf_of);
    let item = |g: usize| match leaf_of.get(g) {
        Some(&l) if l != usize::MAX => 1u32 << l,
        _ => phv_at.iter().find(|(c, _)| *c == g).map_or(0, |x| x.1),
    };
    let items = |e: &Expr| e.columns().into_iter().fold(0u32, |m, g| m | item(g));
    postpone_lateral_clauses(&mut joins, &items);
    let lateral = phv_lateral(&phvs, &leaf_of);
    place_lateral_placeholders(&mut joins, &phvs, &phv_at, &lateral, &items);
    let mut sjs: Vec<Sj> = Vec::new();
    let mut clauses = Vec::new();
    let mut meta = Vec::new();
    let mut semi_swapped: Vec<usize> = Vec::new();
    for (ji, j) in joins.iter().enumerate() {
        let below = sjs.len();
        if j.kind == JoinKind::Inner {
            // (Inside an outer join's nullable side: a join domain of its own, not the
            // top one.)
            let nested = joins[ji + 1..]
                .iter()
                .any(|o| matches!(o.kind, JoinKind::Left | JoinKind::Anti) && j.scope != 0 && j.scope & !o.r == 0);
            for e in &j.conds {
                // distribute_qual_to_rels: a clause of no column of this level (an outer
                // query's value, an InitPlan's output, a volatile call) holds where it was
                // written (qualscope), unless it is a pseudoconstant one in the top join
                // domain: that one gates the whole plan (an empty set of items here). So
                // inside an outer join's nullable side it gates only that side.
                let it = items(e);
                let pseudo = crate::sql::binder::optimize::pseudo_constant(e);
                let it = if it == 0 && (nested || !pseudo) { j.scope } else { it };
                let (req, nullable) = delay(it, &sjs[..below]);
                clauses.push((e.clone(), false));
                meta.push((None, req, nullable));
            }
            continue;
        }
        // make_outerjoininfo: clause_relids are the join's quals as written, so the
        // columns of an equality a class with a constant replaced count too (`t1.a = t4.a`
        // with `t4.a = 1`: t1 is in the semi join's min_lefthand).
        let clause_items = j.conds.iter().fold(0u32, |m, e| m | items(e))
            | j.pushed.iter().fold(0u32, |m, &g| m | item(g))
            | j.kept.iter().fold(0u32, |m, &g| m | item(g));
        let strict = j.conds.iter().fold(0u32, |m, e| m | strict_items(e, &item));
        let semi = matches!(j.kind, JoinKind::Semi | JoinKind::Anti);
        // (Not what the right side's LATERAL items read: a join relation with LATERAL
        // references left is parameterized by them, join_is_legal's LATERAL checks.)
        let mut min_l = clause_items & j.l;
        let mut min_r = (clause_items | j.inner) & j.r;
        for o in &sjs {
            if j.l & o.syn_r != 0
                && clause_items & o.syn_r != 0
                && (semi || strict & o.min_r == 0)
            {
                min_l |= o.syn_l | o.syn_r;
            }
            if j.r & o.syn_r != 0
                && (clause_items & o.syn_r != 0
                    || clause_items & o.min_l == 0
                    || semi
                    || matches!(o.kind, JoinKind::Semi | JoinKind::Anti)
                    || !o.lhs_strict)
            {
                min_r |= o.syn_l | o.syn_r;
            }
        }
        // (A PlaceHolderVar syntactically inside the right side is evaluated there: its
        // items are all joined before this join.)
        for (k, (_, _, scope, _)) in phvs.iter().enumerate() {
            if *scope & !j.r == 0 {
                min_r |= phv_at[k].1;
            }
        }
        if min_l == 0 {
            min_l = j.l;
        }
        if min_r == 0 {
            min_r = j.r;
        }
        min_l &= !min_r;
        let sj = Sj {
            kind: j.kind,
            syn_l: j.l,
            syn_r: j.r,
            min_l,
            min_r,
            lhs_strict: strict & j.l != 0,
        };
        let me = sjs.len();
        // (`place_lateral_placeholders`: one still reading the column.)
        let own = |e: &Expr| {
            let cols = e.columns();
            items(e).count_ones() == 1 && (0..phvs.len()).any(|k| lateral[k] & !phv_at[k].1 != 0 && cols.contains(&phvs[k].0))
        };
        // (Inside an outer join's nullable side, as for an inner join above.)
        let nested = joins[ji + 1..]
            .iter()
            .any(|o| matches!(o.kind, JoinKind::Left | JoinKind::Anti) && j.scope != 0 && j.scope & !o.r == 0);
        for (k, e) in j.conds.iter().enumerate() {
            let it = items(e);
            // distribute_qual_to_rels: ojscope is NULL for a semi join, so its clause of no column
            // of this level, or of one item, is placed as an inner join's is. (Taken as the semi
            // join's own it was checked at the group's last join: an anti join there kept the rows
            // a false one should have dropped.)
            if j.kind == JoinKind::Semi && it.count_ones() <= 1 && !own(e) {
                let it = if it == 0 && (nested || !crate::sql::binder::optimize::pseudo_constant(e)) { j.scope } else { it };
                let (req, nullable) = delay(it, &sjs[..below]);
                clauses.push((e.clone(), false));
                meta.push((None, req, nullable));
                continue;
            }
            if it & j.l != 0 || it == 0 || e.is_volatile() || own(e) {
                // The join's own condition: checked exactly where it joins (a volatile
                // one too: the binder kept it out of the nullable side).
                clauses.push((e.clone(), true));
                if j.swapped.get(k) == Some(&true) {
                    semi_swapped.push(clauses.len() - 1);
                }
                // (A semi join's clause needs only its own items, as an inner join's:
                // ojscope is NULL for it; join_is_legal keeps it from joining early.)
                let req = if j.kind == JoinKind::Semi { it } else { it | min_l | min_r };
                meta.push((Some(me), req, 0));
            } else {
                // A degenerate one (only the nullable side's items): pushed down there.
                let (req, nullable) = delay(it, &sjs[..below]);
                clauses.push((e.clone(), false));
                meta.push((None, req, nullable));
            }
        }
        sjs.push(sj);
    }
    // A WHERE clause over the whole tree (a Filter above it), pushed down as far as the
    // outer joins below let it.
    for e in extra {
        let (req, nullable) = delay(items(e), &sjs);
        clauses.push((e.clone(), false));
        meta.push((None, req, nullable));
    }
    // A group whose outer joins are all semi joins (`Search::semi_classes`): their
    // equalities are class members as written (process_equivalence adds a clause's
    // operands to their class in that order; the classes then choose the clauses).
    if !sjs.is_empty() && sjs.iter().all(|j| j.kind == JoinKind::Semi) && phvs.is_empty() {
        for i in semi_swapped {
            if let Expr::Call(d, args, t) = &clauses[i].0
                && args.len() == 2
            {
                clauses[i].0 = Expr::Call(d.clone(), vec![args[1].clone(), args[0].clone()], t.clone());
            }
        }
    }
    Some(Group {
        leaves,
        clauses,
        meta,
        sjs,
        laterals,
        phvs,
        kept: joins.iter().filter(|j| !j.kept.is_empty()).map(|j| j.kept.clone()).collect(),
        flat,
        joinlist,
    })
}

/// By column of the group's row, the item it is of (`usize::MAX`: none's).
fn leaves_of(leaves: &[(Plan, usize)]) -> Vec<usize> {
    let mut of = Vec::new();
    for (l, (p, off)) in leaves.iter().enumerate() {
        let end = off + crate::sql::binder::plan_width(p);
        if of.len() < end {
            of.resize(end, usize::MAX);
        }
        of[*off..end].fill(l);
    }
    of
}

/// Each PlaceHolderVar's column and the items it is evaluated at (ph_eval_at): those its
/// expression reads (another PlaceHolderVar's own), else its syntactic scope.
pub(super) fn phv_eval_at(phvs: &[(usize, Expr, u32, u32)], leaf_of: &[usize]) -> Vec<(usize, u32)> {
    let mut out: Vec<(usize, u32)> = Vec::new();
    for (c, e, scope, force) in phvs {
        let mut m = *force;
        for g in e.columns() {
            match leaf_of.get(g) {
                Some(&l) if l != usize::MAX && l < 32 => m |= 1u32 << l,
                _ => m |= out.iter().find(|(x, _)| *x == g).map_or(0, |x| x.1),
            }
        }
        // (find_placeholder_info: ph_eval_at is what it reads within its syntactic scope
        // (phrels); what it reads outside, a LATERAL subquery's lateral references, is its
        // ph_lateral.)
        if *scope != 0 {
            m &= *scope;
        }
        out.push((*c, if m == 0 { *scope } else { m }));
    }
    out
}

/// Each PlaceHolderVar's ph_lateral: the items outside its syntactic scope it reads. (A PlaceHolderVar it reads counts as
/// where that is evaluated, as in pull_varnos: outside, it is a column passed in from there; inside, computed on the way, it
/// brings what it reads from outside itself.)
pub(super) fn phv_lateral(phvs: &[(usize, Expr, u32, u32)], leaf_of: &[usize]) -> Vec<u32> {
    let at = phv_eval_at(phvs, leaf_of);
    let mut out: Vec<(usize, u32)> = Vec::new();
    for (c, e, scope, _) in phvs {
        let mut m = 0u32;
        for g in e.columns() {
            match leaf_of.get(g) {
                Some(&l) if l != usize::MAX && l < 32 => m |= (1u32 << l) & !*scope,
                _ => {
                    let there = at.iter().find(|(x, _)| *x == g).map_or(0, |x| x.1);
                    m |= there & !*scope;
                    if there & *scope != 0 {
                        m |= out.iter().find(|(x, _)| *x == g).map_or(0, |x| x.1);
                    }
                }
            }
        }
        out.push((*c, if *scope == 0 { 0 } else { m }));
    }
    out.into_iter().map(|x| x.1).collect()
}

impl Search<'_, '_, '_> {
    /// join_is_legal: whether the items of `a` and `b` may be joined now, and if so as
    /// which outer join (None: an inner join) and whether `b` is its left side; and
    /// whether the join is legal only with the semi join's right side
    /// unique-ified (it is exactly one side, the other less than the semi join's left side).
    pub(super) fn join_is_legal_u(&self, a: u32, b: u32) -> Option<(Option<usize>, bool, bool)> {
        let j = a | b;
        let mut matched: Option<(usize, bool)> = None;
        let mut unique = false;
        // (create_unique_path succeeds: the side, an item or a join of several, joined
        // by equalities.)
        let uniqueable = |x: u32| {
            self.rel_index(x)
                .is_some_and(|r| self.unique_rel(r, &self.semi_rhs_clauses(x)).is_some())
        };
        let mut must_be_left = false;
        for (i, s) in self.sjs.iter().enumerate() {
            if s.min_r & j == 0 || j & !s.min_r == 0 {
                continue;
            }
            let done = |x: u32| s.min_l & !x == 0 && s.min_r & !x == 0;
            if done(a) || done(b) {
                continue;
            }
            if s.kind == JoinKind::Semi {
                if s.syn_r & !a == 0 && s.syn_r != a {
                    continue;
                }
                if s.syn_r & !b == 0 && s.syn_r != b {
                    continue;
                }
            }
            if s.min_l & !a == 0 && s.min_r & !b == 0 {
                if matched.is_some() {
                    return None;
                }
                matched = Some((i, false));
            } else if s.min_l & !b == 0 && s.min_r & !a == 0 {
                if matched.is_some() {
                    return None;
                }
                matched = Some((i, true));
            } else if s.kind == JoinKind::Semi && s.syn_r == b && uniqueable(b) {
                // (For a semi join, the right side unique-ified joins anything.)
                if matched.is_some() {
                    return None;
                }
                matched = Some((i, false));
                unique = true;
            } else if s.kind == JoinKind::Semi && s.syn_r == a && uniqueable(a) {
                if matched.is_some() {
                    return None;
                }
                matched = Some((i, true));
                unique = true;
            } else {
                if a & s.min_r != 0 && b & s.min_r != 0 {
                    continue;
                }
                if s.kind != JoinKind::Left || j & s.min_l != 0 {
                    return None;
                }
                must_be_left = true;
            }
        }
        if must_be_left {
            match matched {
                Some((i, _)) if self.sjs[i].kind == JoinKind::Left && self.sjs[i].lhs_strict => {}
                _ => return None,
            }
        }
        Some(match matched {
            Some((i, rev)) => (Some(i), rev, unique),
            None => (None, false, false),
        })
    }

    /// The clauses a semi join's right side `x` (one item) is compared by: all of them
    /// between it and the other items (its semi_rhs_exprs are unique-ified together).
    pub(super) fn semi_rhs_clauses(&self, x: u32) -> Vec<usize> {
        let full = (1u32 << self.leaves.len()) - 1;
        self.crossing(x, full & !x)
    }

    /// have_join_order_restriction.
    pub(super) fn order_restriction(&self, a: u32, b: u32) -> bool {
        // A direct LATERAL reference: the join is tried whatever the outer joins say.
        if self.lateral_pair(a, b) {
            return true;
        }
        // (Both needed to compute some PlaceHolderVar: tried whatever else.)
        if self.phvs.iter().any(|p| a & !p.eval_at == 0 && b & !p.eval_at == 0) {
            return true;
        }
        let mut result = false;
        for s in &self.sjs {
            if (s.min_l & !a == 0 && s.min_r & !b == 0)
                || (s.min_l & !b == 0 && s.min_r & !a == 0)
                || (s.min_r & a != 0 && s.min_r & b != 0)
                || (s.min_l & a != 0 && s.min_l & b != 0)
            {
                result = true;
                break;
            }
        }
        if result && (self.legal_joinclause(a) || self.legal_joinclause(b)) {
            result = false;
        }
        result
    }

    /// has_join_restriction: some outer join constrains how `a` joins.
    pub(super) fn has_join_restriction(&self, a: u32) -> bool {
        if self.phvs.iter().any(|p| a & !p.eval_at == 0 && a != p.eval_at) {
            return true;
        }
        // (Residual LATERAL references, or a base relation others read LATERAL values
        // from: its lateral_relids / lateral_referencers.)
        if self.lateral_relids(a) != 0 || self.lateral_referenced(a) {
            return true;
        }
        self.sjs.iter().any(|s| {
            !(s.min_l & !a == 0 && s.min_r & !a == 0)
                && (a & (s.min_l | s.min_r) != 0)
        })
    }

    /// has_legal_joinclause: `a` has a clause to join some other base set by, legally.
    fn legal_joinclause(&self, a: u32) -> bool {
        let all = (1u32 << self.leaves.len()) - 1;
        for l in 0..self.leaves.len() {
            let b = 1u32 << l;
            if a & b != 0 {
                continue;
            }
            // (join_is_legal with its LATERAL checks: a clause to an item whose LATERAL
            // references can't be met from there is no legal one.)
            if self.relevant_clause(a, b)
                && let Some((sj, rev, u)) = self.join_is_legal_u(a, b)
                && self.lateral_legal(a, b, sj, rev, u)
            {
                return true;
            }
        }
        let _ = all;
        false
    }

    /// have_relevant_joinclause: a clause of `a`'s joininfo whose required_relids overlap
    /// `b` (it may need more items before it can be checked: a PlaceHolderVar's ph_eval_at,
    /// a parameterized path's clause).
    pub(super) fn relevant_clause(&self, a: u32, b: u32) -> bool {
        self.clauses.iter().any(|c| c.req & a != 0 && c.req & b != 0) || self.const_ec_relevant(a, b)
    }

    /// The clauses to check at the join of `a` and `b`: those needing items of both and
    /// no others (build_joinrel_restrictlist); clauses of no item or one at the top.
    pub(super) fn general_restrict(&self, a: u32, b: u32) -> Vec<usize> {
        let u = a | b;
        let full = (1u32 << self.leaves.len()) - 1;
        (0..self.clauses.len())
            .filter(|&i| {
                let r = self.clauses[i].req;
                if r.count_ones() <= 1 {
                    return u == full && (r == 0 || self.clauses[i].leaves.count_ones() <= 1);
                }
                r & !u == 0 && r & !a != 0 && r & !b != 0
            })
            .collect()
    }

    /// Whether an outer join in the nullable side of outer join `t` nulls leaf `bit`.
    fn nulled_within(&self, t: usize, bit: u32) -> bool {
        let side = self.sjs[t].syn_r;
        self.sjs.iter().enumerate().any(|(j, s)| {
            let nulls = match s.kind {
                JoinKind::Left => s.syn_r,
                JoinKind::Full => s.syn_l | s.syn_r,
                _ => 0,
            };
            j != t && nulls & bit != 0 && (s.syn_l | s.syn_r) & !side == 0
        })
    }

    /// A clause can parameterize a scan of leaf `l` (join_clause_is_movable_to): not an
    /// outer join's condition moved to its outer side, nor a clause that must see nulls
    /// the leaf would be on the nullable side of.
    pub(super) fn movable_to(&self, c: usize, l: usize) -> bool {
        // (A clause reconsider_outer_join_clauses replaced by a constant TRUE, its sides'
        // restrictions equating both columns with the constant, parameterizes nothing.)
        if self.oj_const_dropped(c) {
            return false;
        }
        if !self.general {
            return true;
        }
        let cl = &self.clauses[c];
        let bit = 1u32 << l;
        match cl.sj {
            // (A semi join's clauses are distributed as an inner join's, no outer_relids:
            // movable to its left side too, which a unique-ified right side then
            // parameterizes.)
            Some(t) if self.sjs[t].kind == JoinKind::Semi => cl.nullable & bit == 0,
            // (Nor below an outer join inside the clause's own that nulls the leaf: its rows
            // without a match there would pass the clause unseen.)
            Some(t) => self.sjs[t].syn_r & bit != 0 && !self.nulled_within(t, bit),
            None => cl.nullable & bit == 0 && cl.req == cl.leaves,
        }
    }
}
