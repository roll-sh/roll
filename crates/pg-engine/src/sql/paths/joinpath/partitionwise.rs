//! Partitionwise join (joinrels.c's try_partitionwise_join, allpaths.c's
//! generate_partitionwise_join_paths): a join group whose FROM items are all partitioned
//! the same way and joined on their partition keys is the Append of the joins of matching
//! partitions, each planned on its own. It competes with the plain join by cost.

use super::partmerge;
use super::*;
use crate::catalog::partition::{PartBound, bound_order};
use crate::sql::plan::PartLevel;

/// One FROM item as partitions: per partition (in bound order) the member plan, or None
/// where plan-time pruning left the partition out.
pub(super) struct Parted {
    strategy: crate::catalog::PartStrategy,
    types: Vec<DataType>,
    bounds: Vec<PartBound>,
    parts: Vec<Option<Plan>>,
    /// Per partition key column, the expressions over the group's row that are it (a
    /// joined item has one per partitioned table in it).
    keys: Vec<Vec<Expr>>,
    /// The partitioned tables' row types.
    rowtypes: Vec<u32>,
    /// The partition key's collations (bounds compare under them).
    colls: Vec<Option<Arc<crate::types::collation::Collation>>>,
}

/// A partitionwise join's Append, as a FROM item of a join above it is partitioned: its
/// scheme, the partition of each child join, the key expressions over its row.
#[derive(Clone)]
pub(in crate::sql::paths) struct PwJoin {
    strategy: crate::catalog::PartStrategy,
    types: Vec<DataType>,
    bounds: Vec<PartBound>,
    idx: Vec<usize>,
    keys: Vec<Vec<Expr>>,
    rowtypes: Vec<u32>,
    colls: Vec<Option<Arc<crate::types::collation::Collation>>>,
}

/// Whether two partition schemes' key columns have the same collations (find_partition_scheme): under others the same bounds
/// hold other rows.
fn same_colls(a: &[Option<Arc<crate::types::collation::Collation>>], b: &[Option<Arc<crate::types::collation::Collation>>]) -> bool {
    a.iter().map(|c| c.as_ref().map(|c| &c.name)).eq(b.iter().map(|c| c.as_ref().map(|c| &c.name)))
}

/// The group at `p` (its items as `outerjoins::walk` finds them when `general`, else as
/// `gather` does) with `items` in their places, in that order. None when the tree hasn't
/// just as many: an item would be put in the place of another one, or of a whole join.
fn with_items(p: &Plan, general: bool, items: Vec<Plan>) -> Option<Plan> {
    let mut items = items.into_iter();
    let out = if general {
        substitute_general(p, &mut items)?
    } else {
        substitute(p, true, &mut items)?
    };
    items.next().is_none().then_some(out)
}

/// The leaves of the join tree at `p`, in `gather`'s order, replaced by `repl`'s plans: what
/// it looks through is looked through here (inner joins, a pulled-up subquery's projection
/// with PlaceHolderVars and its WHERE clauses).
fn substitute(p: &Plan, top: bool, repl: &mut std::vec::IntoIter<Plan>) -> Option<Plan> {
    let inner_join = |p: &Plan| matches!(p, Plan::Join { kind: JoinKind::Inner, params, meta, .. } if params.is_empty() && meta.from_call.is_none());
    match p {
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
        } if params.is_empty() && (*kind == JoinKind::Inner || top) && meta.from_call.is_none() => {
            let (l, r) = if *kind == JoinKind::Inner {
                (substitute(left, false, repl)?, substitute(right, false, repl)?)
            } else {
                (repl.next()?, repl.next()?)
            };
            Some(Plan::Join {
                kind: *kind,
                left: Arc::new(l),
                right: Arc::new(r),
                cond: cond.clone(),
                hash: hash.clone(),
                params: params.clone(),
                nleft: *nleft,
                nright: *nright,
                meta: meta.clone(),
            })
        }
        // (The projection stays over the join of the partitions.)
        Plan::Project { input, exprs }
            if !top
                && crate::sql::plan::phv_projection(p).is_some()
                && match &**input {
                    Plan::Filter { input: j, .. } => inner_join(j),
                    j => inner_join(j) || matches!(j, Plan::Scan(_)),
                } =>
        {
            let input = match &**input {
                Plan::Filter { input: j, pred } => Plan::Filter {
                    input: Arc::new(substitute(j, false, repl)?),
                    pred: pred.clone(),
                },
                j => substitute(j, false, repl)?,
            };
            Some(Plan::Project {
                input: Arc::new(input),
                exprs: exprs.clone(),
            })
        }
        Plan::Filter { input, pred }
            if !top
                && (inner_join(input) || crate::sql::plan::phv_projection(input).is_some())
                && super::outerjoins::absorbable(pred) =>
        {
            Some(Plan::Filter {
                input: Arc::new(substitute(input, false, repl)?),
                pred: pred.clone(),
            })
        }
        _ => repl.next(),
    }
}

/// `substitute` for a group with outer joins inside: its leaves as `outerjoins::walk`
/// finds them (through every join but a full one, and the filters over joins).
fn substitute_general(p: &Plan, repl: &mut std::vec::IntoIter<Plan>) -> Option<Plan> {
    // (A pulled-up subquery's join computing PlaceHolderVars: the projection stays over
    // the join of the partitions, the child join computing its own.)
    if let Some((input, _, _)) = crate::sql::plan::phv_projection(p)
        && let Plan::Project { exprs, .. } = p
    {
        return Some(Plan::Project {
            input: Arc::new(substitute_general(input, repl)?),
            exprs: exprs.clone(),
        });
    }
    match p {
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
        } if (params.is_empty() || meta.lateral_flat) && *kind != JoinKind::Full => {
            let l = substitute_general(left, repl)?;
            let r = substitute_general(right, repl)?;
            Some(Plan::Join {
                kind: *kind,
                left: Arc::new(l),
                right: Arc::new(r),
                cond: cond.clone(),
                hash: hash.clone(),
                params: params.clone(),
                nleft: *nleft,
                nright: *nright,
                meta: meta.clone(),
            })
        }
        Plan::Filter { input, pred }
            if (matches!(&**input, Plan::Join { kind, params, .. } if *kind != JoinKind::Full && params.is_empty())
                || crate::sql::plan::phv_projection(input).is_some())
                && super::outerjoins::absorbable(pred) =>
        {
            Some(Plan::Filter {
                input: Arc::new(substitute_general(input, repl)?),
                pred: pred.clone(),
            })
        }
        _ => repl.next(),
    }
}

/// A member of an inheritance Append as a join leaf: its scan, without a projection that
/// only passes the parent's columns through.
fn member_plan(p: &Arc<Plan>) -> Plan {
    if let Plan::Project { input, exprs } = &**p
        && let Plan::Scan(s) = &**input
        && exprs.len() == crate::sql::binder::plan_width(input)
        && exprs
            .iter()
            .enumerate()
            .all(|(i, e)| matches!(e, Expr::Col(j, _) if *j == i))
        && s.table.columns.len() == exprs.len()
    {
        return (**input).clone();
    }
    (**p).clone()
}

impl Search<'_, '_, '_> {
    /// The leaf as a partitioned table's partitions (see `Parted`).
    pub(super) fn parted(&self, l: usize) -> Option<Parted> {
        let leaf = &self.leaves[l];
        // A partitionwise join below.
        if let Plan::Append { inputs, inh: None, pw: Some(id), .. } = &leaf.plan
            && let Some(pw) = self.pl.pw_joins.borrow().iter().find(|(a, _)| a == id).map(|(_, p)| p.clone())
            && pw.idx.len() == inputs.len()
        {
            let mut parts: Vec<Option<Plan>> = vec![None; pw.bounds.len()];
            for (i, inp) in pw.idx.iter().zip(inputs) {
                parts[*i] = Some((**inp).clone());
            }
            let keys = pw
                .keys
                .iter()
                .map(|alts| alts.iter().map(|e| e.clone().shift_cols(leaf.off as isize)).collect())
                .collect();
            return Some(Parted {
                strategy: pw.strategy,
                types: pw.types,
                bounds: pw.bounds,
                parts,
                keys,
                rowtypes: pw.rowtypes,
                colls: pw.colls,
            });
        }
        // A subquery's projection over the Append (its placeholders: constants and the
        // parent's columns) goes on each partition.
        let (proj, own);
        let (members, inputs, inh) = match &leaf.plan {
            Plan::Append {
                inputs,
                inh: inh @ Some(_),
                ..
            } => {
                proj = None;
                (leaf.members.as_ref()?, inputs, inh.clone())
            }
            Plan::Project { input, exprs } => {
                let Plan::Append {
                    inputs,
                    inh: inh @ Some(_),
                    ..
                } = &**input
                else {
                    return None;
                };
                if exprs.iter().any(|e| {
                    !matches!(e, Expr::Col(..) | Expr::Const(..)) || e.is_volatile()
                }) {
                    return None;
                }
                proj = Some(exprs);
                let need = vec![true; crate::sql::binder::plan_width(input)];
                own = self.pl.members(inputs, &need)?;
                (&own, inputs, inh.clone())
            }
            _ => return None,
        };
        let first = members.first()?;
        // (The deepest partitioned table all the members are in: the one the query names,
        // a partition of it that is partitioned itself having its partitions' scans here,
        // joined as one; or, for those, that partition.)
        let in_all = |oid: u32| {
            members
                .iter()
                .all(|m| m.scan.part.as_ref().is_some_and(|ls| ls.iter().any(|l| l.parent.oid == oid)))
        };
        let level = first
            .scan
            .part
            .as_ref()?
            .iter()
            .find(|l| in_all(l.parent.oid))?
            .clone();
        let level_of = |m: &Member| -> Option<PartLevel> {
            m.scan.part.as_ref()?.iter().find(|l| l.parent.oid == level.parent.oid).cloned()
        };
        let parent = level.parent.clone();
        parent.partkey.as_ref().filter(|_| !level.old_order)?;
        let mut bounds: Vec<PartBound> = level.siblings.clone();
        bounds.push(level.bound.clone());
        {
            let _g = crate::catalog::partition::under(level.colls.clone());
            bounds.sort_by(bound_order);
        }
        // The key over the leaf's (the parent's) row: the members pass the parent's
        // columns through in place.
        let mut keys: Vec<Vec<Expr>> = Vec::new();
        for k in &level.key {
            let mut ok = true;
            let mapped = k
                .clone()
                .transform(&mut |e| {
                    Ok(match e {
                        Expr::Col(c, t) => match first.map.iter().position(|m| *m == Some(c)).and_then(|pc| match proj {
                            None => Some(pc),
                            Some(ex) => ex.iter().position(|e| matches!(e, Expr::Col(j, _) if *j == pc)),
                        }) {
                            Some(pc) => Expr::Col(leaf.off + pc, t),
                            None => {
                                ok = false;
                                Expr::Col(c, t)
                            }
                        },
                        e => e,
                    })
                })
                .ok()?;
            if !ok {
                return None;
            }
            keys.push(vec![mapped]);
        }
        let mut groups: Vec<Vec<Arc<Plan>>> = vec![Vec::new(); bounds.len()];
        for m in members {
            if m.map != first.map {
                return None;
            }
            let lv = level_of(m)?;
            if lv.parent.oid != parent.oid {
                return None;
            }
            let i = bounds.iter().position(|b| *b == lv.bound)?;
            // (A partition that isn't partitioned is one member.)
            if !groups[i].is_empty() && m.scan.part.as_ref().is_some_and(|l| l.first().is_some_and(|f| f.parent.oid == parent.oid)) {
                return None;
            }
            groups[i].push(inputs[m.input].clone());
        }
        let parts: Vec<Option<Plan>> = groups
            .into_iter()
            .map(|g| {
                let plan = match g.len() {
                    0 => return None,
                    1 => match proj {
                        None => member_plan(&g[0]),
                        Some(_) => (*g[0]).clone(),
                    },
                    _ => Plan::Append {
                        inputs: g,
                        inh: inh.clone(),
                        alias: None,
                        pw: None,
                        tree: None,
                    },
                };
                Some(match proj {
                    None => plan,
                    Some(ex) => Plan::Project {
                        input: Arc::new(plan),
                        exprs: ex.clone(),
                    },
                })
            })
            .collect();
        // Every input is a member (none is something else).
        if members.len() != inputs.iter().filter(|i| !matches!(&***i, Plan::Empty { .. })).count() {
            return None;
        }
        Some(Parted {
            rowtypes: vec![parent.rowtype],
            colls: level.colls.clone(),
            strategy: level.strategy,
            types: level.types.clone(),
            bounds,
            parts,
            keys,
        })
    }

    /// have_partkey_equi_join over the group: each partition key column of every leaf is
    /// equated with the others' (an equivalence class; an outer join's own clause).
    fn partkey_equi_join(&self, parted: &[Parted]) -> bool {
        let full = (1u32 << parted.len()) - 1;
        self.partkey_joined(parted).iter().all(|j| connected(j, full))
    }

    /// Per partition key column, which pairs of leaves a clause equates on it.
    fn partkey_joined(&self, parted: &[Parted]) -> Vec<Vec<Vec<bool>>> {
        let nkeys = parted[0].keys.len();
        let n = parted.len();
        let mut out = Vec::new();
        for j in 0..nkeys {
            let keys: Vec<&Vec<Expr>> = parted.iter().map(|p| &p.keys[j]).collect();
            // Leaves joined on key j: by an equality clause between their keys (an outer
            // join's own), or (inner) by an equivalence class of columns.
            let mut joined = vec![vec![false; n]; n];
            for c in &self.clauses {
                if self.kind != JoinKind::Inner && !c.on {
                    continue;
                }
                let Some((x, y, _, _)) = &c.eq else { continue };
                if !(c.hashable || c.mergeable) {
                    continue;
                }
                // (Equal under a nondeterministic collation the partition key isn't under, or
                // the other way round: rows of different partitions may match.)
                let ccoll = match &c.expr {
                    Expr::Call(d, ..) => d.coll.clone(),
                    _ => None,
                };
                let kcoll = parted[0].colls.get(j).cloned().flatten();
                let nondet = |x: &Option<Arc<crate::types::collation::Collation>>| x.as_ref().is_some_and(|c| !c.exact());
                if (nondet(&ccoll) || nondet(&kcoll))
                    && ccoll.as_ref().map(|c| c.name.as_str()) != kcoll.as_ref().map(|c| c.name.as_str())
                {
                    continue;
                }
                let at = |e: &Expr| {
                    keys.iter()
                        .position(|alts| alts.iter().any(|k| key_operand(k).same_as(key_operand(e))))
                };
                if let (Some(a), Some(b)) = (at(x), at(y))
                    && a != b
                {
                    joined[a][b] = true;
                    joined[b][a] = true;
                }
            }
            if self.kind == JoinKind::Inner {
                // (A class under a nondeterministic collation matches a partition key of that
                // collation only, and the other way round: have_partkey_equi_join's
                // collation check.)
                let knondet = parted[0]
                    .colls
                    .get(j)
                    .cloned()
                    .flatten()
                    .filter(|c| !c.exact())
                    .map(|c| c.name.clone());
                for a in 0..n {
                    for b in 0..n {
                        for ka in keys[a] {
                            for kb in keys[b] {
                                if let (Some(x), Some(y)) = (key_col(ka), key_col(kb))
                                    && self.ec[x] == self.ec[y]
                                    && self.ec_nondet_collation(self.ec[x]) == knondet
                                {
                                    joined[a][b] = true;
                                }
                            }
                        }
                    }
                }
            }
            out.push(joined);
        }
        out
    }
}

/// Whether the leaves of `mask` are connected by `joined`'s pairs among themselves.
fn connected(joined: &[Vec<bool>], mask: u32) -> bool {
    let n = joined.len();
    let Some(start) = (0..n).find(|&l| mask >> l & 1 != 0) else {
        return true;
    };
    let mut seen = vec![false; n];
    let mut stack = vec![start];
    seen[start] = true;
    while let Some(a) = stack.pop() {
        for b in 0..n {
            if mask >> b & 1 != 0 && joined[a][b] && !seen[b] {
                seen[b] = true;
                stack.push(b);
            }
        }
    }
    (0..n).all(|l| mask >> l & 1 == 0 || seen[l])
}

impl Planner<'_, '_> {
    /// The group at `p` (whose search is `s`) joined partition by partition: the child
    /// joins' plans and their total cost and rows; None when the group can't be.
    pub(super) fn partitionwise(
        &self,
        p: &Plan,
        s: &Search,
        needed: &[bool],
    ) -> Option<(Vec<Plan>, f64, f64, PwJoin, Option<Vec<Plan>>)> {
        {
            let st = self.ctx.sess.settings.borrow();
            if !st
                .get_raw("enable_partitionwise_join")
                .is_some_and(|v| v == "on" || v == "true")
            {
                return None;
            }
        }
        let parted: Vec<Parted> = (0..s.leaves.len())
            .map(|l| s.parted(l))
            .collect::<Option<_>>()?;
        if parted
            .iter()
            .any(|p| p.rowtypes.iter().any(|r| self.whole_rows.borrow().contains(r)))
        {
            return None;
        }
        let first = &parted[0];
        if parted.iter().any(|p| {
            p.strategy != first.strategy
                || p.types.len() != first.types.len()
                || !same_colls(&p.colls, &first.colls)
                || p.types
                    .iter()
                    .zip(&first.types)
                    .any(|(a, b)| a.without_typmod() != b.without_typmod())
        }) {
            return None;
        }
        if !s.partkey_equi_join(&parted) {
            return None;
        }
        // Different bounds: matched partition by partition where each overlaps at most
        // one of the other side's (partition_bounds_merge).
        if parted.iter().any(|p| p.bounds != first.bounds) {
            return self.partitionwise_merged(p, s, needed, &parted);
        }
        let pw_rels = self.pw_partitioned_sets(s, &parted);
        let mut ordered: Option<Vec<Plan>> = self.pw_order.borrow().as_ref().map(|_| Vec::new());
        let mut wholes: Vec<Option<Plan>> = Vec::new();
        let mut children = Vec::new();
        let mut idx = Vec::new();
        for i in 0..first.bounds.len() {
            let have: Vec<bool> = parted.iter().map(|p| p.parts[i].is_some()).collect();
            let skip = match s.kind {
                // (A group with outer joins inside: only partitions every side has.)
                _ if s.general => {
                    if have.iter().all(|h| !h) {
                        true
                    } else if have.iter().any(|h| !h) {
                        return None;
                    } else {
                        false
                    }
                }
                JoinKind::Inner | JoinKind::Semi => have.iter().any(|h| !h),
                JoinKind::Left | JoinKind::Anti => {
                    if !have[0] {
                        true
                    } else if !have[1] {
                        return None;
                    } else {
                        false
                    }
                }
                JoinKind::Right => {
                    if !have[1] {
                        true
                    } else if !have[0] {
                        return None;
                    } else {
                        false
                    }
                }
                JoinKind::Full => {
                    if !have[0] && !have[1] {
                        true
                    } else if !have[0] || !have[1] {
                        return None;
                    } else {
                        false
                    }
                }
            };
            if skip {
                continue;
            }
            // (Planned again in the child join: its own paths, parameterized ones too.)
            let plans: Vec<Plan> = parted.iter().map(|p| super::lift::unplanned(p.parts[i].clone().unwrap())).collect();
            let mut child = with_items(p, s.general, plans)?;
            let lim = self.pw_limit.get().map(|l| Order {
                keys: Vec::new(),
                complete: true,
                limit: Some(l),
                width: 0,
                hint: false,
            });
            // (Under a LIMIT: each child's cheapest total path too, the Append of those
            // the other candidate.)
            let mut whole = lim.is_some().then(|| child.clone());
            let before_order = child.clone();
            self.absorbed.replace(s.extra.clone());
            self.pw_loop_rows.replace(s.leaves.iter().map(|l| l.rows).collect());
            self.pw_rels.replace(pw_rels.clone());
            let planned = self.plan_joins_with(&mut child, needed, lim.as_ref(), &[]);
            self.pw_loop_rows.take();
            self.pw_rels.take();
            self.absorbed.take();
            planned?;
            if let Some(w) = whole.as_mut() {
                self.absorbed.replace(s.extra.clone());
                self.pw_loop_rows.replace(s.leaves.iter().map(|l| l.rows).collect());
                self.pw_rels.replace(pw_rels.clone());
                let planned = self.plan_joins_with(w, needed, None, &[]);
                self.pw_loop_rows.take();
                self.pw_rels.take();
                self.absorbed.take();
                planned?;
            }
            // (Under an ORDER BY: the child planned in that order too, a Merge Append's
            // member when every one comes out sorted.)
            let ord = self.pw_order.borrow().clone();
            if let Some(o) = ord
                && let Some(list) = ordered.as_mut()
            {
                let mut oc = before_order.clone();
                self.absorbed.replace(s.extra.clone());
                self.pw_loop_rows.replace(s.leaves.iter().map(|l| l.rows).collect());
                self.pw_rels.replace(pw_rels.clone());
                let r = self.plan_joins_with(&mut oc, needed, Some(&o), &[]);
                self.pw_loop_rows.take();
                self.pw_rels.take();
                self.absorbed.take();
                if r == Some(true) {
                    list.push(oc);
                } else {
                    ordered = None;
                }
            }
            children.push(child);
            wholes.push(whole);
            idx.push(i);
        }
        // (The Append of the fractional paths or of the cheapest total ones, whichever
        // reads the LIMIT's rows cheaper.)
        if let Some((c, off)) = self.pw_limit.get()
            && wholes.iter().all(|w| w.is_some())
            && !children.is_empty()
        {
            let cost = |cs: &[Plan]| {
                let (mut st, mut tot, mut rows) = (0.0, 0.0, 0.0);
                for (k, ch) in cs.iter().enumerate() {
                    let e = crate::sql::explain::estimate(&Arc::new(ch.clone()), self.ctx);
                    if k == 0 {
                        st = e.startup;
                    }
                    tot += e.total;
                    rows += e.rows;
                }
                tot += rows * CPU_TUPLE_COST * 0.5;
                let k = (c + off).min(rows.max(1.0));
                st + (tot - st) * k / rows.max(1.0)
            };
            let ws: Vec<Plan> = wholes.into_iter().map(|w| w.unwrap()).collect();
            if cost(&ws) < cost(&children) {
                children = ws;
            }
        }
        if children.is_empty() {
            return None;
        }
        let mut total = 0.0;
        let mut rows = 0.0;
        for c in &children {
            let e = crate::sql::explain::estimate(&Arc::new(c.clone()), self.ctx);
            total += e.total;
            rows += e.rows;
        }
        // cost_append: half a tuple cost per row passed up.
        total += rows * CPU_TUPLE_COST * 0.5;
        // The join's partition key: each item's, as far as the join's row has it.
        let width = needed.len();
        let keys: Vec<Vec<Expr>> = (0..first.keys.len())
            .map(|j| {
                let mut ks: Vec<Expr> = parted
                    .iter()
                    .flat_map(|p| p.keys[j].iter())
                    .filter(|e| e.columns().iter().all(|c| *c < width))
                    .cloned()
                    .collect();
                // (A full join's key is also its sides' keys merged, COALESCE(l, r): a USING
                // column of it, as set_joinrel_partition_key's merged expressions.)
                if s.kind == JoinKind::Full
                    && let [l, r] = parted.as_slice()
                    && let (Some(a), Some(b)) = (merged_key(&l.keys[j]), merged_key(&r.keys[j]))
                    && a.ty() == b.ty()
                    && a.columns().iter().chain(b.columns().iter()).all(|c| *c < width)
                {
                    ks.push(Expr::Coalesce(vec![a.clone(), b.clone()], a.ty()));
                }
                ks
            })
            .collect();
        let pw = PwJoin {
            strategy: first.strategy,
            types: first.types.clone(),
            bounds: first.bounds.clone(),
            idx,
            keys,
            rowtypes: parted.iter().flat_map(|p| p.rowtypes.iter().copied()).collect(),
            colls: first.colls.clone(),
        };
        Some((children, total, rows, pw, ordered))
    }
}

impl Planner<'_, '_> {
    /// try_partitionwise_join for join relations inside an inner join group whose items
    /// aren't all joined partitionwise: Postgres's search gives every join relation of
    /// partitioned items its partitionwise paths (populate_joinrel_with_paths), so some of
    /// the items may join partition by partition below a join that can't (`t1 ⋈ t3` under
    /// a hash join with an item partitioned otherwise). The group is planned again with each
    /// such subset joined first, partitionwise, as one item; the cheapest of those replaces
    /// `orig` when it costs fuzzily less (a path the search would have kept).
    pub(super) fn pw_subset(&self, s: &Search, needed: &[bool], width: usize, orig: Plan) -> Plan {
        let n = s.leaves.len();
        if self.pw_alt.get()
            || !(3..=6).contains(&n)
            || s.kind != JoinKind::Inner
            || s.general
            || !s.phvs.is_empty()
            || !s.extra.is_empty()
            || s.order.is_some()
            || self.pw_limit.get().is_some()
            || s.leaf_of.len() != width
            || s.leaves.iter().any(|l| l.lateral.is_some())
        {
            return orig;
        }
        {
            let st = self.ctx.sess.settings.borrow();
            if !st
                .get_raw("enable_partitionwise_join")
                .is_some_and(|v| v == "on" || v == "true")
            {
                return orig;
            }
        }
        let parted: Vec<bool> = (0..n).map(|l| s.parted(l).is_some()).collect();
        if parted.iter().filter(|x| **x).count() < 2 {
            return orig;
        }
        let base = crate::sql::explain::estimate(&Arc::new(orig.clone()), self.ctx).total;
        let mut best: Option<(f64, Plan)> = None;
        let _alt = super::super::FlagScope::set(&self.pw_alt, true);
        for mask in 1u32..(1u32 << n) - 1 {
            if mask.count_ones() < 2 || (0..n).any(|l| mask >> l & 1 == 1 && !parted[l]) {
                continue;
            }
            let Some(alt) = self.pw_subset_plan(s, mask, needed, width) else { continue };
            let c = crate::sql::explain::estimate(&Arc::new(alt.clone()), self.ctx).total;
            if c * 1.01 < best.as_ref().map_or(base, |b| b.0) {
                best = Some((c, alt));
            }
        }
        best.map_or(orig, |b| b.1)
    }

    /// The group with the items of `mask` joined first (their join planned on its own,
    /// partitionwise), the others joined to it, under a projection back to the group's
    /// columns; None when that join isn't partitionwise.
    fn pw_subset_plan(&self, s: &Search, mask: u32, needed: &[bool], width: usize) -> Option<Plan> {
        let n = s.leaves.len();
        let inside: Vec<usize> = (0..n).filter(|&l| mask >> l & 1 == 1).collect();
        let outside: Vec<usize> = (0..n).filter(|&l| mask >> l & 1 == 0).collect();
        // The new row: the subset's items, then the others, each in the group's order.
        let mut map: Vec<Option<usize>> = vec![None; width];
        let mut pos = 0;
        for &l in inside.iter().chain(&outside) {
            let lf = &s.leaves[l];
            for c in 0..lf.ncols {
                if let Some(m) = map.get_mut(lf.off + c) {
                    *m = Some(pos + c);
                }
            }
            pos += lf.ncols;
        }
        let sub_w: usize = inside.iter().map(|&l| s.leaves[l].ncols).sum();
        let mapped = |e: &Expr| -> Option<Expr> {
            let mut ok = true;
            let out = e
                .clone()
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Col(g, t) => match map.get(g).copied().flatten() {
                            Some(c) => Expr::Col(c, t),
                            None => {
                                ok = false;
                                Expr::Col(g, t)
                            }
                        },
                        x => x,
                    })
                })
                .ok()?;
            ok.then_some(out)
        };
        let (mut sub_conds, mut top_conds) = (Vec::new(), Vec::new());
        for c in s.clauses.iter().filter(|c| !c.derived) {
            let e = mapped(&c.expr)?;
            if c.leaves & !mask == 0 {
                sub_conds.push(e);
            } else {
                top_conds.push(e);
            }
        }
        // (A left-deep tree of inner joins, the clauses on its top: the group planner
        // gathers it as one group.)
        let chain = |items: Vec<Plan>, conds: Vec<Expr>| -> Plan {
            let mut it = items.into_iter();
            let mut acc = it.next().unwrap();
            for p in it {
                let (nl, nr) = (crate::sql::binder::plan_width(&acc), crate::sql::binder::plan_width(&p));
                acc = Plan::Join {
                    kind: JoinKind::Inner,
                    left: Arc::new(acc),
                    right: Arc::new(p),
                    cond: None,
                    hash: None,
                    params: Vec::new(),
                    nleft: nl,
                    nright: nr,
                    meta: Default::default(),
                };
            }
            if let (Plan::Join { cond, .. }, false) = (&mut acc, conds.is_empty()) {
                *cond = Some(if conds.len() == 1 { conds.into_iter().next().unwrap() } else { Expr::And(conds) });
            }
            acc
        };
        let mut need_new = vec![false; pos];
        for (g, &x) in needed.iter().enumerate().take(width) {
            if x && let Some(c) = map[g] {
                need_new[c] = true;
            }
        }
        let mut need_sub = need_new[..sub_w].to_vec();
        for e in &top_conds {
            for c in e.columns() {
                if c < sub_w {
                    need_sub[c] = true;
                }
            }
        }
        let mut sub = chain(inside.iter().map(|&l| s.leaves[l].plan.clone()).collect(), sub_conds);
        self.plan_joins_with(&mut sub, &need_sub, None, &[])?;
        if !matches!(sub, Plan::Append { pw: Some(_), .. }) {
            return None;
        }
        let mut items = vec![sub];
        items.extend(outside.iter().map(|&l| s.leaves[l].plan.clone()));
        let mut top = chain(items, top_conds);
        self.plan_joins_with(&mut top, &need_new, None, &[])?;
        let exprs = (0..width)
            .map(|g| map[g].map(|c| Expr::Col(c, s.col_type(g))))
            .collect::<Option<Vec<_>>>()?;
        Some(Plan::Project {
            input: Arc::new(top),
            exprs,
        })
    }
}

/// The expression a FROM item's partition key column is over its row when null-extended
/// rows count: a full join's merged one (its last COALESCE), else its first.
fn merged_key(alts: &[Expr]) -> Option<&Expr> {
    alts.iter().rev().find(|e| matches!(e, Expr::Coalesce(..))).or(alts.first())
}

/// The row types of the whole-row references (`t.*` as a value) the plan reads: a
/// partitioned table referenced so isn't joined partitionwise
/// (set_base_rel_consider_partitionwise_join).
pub(in crate::sql::paths) fn whole_rows(p: &Plan, out: &mut Vec<u32>) {
    let mut exprs: Vec<&Expr> = Vec::new();
    match p {
        Plan::Project { exprs: e, .. } | Plan::ProjectSet { exprs: e, .. } => exprs.extend(e),
        Plan::Filter { pred, .. } => exprs.push(pred),
        Plan::Scan(s) => exprs.extend(s.filter.iter()),
        Plan::Join { cond, hash, .. } => {
            exprs.extend(cond.iter());
            if let Some((l, r)) = hash {
                exprs.extend(l);
                exprs.extend(r);
            }
        }
        Plan::Sort { keys, .. } => exprs.extend(keys.iter().map(|k| &k.expr)),
        Plan::Agg { groups, aggs, .. } => {
            exprs.extend(groups);
            for a in aggs {
                exprs.extend(&a.args);
            }
        }
        _ => {}
    }
    for e in exprs {
        e.walk(&mut |x| {
            if let Expr::Row(args, DataType::Row(rt)) = x
                && rt.oid != 0
                && args.iter().all(|a| matches!(a, Expr::Col(..)))
                && !out.contains(&rt.oid)
            {
                out.push(rt.oid);
            }
        });
    }
    let kids: Vec<&Arc<Plan>> = match p {
        Plan::Filter { input, .. }
        | Plan::Project { input, .. }
        | Plan::ProjectSet { input, .. }
        | Plan::Agg { input, .. }
        | Plan::Window { input, .. }
        | Plan::Sort { input, .. }
        | Plan::Limit { input, .. }
        | Plan::Distinct { input, .. }
        | Plan::LockRows { input, .. }
        | Plan::Barrier { input, .. } | Plan::Context { input, .. } => vec![input],
        Plan::SetOp { left, right, .. } | Plan::Join { left, right, .. } => vec![left, right],
        Plan::Append { inputs, .. } => inputs.iter().collect(),
        Plan::With { ctes, body, .. } => ctes.iter().map(|(_, c)| c).chain([body]).collect(),
        _ => Vec::new(),
    };
    for k in kids {
        whole_rows(k, out);
    }
}

/// The matched partitions of some of a group's items: per merged partition each item's
/// (None: one an outer join needs, or an anti join's right side, that is missing), and its
/// bounds.
struct Matched {
    rows: Vec<Vec<Option<usize>>>,
    bounds: Vec<PartBound>,
}

/// The items `sub`'s partitions matched along the group's join tree: an outer, semi or
/// anti join's two sides with each other (partition_bounds_merge), each side matched on
/// its own before, and what no such join is over as inner joins. A partition the join can
/// have no rows from is left out where that is seen, as try_partitionwise_join does.
fn pw_match(s: &Search, parted: &[Parted], sub: &[usize]) -> Option<Matched> {
    if let [l] = sub {
        let p = &parted[*l];
        let live: Vec<usize> = (0..p.bounds.len())
            .filter(|&i| p.parts[i].as_ref().is_some_and(|pl| !matches!(pl, Plan::Empty { .. })))
            .collect();
        return Some(Matched {
            rows: live.iter().map(|&i| vec![Some(i)]).collect(),
            bounds: live.iter().map(|&i| p.bounds[i].clone()).collect(),
        });
    }
    let set = |v: &[usize]| v.iter().fold(0u32, |m, l| m | 1u32 << l);
    let of = |m: u32| -> Vec<usize> { sub.iter().copied().filter(|l| m >> l & 1 != 0).collect() };
    let all = set(sub);
    if !s.general {
        let (jt, l, r) = match s.kind {
            JoinKind::Inner => (Jt::Inner, &sub[..sub.len() - 1], &sub[sub.len() - 1..]),
            JoinKind::Left => (Jt::Left, &sub[..1], &sub[1..]),
            JoinKind::Right => (Jt::Left, &sub[1..], &sub[..1]),
            JoinKind::Full => (Jt::Full, &sub[..1], &sub[1..]),
            JoinKind::Semi => (Jt::Semi, &sub[..1], &sub[1..]),
            JoinKind::Anti => (Jt::Anti, &sub[..1], &sub[1..]),
        };
        return pw_merge(parted, sub, jt, (l, pw_match(s, parted, l)?), (r, pw_match(s, parted, r)?));
    }
    // The topmost joins over some of the items (their scopes are apart, or one in the other).
    let over = |sj: &super::outerjoins::Sj| (sj.syn_l | sj.syn_r) & all;
    let mut tops: Vec<&super::outerjoins::Sj> = Vec::new();
    for sj in s.sjs.iter().filter(|sj| sj.syn_l & all != 0 && sj.syn_r & all != 0) {
        match tops.iter().position(|t| over(t) & over(sj) != 0) {
            Some(i) if over(tops[i]) & !over(sj) == 0 && (sj.syn_l | sj.syn_r) & !(tops[i].syn_l | tops[i].syn_r) != 0 => {
                tops.retain(|t| over(t) & over(sj) == 0);
                tops.push(sj);
            }
            Some(_) => {}
            None => tops.push(sj),
        }
    }
    if let [sj] = tops.as_slice()
        && over(sj) == all
    {
        let jt = match sj.kind {
            JoinKind::Left => Jt::Left,
            JoinKind::Semi => Jt::Semi,
            JoinKind::Anti => Jt::Anti,
            _ => return None,
        };
        let (l, r) = (of(sj.syn_l), of(sj.syn_r));
        let (lm, rm) = (pw_match(s, parted, &l)?, pw_match(s, parted, &r)?);
        return pw_merge(parted, sub, jt, (&l, lm), (&r, rm));
    }
    // Inner joins of those and of the other items, in the items' order.
    let mut acc: Option<(Vec<usize>, Matched)> = None;
    let mut left = all;
    while left != 0 {
        let first = left.trailing_zeros();
        let unit = tops.iter().map(|t| over(t)).find(|m| m >> first & 1 != 0).unwrap_or(1 << first);
        left &= !unit;
        let items = of(unit);
        let m = pw_match(s, parted, &items)?;
        acc = Some(match acc {
            None => (items, m),
            Some((a, am)) => {
                let both = of(set(&a) | unit);
                let m = pw_merge(parted, &both, Jt::Inner, (&a, am), (&items, m))?;
                (both, m)
            }
        });
    }
    acc.map(|(_, m)| m)
}

/// Two sides' matched partitions (each with its items, all of them `sub`) matched as `jt`
/// joins them, the outer side first.
fn pw_merge(parted: &[Parted], sub: &[usize], jt: Jt, (l, lm): (&[usize], Matched), (r, rm): (&[usize], Matched)) -> Option<Matched> {
    let side = |m: &Matched| vec![true; m.bounds.len()];
    let (pairs, bounds) = partmerge::merge(
        parted[sub[0]].strategy,
        &partmerge::Side { bounds: &lm.bounds, live: side(&lm) },
        &partmerge::Side { bounds: &rm.bounds, live: side(&rm) },
        jt,
    )?;
    let mut out = Matched { rows: Vec::new(), bounds: Vec::new() };
    for ((a, b), bound) in pairs.into_iter().zip(bounds) {
        let gone = match jt {
            Jt::Inner | Jt::Semi => a.is_none() || b.is_none(),
            Jt::Full => false,
            _ => a.is_none(),
        };
        if gone {
            continue;
        }
        let row = sub
            .iter()
            .map(|x| {
                let of = |items: &[usize], m: &Matched, i: Option<usize>| {
                    items.iter().position(|y| y == x).and_then(|k| m.rows[i?][k])
                };
                of(l, &lm, a).or_else(|| of(r, &rm, b))
            })
            .collect();
        out.rows.push(row);
        out.bounds.push(bound);
    }
    Some(out)
}

impl Planner<'_, '_> {
    /// The partitions of the group's items `sub` (leaves, in order) matched, as `pw_match`
    /// does, then per merged partition its place and each item's partition (None: missing).
    /// None when the bounds don't merge or a partition a join needs is missing
    /// (try_partitionwise_join).
    fn pw_fold(
        &self,
        s: &Search,
        parted: &[Parted],
        sub: &[usize],
    ) -> Option<(Vec<(usize, Vec<Option<usize>>)>, Vec<PartBound>)> {
        let _g = crate::catalog::partition::under(parted[sub[0]].colls.clone());
        let m = pw_match(s, parted, sub)?;
        if m.rows.iter().any(|r| r.iter().any(|x| x.is_none())) {
            return None;
        }
        Some((m.rows.into_iter().enumerate().collect(), m.bounds))
    }

    /// The sets of a group's leaves (two or more, not all) whose join relations are
    /// partitioned (IS_PARTITIONED_REL), for its child joins' searches: their partition
    /// keys equi-joined among them (build_joinrel_partition_info's have_partkey_equi_join)
    /// and their partitions matched with none a join needs missing
    /// (compute_partition_bounds, try_partitionwise_join, which marks the join relation
    /// unpartitioned then: a left join whose outer side has a partition the inner side
    /// lacks isn't, though a join of it with a third item dropping that partition is).
    pub(super) fn pw_partitioned_sets(&self, s: &Search, parted: &[Parted]) -> Option<(usize, Vec<u32>)> {
        let n = parted.len();
        if !(3..=12).contains(&n) {
            return None;
        }
        let joined = s.partkey_joined(parted);
        let mut out = Vec::new();
        for mask in 1u32..(1u32 << n) - 1 {
            if mask.count_ones() < 2 || !joined.iter().all(|j| connected(j, mask)) {
                continue;
            }
            let sub: Vec<usize> = (0..n).filter(|&l| mask >> l & 1 != 0).collect();
            let ok = if sub.iter().all(|&l| parted[l].bounds == parted[sub[0]].bounds) {
                // (The same bounds: matching partitions by place.)
                (0..parted[sub[0]].bounds.len()).all(|i| {
                    let have: Vec<bool> = sub.iter().map(|&l| parted[l].parts[i].is_some()).collect();
                    !s.general || have.iter().all(|h| *h) || have.iter().all(|h| !h)
                })
            } else {
                self.pw_fold(s, parted, &sub).is_some()
            };
            if ok {
                out.push(mask);
            }
        }
        Some((n, out))
    }

    /// `partitionwise` for items partitioned with different bounds: their partitions
    /// matched (partmerge), a side's missing partition an empty relation.
    fn partitionwise_merged(
        &self,
        p: &Plan,
        s: &Search,
        needed: &[bool],
        parted: &[Parted],
    ) -> Option<(Vec<Plan>, f64, f64, PwJoin, Option<Vec<Plan>>)> {
        let first = &parted[0];
        let _g = crate::catalog::partition::under(first.colls.clone());
        let all: Vec<usize> = (0..parted.len()).collect();
        let (rows, bounds) = self.pw_fold(s, parted, &all)?;
        let mut children = Vec::new();
        let mut idx = Vec::new();
        let pw_rels = self.pw_partitioned_sets(s, parted);
        for (i, row) in rows {
            let mut plans = Vec::new();
            for (k, slot) in row.iter().enumerate() {
                let leaf = &s.leaves[k];
                plans.push(match slot.and_then(|j| parted[k].parts[j].clone()) {
                    Some(pl) => super::lift::unplanned(pl),
                    None => Plan::Empty {
                        ncols: leaf.ncols,
                        cols: None,
                        info: None,
                    },
                });
            }
            let mut child = with_items(p, s.general, plans)?;
            self.absorbed.replace(s.extra.clone());
            self.pw_loop_rows.replace(s.leaves.iter().map(|l| l.rows).collect());
            self.pw_rels.replace(pw_rels.clone());
            let lim = self.pw_limit.get().map(|l| Order {
                keys: Vec::new(),
                complete: true,
                limit: Some(l),
                width: 0,
                hint: false,
            });
            let planned = self.plan_joins_with(&mut child, needed, lim.as_ref(), &[]);
            self.pw_loop_rows.take();
            self.pw_rels.take();
            self.absorbed.take();
            planned?;
            children.push(child);
            idx.push(i);
        }
        if children.is_empty() {
            return None;
        }
        let mut total = 0.0;
        let mut rows = 0.0;
        for c in &children {
            let e = crate::sql::explain::estimate(&Arc::new(c.clone()), self.ctx);
            total += e.total;
            rows += e.rows;
        }
        total += rows * CPU_TUPLE_COST * 0.5;
        let width = needed.len();
        let keys: Vec<Vec<Expr>> = (0..first.keys.len())
            .map(|j| {
                let mut ks: Vec<Expr> = parted
                    .iter()
                    .flat_map(|p| p.keys[j].iter())
                    .filter(|e| e.columns().iter().all(|c| *c < width))
                    .cloned()
                    .collect();
                // (A full join's key is also its sides' keys merged, COALESCE(l, r): a USING
                // column of it, as set_joinrel_partition_key's merged expressions.)
                if s.kind == JoinKind::Full
                    && let [l, r] = parted
                    && let (Some(a), Some(b)) = (merged_key(&l.keys[j]), merged_key(&r.keys[j]))
                    && a.ty() == b.ty()
                    && a.columns().iter().chain(b.columns().iter()).all(|c| *c < width)
                {
                    ks.push(Expr::Coalesce(vec![a.clone(), b.clone()], a.ty()));
                }
                ks
            })
            .collect();
        let pw = PwJoin {
            strategy: first.strategy,
            types: first.types.clone(),
            bounds,
            idx,
            keys,
            rowtypes: parted.iter().flat_map(|p| p.rowtypes.iter().copied()).collect(),
            colls: first.colls.clone(),
        };
        Some((children, total, rows, pw, None))
    }
}

/// A LATERAL join's side as partitions: an inheritance Append, under projections and filters
/// (`wraps`, outermost first), whose members are partition scans.
struct LatSide<'a> {
    wraps: Vec<&'a Plan>,
    inh: Option<String>,
    inputs: &'a [Arc<Plan>],
    /// Per member (Empty inputs left out): its place among the inputs, its scan, and the
    /// member column of each of the Append's columns.
    members: Vec<(usize, &'a ScanPlan, Vec<Option<usize>>)>,
}

fn lat_side(p: &Plan) -> Option<LatSide<'_>> {
    let mut wraps = Vec::new();
    let mut x = p;
    loop {
        match x {
            Plan::Project { input, exprs } if !exprs.iter().any(Expr::is_volatile) => {
                wraps.push(x);
                x = input;
            }
            Plan::Filter { input, pred } if !pred.is_volatile() => {
                wraps.push(x);
                x = input;
            }
            _ => break,
        }
    }
    let Plan::Append {
        inputs,
        inh: inh @ Some(_),
        ..
    } = x
    else {
        return None;
    };
    let width = crate::sql::binder::plan_width(x);
    let mut members = Vec::new();
    for (i, inp) in inputs.iter().enumerate() {
        let (sp, proj) = match &**inp {
            Plan::Empty { .. } => continue,
            Plan::Scan(sp) => (&**sp, None),
            Plan::Project { input, exprs } => match &**input {
                Plan::Scan(sp) => (&**sp, Some(exprs)),
                _ => return None,
            },
            _ => return None,
        };
        if sp.part.is_none() || sp.current_of.is_some() || sp.mark.is_some() || sp.limit.is_some() {
            return None;
        }
        let map = (0..width)
            .map(|k| match proj {
                None => Some(k),
                Some(ex) => match ex.get(k) {
                    Some(Expr::Col(j, _)) => Some(*j),
                    _ => None,
                },
            })
            .collect();
        members.push((i, sp, map));
    }
    if members.is_empty() {
        return None;
    }
    Some(LatSide {
        wraps,
        inh: inh.clone(),
        inputs,
        members,
    })
}

/// The side's members by partition of the deepest partitioned table they are all in: that
/// level (of the first member), the partitions' bounds in order, and per partition the
/// members' places among the inputs.
fn lat_groups(side: &LatSide) -> Option<(PartLevel, Vec<PartBound>, Vec<Vec<usize>>)> {
    let in_all = |oid: u32| {
        side.members
            .iter()
            .all(|(_, s, _)| s.part.as_ref().is_some_and(|ls| ls.iter().any(|l| l.parent.oid == oid)))
    };
    let level = side.members[0].1.part.as_ref()?.iter().find(|l| in_all(l.parent.oid))?.clone();
    level.parent.partkey.as_ref().filter(|_| !level.old_order)?;
    let mut bounds: Vec<PartBound> = level.siblings.clone();
    bounds.push(level.bound.clone());
    {
        let _g = crate::catalog::partition::under(level.colls.clone());
        bounds.sort_by(bound_order);
    }
    let mut groups = vec![Vec::new(); bounds.len()];
    for (i, s, _) in &side.members {
        let lv = s.part.as_ref()?.iter().find(|l| l.parent.oid == level.parent.oid)?;
        let b = bounds.iter().position(|b| *b == lv.bound)?;
        groups[b].push(*i);
    }
    Some((level, bounds, groups))
}

/// The side's partition key columns at `level` over the Append's row (plain columns only),
/// the same for every member.
fn lat_keys(side: &LatSide, level: &PartLevel) -> Option<Vec<usize>> {
    let mut out: Option<Vec<usize>> = None;
    for (_, s, map) in &side.members {
        let lv = s.part.as_ref()?.iter().find(|l| l.parent.oid == level.parent.oid)?;
        let mut keys = Vec::new();
        for k in &lv.key {
            let Expr::Col(c, _) = k else { return None };
            keys.push(map.iter().position(|m| *m == Some(*c))?);
        }
        match &out {
            None => out = Some(keys),
            Some(o) if *o == keys => {}
            Some(_) => return None,
        }
    }
    out
}

impl Planner<'_, '_> {
    /// try_partitionwise_join for a LATERAL join of two items (the join search doesn't take
    /// those): a nested loop whose sides are partitioned the same way, the LATERAL side's
    /// clauses equating its partition keys with the other side's, is the Append of the
    /// joins of matching partitions, each a nested loop of its own (each outer row reads
    /// one partition, not them all: cheaper). Whether it made it.
    pub(in crate::sql::paths) fn lateral_partitionwise(&self, p: &mut Plan) -> bool {
        {
            let st = self.ctx.sess.settings.borrow();
            if !st
                .get_raw("enable_partitionwise_join")
                .is_some_and(|v| v == "on" || v == "true")
            {
                return false;
            }
        }
        let Plan::Join {
            kind,
            left,
            right,
            cond,
            hash: None,
            params,
            nleft,
            nright,
            meta,
        } = &*p
        else {
            return false;
        };
        if params.is_empty() || !matches!(kind, JoinKind::Inner | JoinKind::Left) || meta.from_call.is_some() {
            return false;
        }
        let (Some(ls), Some(rs)) = (lat_side(left), lat_side(right)) else {
            return false;
        };
        // (The outer side's row is its Append's: a filter over it at most.)
        if ls.wraps.iter().any(|w| !matches!(w, Plan::Filter { .. })) {
            return false;
        }
        let (Some((llevel, lbounds, lgroups)), Some((rlevel, rbounds, rgroups))) = (lat_groups(&ls), lat_groups(&rs)) else {
            return false;
        };
        if llevel.strategy != rlevel.strategy
            || llevel.types.len() != rlevel.types.len()
            || llevel.types.iter().zip(&rlevel.types).any(|(a, b)| a.without_typmod() != b.without_typmod())
            || !same_colls(&llevel.colls, &rlevel.colls)
            || lbounds != rbounds
            || llevel.colls.iter().chain(&rlevel.colls).flatten().any(|c| !c.exact())
            || [llevel.parent.rowtype, rlevel.parent.rowtype]
                .iter()
                .any(|r| self.whole_rows.borrow().contains(r))
        {
            return false;
        }
        let (Some(lkeys), Some(rkeys)) = (lat_keys(&ls, &llevel), lat_keys(&rs, &rlevel)) else {
            return false;
        };
        // have_partkey_equi_join: each key column equated with the other side's, by a clause
        // every member of the LATERAL side checks (`param = column`, the param the outer
        // side's key column).
        let is_param = |e: &Expr, j: usize| {
            matches!(e, Expr::Outer(1, i, _) if matches!(params.get(*i), Some(Expr::Col(c, _)) if *c == lkeys[j]))
        };
        for j in 0..lkeys.len() {
            let ty = &llevel.types[j];
            let equated = rs.members.iter().all(|(_, s, map)| {
                let Some(rc) = map.get(rkeys[j]).copied().flatten() else {
                    return false;
                };
                let mut parts = Vec::new();
                if let Some(f) = &s.filter {
                    conjuncts(f.clone(), &mut parts);
                }
                parts.iter().any(|q| match q {
                    Expr::Call(d, args, _) if d.name == "=" && args.len() == 2 && !q.is_volatile() => {
                        let col = |e: &Expr| matches!(e, Expr::Col(c, t) if *c == rc && t.without_typmod() == ty.without_typmod());
                        let (a, b) = (key_operand(&args[0]), key_operand(&args[1]));
                        (is_param(a, j) && col(b)) || (col(a) && is_param(b, j))
                    }
                    _ => false,
                })
            });
            if !equated {
                return false;
            }
        }
        let group_plan = |side: &LatSide, g: &[usize]| -> Plan {
            if g.len() == 1 {
                (*side.inputs[g[0]]).clone()
            } else {
                Plan::Append {
                    inputs: g.iter().map(|&i| side.inputs[i].clone()).collect(),
                    inh: side.inh.clone(),
                    alias: None,
                    pw: None,
                    tree: None,
                }
            }
        };
        let wrap = |side: &LatSide, mut inner: Plan| -> Plan {
            for w in side.wraps.iter().rev() {
                inner = match (*w, inner) {
                    // (A projection over the member's own: one projection, the member a
                    // subquery over its scan as the join tree's leaves are.)
                    (Plan::Project { exprs, .. }, Plan::Project { input, exprs: below })
                        if below.iter().all(|e| !e.is_volatile()) =>
                    {
                        Plan::Project {
                            input,
                            exprs: exprs.iter().map(|e| super::lift::subst(e, &below)).collect(),
                        }
                    }
                    (Plan::Project { exprs, .. }, inner) => Plan::Project {
                        input: Arc::new(inner),
                        exprs: exprs.clone(),
                    },
                    (Plan::Filter { pred, .. }, inner) => Plan::Filter {
                        input: Arc::new(inner),
                        pred: pred.clone(),
                    },
                    _ => unreachable!(),
                };
            }
            inner
        };
        let mut children = Vec::new();
        let mut idx = Vec::new();
        for b in 0..lbounds.len() {
            if lgroups[b].is_empty() {
                continue;
            }
            if rgroups[b].is_empty() {
                // (An outer row's partition without the other side's: its rows null-extended,
                // a join this doesn't make.)
                if *kind == JoinKind::Inner {
                    continue;
                }
                return false;
            }
            let l = wrap(&ls, group_plan(&ls, &lgroups[b]));
            let r = wrap(&rs, group_plan(&rs, &rgroups[b]));
            children.push(Arc::new(Plan::Join {
                kind: *kind,
                left: Arc::new(l),
                right: Arc::new(r),
                cond: cond.clone(),
                hash: None,
                params: params.clone(),
                nleft: *nleft,
                nright: *nright,
                meta: meta.clone(),
            }));
            idx.push(b);
        }
        if children.is_empty() {
            return false;
        }
        let pw = PwJoin {
            strategy: llevel.strategy,
            types: llevel.types.clone(),
            bounds: lbounds,
            idx,
            keys: {
                let types = super::super::analyzejoins::col_types(left);
                lkeys.iter().map(|&c| vec![Expr::Col(c, types.get(c).cloned().unwrap_or(DataType::Unknown))]).collect()
            },
            rowtypes: vec![llevel.parent.rowtype, rlevel.parent.rowtype],
            colls: llevel.colls.clone(),
        };
        *p = if children.len() == 1 {
            Arc::try_unwrap(children.pop().unwrap()).unwrap_or_else(|a| (*a).clone())
        } else {
            let id = super::super::next_pw_id();
            self.pw_joins.borrow_mut().push((id, pw));
            Plan::Append {
                inputs: children,
                inh: None,
                alias: None,
                pw: Some(id),
                tree: None,
            }
        };
        true
    }
}

impl Search<'_, '_, '_> {
    /// generate_partitionwise_join_paths for a join relation inside a group with outer
    /// joins (try_partitionwise_join in populate_joinrel_with_paths gives every join
    /// relation of partitioned items its child joins): the relation's items inner-joined
    /// on their own, partitionwise, the Append of the child joins one more path of the
    /// relation, competing with the others by add_path (`t2 ⋈ t3` partition by partition
    /// below the LEFT JOIN of an empty relation). Relations an outer join is made inside
    /// (items of both its sides) aren't taken, nor those that join a semi join's right side to
    /// items not its left ones: that side goes in unique-ified (create_unique_path), its rows
    /// joined as they are would give an outer row once for each match.
    pub(super) fn pw_rel_path(&mut self, ri: usize) {
        let set = self.rels[ri].set;
        let n = self.leaves.len();
        if !self.general
            || set.count_ones() < 2
            || self.pw_rels.is_some()
            || !self.loop_rows.is_empty()
            || self.pl.pw_alt.get()
            || self.pl.pw_limit.get().is_some()
            || !self.phvs.is_empty()
            || !self.extra.is_empty()
            || self.sjs.iter().any(|sj| sj.syn_r & set != 0 && set & !sj.syn_r != 0)
            || (0..n).any(|l| set >> l & 1 == 1 && (self.leaves[l].lateral.is_some() || self.parted(l).is_none()))
        {
            return;
        }
        {
            let st = self.pl.ctx.sess.settings.borrow();
            if !st
                .get_raw("enable_partitionwise_join")
                .is_some_and(|v| v == "on" || v == "true")
            {
                return;
            }
        }
        let inside: Vec<usize> = (0..n).filter(|&l| set >> l & 1 == 1).collect();
        // The relation's row: its items' columns, in the group's order.
        let width = self.leaf_of.len();
        let mut map: Vec<Option<usize>> = vec![None; width];
        let mut layout = Vec::new();
        for &l in &inside {
            let lf = &self.leaves[l];
            for c in 0..lf.ncols {
                if let Some(m) = map.get_mut(lf.off + c) {
                    *m = Some(layout.len());
                }
                layout.push(lf.off + c);
            }
        }
        let mapped = |e: &Expr| -> Option<Expr> {
            let mut ok = true;
            let out = e
                .clone()
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Col(g, t) => match map.get(g).copied().flatten() {
                            Some(c) => Expr::Col(c, t),
                            None => {
                                ok = false;
                                Expr::Col(g, t)
                            }
                        },
                        x => x,
                    })
                })
                .ok()?;
            ok.then_some(out)
        };
        // (Its clauses: no outer join's, none needing items outside it. Beside the first of a
        // class, those the class implies: a join above it checks one equality of the class, so
        // one its equalities with an item outside imply is checked nowhere else.)
        let mut conds = Vec::new();
        let mut classes = Vec::new();
        for (i, c) in self.clauses.iter().enumerate().filter(|(_, c)| !c.derived) {
            let implied = self.clause_ec(c).filter(|e| !classes.contains(e));
            classes.extend(implied);
            let of_class = |d: &Clause| d.derived && implied.is_some() && self.clause_ec(d) == implied;
            for (j, c) in self.clauses.iter().enumerate().filter(|(j, d)| *j == i || of_class(d)) {
                if c.leaves & !set != 0 || c.req & !set != 0 {
                    continue;
                }
                if j == i && (c.on || c.sj.is_some()) {
                    return;
                }
                let Some(e) = mapped(&c.expr) else { return };
                conds.push(e);
            }
        }
        let mut it = inside.iter().map(|&l| self.leaves[l].plan.clone());
        let mut sub = it.next().unwrap();
        for p in it {
            let (nl, nr) = (crate::sql::binder::plan_width(&sub), crate::sql::binder::plan_width(&p));
            sub = Plan::Join {
                kind: JoinKind::Inner,
                left: Arc::new(sub),
                right: Arc::new(p),
                cond: None,
                hash: None,
                params: Vec::new(),
                nleft: nl,
                nright: nr,
                meta: Default::default(),
            };
        }
        if let (Plan::Join { cond, .. }, false) = (&mut sub, conds.is_empty()) {
            *cond = Some(if conds.len() == 1 { conds.into_iter().next().unwrap() } else { Expr::And(conds) });
        }
        let need: Vec<bool> = layout.iter().map(|&g| self.given_by(g, set)).collect();
        let planned = {
            let _alt = super::super::FlagScope::set(&self.pl.pw_alt, true);
            self.pl.plan_joins_with(&mut sub, &need, None, &[])
        };
        if planned.is_none() || !matches!(sub, Plan::Append { pw: Some(_), .. }) {
            return;
        }
        let e = crate::sql::explain::estimate(&Arc::new(sub.clone()), self.pl.ctx);
        let jp = JP {
            node: JNode::Pre {
                plan: Rc::new(sub),
                layout,
            },
            rows: e.rows,
            startup: e.startup,
            total: e.total,
            width: self.rels[ri].width,
            disabled: e.disabled as u32,
            keys: Vec::new(),
            req: 0,
            set,
        };
        self.add_join_path(ri, jp);
    }
}
