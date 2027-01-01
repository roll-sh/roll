//! Declarative partitioning in plans: partition keys over a table's row, the partition
//! constraint levels of a partition, routing trees for inserts, and partition pruning
//! (`partprune`, with the values known at plan time or when the executor runs).

use super::Binder;
use super::place::Place;
use crate::catalog::Table;
use crate::error::Result;
use crate::sql::expr::Expr;
use crate::sql::plan::{PartLeaf, PartLevel, PartRouter, PartRouting, PartTarget};
use crate::types::Value;
use std::sync::Arc;

impl Binder<'_, '_> {
    /// The support function of hash partition key column `k` when its operator class is a
    /// made one whose hash function (FUNCTION 2 for the class's input type) is a made
    /// function (the partition hash then comes from calling it).
    pub(crate) fn hash_support(&self, p: &Table, k: usize) -> Option<Arc<crate::catalog::Function>> {
        self.cat.hash_support_fn(p, k)
    }

    /// A built-in hash support function a made operator class names (FUNCTION 2).
    fn hash_support_builtin(&self, p: &Table, k: usize) -> Option<Arc<crate::sql::func::FuncDef>> {
        let oid = self.cat.hash_support_oid(p, k)?;
        if self.cat.functions.contains_key(&oid) {
            return None;
        }
        crate::sql::func::registry()
            .funcs
            .values()
            .flatten()
            .find(|d| d.oid == oid)
            .cloned()
    }

    /// Key column `k`'s value hashed by its operator class's made or built-in support
    /// function (None: hashed as its type is).
    fn hash_call(&mut self, p: &Table, k: usize, e: Expr) -> Result<Option<Expr>> {
        let seed = Expr::Const(
            Value::Int8(crate::types::hash::PARTITION_SEED as i64),
            crate::types::DataType::Int8,
        );
        if let Some(f) = self.hash_support(p, k) {
            let arg_ty = f.args.first().map(|a| a.1.clone()).unwrap_or_else(|| e.ty());
            let arg = self.coerce_implicit(e, &arg_ty)?;
            let prev = std::mem::replace(&mut self.fmgr_call, true);
            let r = self.user_call(f, vec![arg, seed], -1);
            self.fmgr_call = prev;
            return r.map(Some);
        }
        if let Some(d) = self.hash_support_builtin(p, k) {
            let arg_ty = d.args.first().cloned().unwrap_or_else(|| e.ty());
            let arg = self.coerce_implicit(e, &arg_ty)?;
            return Ok(Some(Expr::Call(d, vec![arg, seed], crate::types::DataType::Int8)));
        }
        Ok(None)
    }

    /// The key before hashing, its types and each hashed column's call over `Col(0)`, when
    /// a column is hashed by a made operator class's support function.
    fn raw_key(&mut self, p: &Arc<Table>, over: &Table) -> Result<Option<Arc<crate::sql::plan::RawPartKey>>> {
        let Some(key) = &p.partkey else {
            return Ok(None);
        };
        if key.strategy != crate::catalog::PartStrategy::Hash
            || !(0..key.cols.len()).any(|i| self.cat.hash_support_oid(p, i).is_some())
        {
            return Ok(None);
        }
        let raw = self.partition_key_values(p, over)?;
        let mut hash = Vec::new();
        for (i, e) in raw.iter().enumerate() {
            hash.push(self.hash_call(p, i, Expr::Col(0, e.ty()))?);
        }
        // Each column's operator class's equality operator, when it is a made one.
        let eq_ops = key
            .cols
            .iter()
            .map(|c| {
                let name = c.opclass.as_ref()?;
                let oc = self
                    .cat
                    .opclasses
                    .values()
                    .find(|o| o.method == 405 && &o.name == name)?;
                let m = self.cat.opmembers.values().find(|m| {
                    !m.func
                        && m.family == oc.family
                        && m.number == 1
                        && m.left == oc.intype
                        && m.right == oc.intype
                })?;
                self.cat.operators.get(&m.object).map(|o| o.name.clone())
            })
            .collect();
        Ok(Some(Arc::new(crate::sql::plan::RawPartKey {
            types: raw.iter().map(|e| e.ty()).collect(),
            key: raw,
            hash,
            eq_ops,
        })))
    }

    /// The types `row_hash` and bound matching take a partitioned table's key as: the key
    /// columns' types, with `void` for columns `partition_key` gives as their hash already
    /// (see `hash_support`).
    pub(crate) fn partition_types(&self, p: &Table) -> Vec<crate::types::DataType> {
        let Some(key) = &p.partkey else {
            return Vec::new();
        };
        key.cols
            .iter()
            .enumerate()
            .map(|(i, c)| {
                if self.hash_support(p, i).is_some() || self.hash_support_builtin(p, i).is_some() {
                    crate::types::DataType::Void
                } else {
                    c.ty.clone()
                }
            })
            .collect()
    }

    /// A partitioned table's key over the row of `over` (the table itself or a descendant).
    /// A hash key column whose operator class has a made support function is its hash
    /// (`support(key, seed)`, as compute_partition_hash_value calls it).
    pub(crate) fn partition_key(&mut self, p: &Arc<Table>, over: &Table) -> Result<Vec<Expr>> {
        let mut out = self.partition_key_values(p, over)?;
        for (i, e) in out.iter_mut().enumerate() {
            if let Some(h) = self.hash_call(p, i, e.clone())? {
                *e = h;
            }
        }
        Ok(out)
    }

    /// A partitioned table's key over the row of `over`, as values.
    fn partition_key_values(&mut self, p: &Arc<Table>, over: &Table) -> Result<Vec<Expr>> {
        let Some(key) = &p.partkey else {
            return Ok(Vec::new());
        };
        let saved = std::mem::take(&mut self.perms);
        let mut out = Vec::new();
        let mut r = Ok(());
        for k in &key.cols {
            match (k.col, &k.expr) {
                (Some(i), _) => {
                    let j = if p.oid == over.oid {
                        i
                    } else {
                        over.column_index(&p.columns[i].name).unwrap_or(i)
                    };
                    out.push(Expr::Col(
                        j,
                        over.columns.get(j).map_or(k.ty.clone(), |c| c.ty.clone()),
                    ));
                }
                (None, Some(d)) => match self.bind_def_at(Place::PartKey(p), d) {
                    Ok(e) => out.push(super::inherit::to_child(e, p, over)),
                    Err(e) => {
                        r = Err(e);
                        break;
                    }
                },
                _ => {}
            }
        }
        self.perms = saved;
        r.map(|_| out)
    }

    /// The partition constraint levels of `t` over its row, from its own bound up to the
    /// partitioned table `top` (None: the root).
    pub(crate) fn partition_levels(
        &mut self,
        t: &Arc<Table>,
        top: Option<u32>,
    ) -> Result<Option<Arc<Vec<PartLevel>>>> {
        let mut out = Vec::new();
        let mut cur = t.clone();
        while let Some(bound) = cur.partbound.clone() {
            if top == Some(cur.oid) {
                break;
            }
            let Some(parent) = cur
                .inherits
                .first()
                .and_then(|p| self.cat.table(*p))
                .cloned()
            else {
                break;
            };
            let Some(level) = self.partition_level(t, &cur, bound, &parent)? else { break };
            out.push(level);
            cur = parent;
        }
        Ok((!out.is_empty()).then(|| Arc::new(out)))
    }

    /// The level of `partition_levels` of `t` that its ancestor (or itself) `cur` is in `parent` by.
    fn partition_level(&mut self, t: &Arc<Table>, cur: &Table, bound: crate::catalog::partition::PartBound, parent: &Arc<Table>) -> Result<Option<PartLevel>> {
        let Some(key) = &parent.partkey else { return Ok(None) };
        let siblings = self
            .cat
            .partitions(parent.oid)
            .into_iter()
            .filter(|o| *o != cur.oid)
            .filter_map(|o| self.cat.table(o).and_then(|s| s.partbound.clone()))
            .collect();
        let colls = crate::catalog::partition::key_collations(&self.cat, parent);
        let raw = self.raw_key(parent, t)?;
        // (Where no function runs, a key compared or hashed by one that a user made is in no known order.)
        let unasked = super::looks_only() && (raw.is_some() || colls.iter().flatten().any(|c| crate::catalog::partition::comparator_fn(c).is_some()));
        Ok(Some(PartLevel {
            strategy: key.strategy,
            key: self.partition_key(parent, t)?,
            types: self.partition_types(parent),
            bound,
            siblings,
            // (`partition::keeps_old_places`, the collations at hand.)
            old_order: unasked || self.cat.partition_old_order.contains(&parent.oid) || colls.iter().flatten().any(|c| c.legacy_hash),
            colls,
            ops: (0..key.cols.len()).map(|i| self.cat.partition_class_operators(parent, i)).collect(),
            unhashable: crate::catalog::partition::unhashable(&self.cat, parent, &self.ctx.search_path),
            raw,
            parent: parent.clone(),
        }))
    }

    /// `partition_level` of `leaf` in `parent`, an ancestor of its: no other ancestor's key is bound.
    pub(crate) fn partition_level_in(&mut self, leaf: &Arc<Table>, parent: u32) -> Result<Option<PartLevel>> {
        let mut cur = leaf.clone();
        loop {
            let Some(up) = cur.inherits.first().and_then(|p| self.cat.table(*p)).cloned() else { return Ok(None) };
            if up.oid == parent {
                let Some(bound) = cur.partbound.clone() else { return Ok(None) };
                return self.partition_level(leaf, &cur, bound, &up);
            }
            cur = up;
        }
    }

    /// Routing for inserts into the partitioned table `root`.
    pub(crate) fn partition_routing(
        &mut self,
        root: &Arc<Table>,
    ) -> Result<Option<Arc<PartRouting>>> {
        if root.partkey.is_none() {
            return Ok(None);
        }
        let mut leaves = Vec::new();
        let router = self.router(root, root, &mut leaves)?;
        let check = self.partition_levels(root, None)?;
        Ok(Some(Arc::new(PartRouting::new(router, leaves, check, self.cat.version))))
    }

    /// Leaf partition `c` of `root` as an INSERT's target.
    pub(crate) fn part_leaf(&mut self, root: &Table, c: &Arc<Table>) -> Result<PartLeaf> {
        let mut rules = self.table_rules(c)?;
        let check = rules.part_check.clone();
        // Routed rows fit by construction; a BEFORE ROW trigger moving one is caught.
        let m = {
            use crate::catalog::trigger_type as tt;
            tt::ROW | tt::BEFORE | tt::INSERT
        };
        if !rules.triggers.iter().any(|t| t.trig.tgtype & m == m) {
            rules.part_check = None;
        }
        let map = (root.columns.iter())
            .map(|rc| match rc.dropped {
                true => None,
                false => c.column_index(&rc.name),
            })
            .collect();
        Ok(PartLeaf { rules, check, map })
    }

    /// Partitioned table `p`, of `root`'s tree, with its partitions; the leaves go to `leaves`.
    pub(crate) fn router(
        &mut self,
        root: &Arc<Table>,
        p: &Arc<Table>,
        leaves: &mut Vec<PartLeaf>,
    ) -> Result<PartRouter> {
        let key = p.partkey.clone().unwrap();
        let key_names = key
            .cols
            .iter()
            .map(|k| match (k.col, &k.expr) {
                (Some(i), _) => p.columns[i].name.clone(),
                // (pg_get_partkeydef_columns, pretty: parenthesized unless a function call.)
                (_, Some(e)) => {
                    let shown = crate::sql::ruleutils::def_shown(self.ctx, Place::Key(p), e, true);
                    let bound = crate::sql::ruleutils::def_tree(self.ctx, Place::Key(p), e);
                    if bound
                        .as_ref()
                        .is_some_and(crate::sql::ruleutils::looks_like_function)
                    {
                        shown
                    } else {
                        format!("({shown})")
                    }
                }
                _ => String::new(),
            })
            .collect();
        let mut parts = Vec::new();
        for oid in self.cat.routing_partitions(p.oid) {
            let Some(c) = self.cat.table(oid).cloned() else {
                continue;
            };
            let bound = c.partbound.clone().unwrap();
            let target = if c.partkey.is_some() {
                PartTarget::Sub(Box::new(self.router(root, &c, leaves)?))
            } else {
                let leaf = self.part_leaf(root, &c)?;
                leaves.push(leaf);
                PartTarget::Leaf(leaves.len() - 1)
            };
            parts.push((bound, target));
        }
        // (FormPartitionKeyDatum sets the key's expressions up for the rows it routes.)
        let exprs = self.partition_key(p, root)?;
        self.note_calls(&exprs);
        Ok(PartRouter {
            table: p.clone(),
            strategy: key.strategy,
            key: exprs,
            key_names,
            types: self.partition_types(p),
            parts,
            colls: crate::catalog::partition::key_collations(&self.cat, p),
            unhashable: crate::catalog::partition::unhashable(&self.cat, p, &self.ctx.search_path),
        })
    }
}

// ── Pruning ──

thread_local! {
    /// enable_partition_pruning, as the statement being bound sees it (`Binder::new`).
    static PRUNING: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Note enable_partition_pruning for the statement bound next on this thread.
pub fn set_pruning(on: bool) {
    PRUNING.with(|p| p.set(on));
}

/// Whether partition pruning with the restriction `quals` (over a member's row) leaves the
/// member out (partprune.c, at each level of the partition tree); never with
/// enable_partition_pruning off.
pub fn pruned(quals: &[Expr], levels: &[PartLevel]) -> bool {
    PRUNING.with(|p| p.get())
        && (0..levels.len()).any(|i| super::partprune::level_pruned(quals, levels, i))
}

/// When a clause's comparison value becomes known: when the executor starts (parameters,
/// stable functions), or only once it runs (an uncorrelated subquery's value).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Known {
    Start,
    Running,
    /// Each time the plan is (re)scanned: parameters from an outer row too (exec
    /// pruning).
    Exec,
}

fn knowable(e: &Expr) -> Option<Known> {
    // (A constant under a COLLATE is a constant: the COLLATE stays.)
    let mut c = e;
    while let Expr::Collate(x, ..) | Expr::Relabel(x, _) = c {
        c = x;
    }
    if matches!(c, Expr::Const(..)) {
        return None;
    }
    let mut k = Some(Known::Start);
    e.walk(&mut |x| match x {
        Expr::Col(..) => k = None,
        // (An outer row's value: known when the plan is rescanned for it.)
        Expr::Outer(..) => k = k.map(|k| k.max(Known::Exec)),
        Expr::Call(d, ..) if d.volatility == 'v' => k = None,
        // A call of a stable function over values known at the start: known then too
        // (its arguments are walked as its params).
        Expr::Subquery(s) if s.call.is_some() && s.kind == crate::sql::expr::SubqueryKind::Scalar => {
            if s.func.is_none_or(|v| v == 'v') {
                k = None;
            }
        }
        Expr::Subquery(s) => {
            if !s.params.is_empty() || s.kind != crate::sql::expr::SubqueryKind::Scalar {
                k = None;
            } else {
                k = k.map(|k| k.max(Known::Running));
            }
        }
        _ => {}
    });
    k
}

/// The clauses with comparison values known `by` then made constants (through `eval`), if
/// any was; None when the clauses have no such value.
pub fn with_known(
    quals: &[Expr],
    by: Known,
    eval: &mut dyn FnMut(&Expr) -> crate::error::Result<Value>,
) -> crate::error::Result<Option<Vec<Expr>>> {
    fn subst(
        e: &Expr,
        by: Known,
        eval: &mut dyn FnMut(&Expr) -> crate::error::Result<Value>,
        any: &mut bool,
    ) -> crate::error::Result<Expr> {
        let mut val = |x: &Expr, any: &mut bool| -> crate::error::Result<Expr> {
            match knowable(x) {
                Some(k) if k <= by => {
                    *any = true;
                    Ok(Expr::Const(eval(x)?, x.ty()))
                }
                _ => Ok(x.clone()),
            }
        };
        Ok(match e {
            Expr::And(items) => Expr::And(
                items
                    .iter()
                    .map(|i| subst(i, by, eval, any))
                    .collect::<crate::error::Result<_>>()?,
            ),
            Expr::Or(items) => Expr::Or(
                items
                    .iter()
                    .map(|i| subst(i, by, eval, any))
                    .collect::<crate::error::Result<_>>()?,
            ),
            Expr::Call(d, args, ty)
                if args.len() == 2 && matches!(d.name, "=" | "<>" | "<" | "<=" | ">" | ">=") =>
            {
                let mut args = vec![val(&args[0], any)?, val(&args[1], any)?];
                // (A timestamptz compared with a date or a timestamp: the comparison reads
                // TimeZone, stable, so the executor prunes with it.)
                for (k, c) in [(0, 1), (1, 0)] {
                    if let Some(key_ty) = tz_cross(&args[k], &args[c]) {
                        *any = true;
                        if let Expr::Const(v, _) = strip_const(&args[c])
                            && let Some((v, ty)) = tz_converted(v, &key_ty, eval)
                        {
                            args[c] = Expr::Const(v, ty);
                        }
                    }
                }
                Expr::Call(d.clone(), args, ty.clone())
            }
            Expr::InList(x, list, neg) => {
                let list = list
                    .iter()
                    .map(|(v, op)| Ok((val(v, any)?, op.clone())))
                    .collect::<crate::error::Result<_>>()?;
                Expr::InList(x.clone(), list, *neg)
            }
            Expr::ArrayOp {
                left,
                right,
                op,
                all,
            } if !matches!(&**right, Expr::Cast(_, from, to, _) if from.is_array() && to.is_array() && from != to) => {
                let mut right = val(right, any)?;
                // (An array of the other time stamp type: its elements converted, as above.)
                if let Some(key_ty) = tz_cross(left, &right) {
                    *any = true;
                    if let Expr::Const(Value::Array(a), _) = strip_const(&right) {
                        let ty = compared_as(&key_ty);
                        let conv: Option<Vec<Value>> = a
                            .items
                            .iter()
                            .map(|v| match v {
                                Value::Null => Some(Value::Null),
                                v => tz_converted(v, &key_ty, eval).map(|(v, _)| v),
                            })
                            .collect();
                        if let Some(vals) = conv {
                            right = Expr::Const(
                                Value::Array(Arc::new(crate::types::array::ArrayValue::from_vec(ty.clone(), vals))),
                                crate::types::DataType::array_of(ty),
                            );
                        }
                    }
                }
                Expr::ArrayOp {
                    left: left.clone(),
                    right: Box::new(right),
                    op: op.clone(),
                    all: *all,
                }
            }
            e => e.clone(),
        })
    }
    fn strip_const(e: &Expr) -> &Expr {
        match e {
            Expr::Relabel(x, _) | Expr::Collate(x, ..) => strip_const(x),
            e => e,
        }
    }
    /// The key's type when `key` reads columns of a date or time stamp type and `other` is a
    /// constant (an array of them) of one that TimeZone relates to it.
    fn tz_cross(key: &Expr, other: &Expr) -> Option<crate::types::DataType> {
        use crate::types::DataType as T;
        if key.columns().is_empty() || !matches!(strip_const(other), Expr::Const(..)) {
            return None;
        }
        let kt = key.ty();
        let ot = match strip_const(other).ty() {
            T::Array(e) => *e,
            t => t,
        };
        match (&kt, &ot) {
            (T::Timestamp(_) | T::Date, T::Timestamptz(_)) | (T::Timestamptz(_), T::Timestamp(_) | T::Date) => Some(kt),
            _ => None,
        }
    }
    /// The type of what `tz_converted` makes for a key of type `key`.
    fn compared_as(key: &crate::types::DataType) -> crate::types::DataType {
        use crate::types::DataType as T;
        if *key == T::Date { T::Timestamp(-1) } else { key.clone() }
    }
    /// What stands between the bounds of a key of type `key` where `v` stands by its instant, which is what the comparison goes by
    /// (`ops::instants`). None: near a clock change, where the keys' instants may not be in the keys' order; that clause prunes nothing
    /// then, for a partition with matching rows could go. (For a date key it is a timestamp: of the day, or within it.)
    fn tz_converted(
        v: &Value,
        key: &crate::types::DataType,
        eval: &mut dyn FnMut(&Expr) -> crate::error::Result<Value>,
    ) -> Option<(Value, crate::types::DataType)> {
        use crate::types::DataType as T;
        const HOUR: i64 = 3_600_000_000;
        const DAY: i64 = 24 * HOUR;
        let mut cast = |v: Value, a: T, b: T| eval(&Expr::Cast(Box::new(Expr::Const(v, a.clone())), a, b, false)).ok();
        let (local, zoned) = (T::Timestamp(-1), T::Timestamptz(-1));
        let out = match (v, key) {
            // (The key is an instant itself.)
            (Value::Date(_), T::Timestamptz(_)) => cast(v.clone(), T::Date, zoned)?,
            (Value::Timestamp(_), T::Timestamptz(_)) => cast(v.clone(), local, zoned)?,
            (Value::Timestamptz(t), _) if !crate::types::datetime::ts_is_finite(*t) => Value::Timestamp(*t),
            (Value::Timestamptz(x), T::Timestamp(_)) => {
                let mut at = |t: i64| match cast(Value::Timestamptz(t), zoned.clone(), local.clone())? {
                    Value::Timestamp(y) => Some(y),
                    _ => None,
                };
                let (y, past) = (at(*x)?, at(x.checked_sub(DAY + HOUR)?)?);
                let mut instant = |y: i64| cast(Value::Timestamp(y), local.clone(), zoned.clone());
                // (Of an hour that comes twice a local time is one instant alone.)
                if instant(y)? != *v {
                    return None;
                }
                // The local times a clock has just skipped are instants after the change, and so after the local times that follow: up to
                // as long after it as it skipped (an hour, in Samoa once a day).
                let skipped = y - past - (DAY + HOUR);
                if skipped > 0 && !matches!(instant(y - skipped)?, Value::Timestamptz(t) if t < *x) {
                    return None;
                }
                Value::Timestamp(y)
            }
            (Value::Timestamptz(x), T::Date) => {
                let Value::Date(day) = cast(v.clone(), zoned.clone(), T::Date)? else { return None };
                let mut begins = |d: i32| match cast(Value::Date(d), T::Date, zoned.clone())? {
                    Value::Timestamptz(t) => Some(t),
                    _ => None,
                };
                let (before, this, next) = (begins(day.checked_sub(1)?)?, begins(day)?, begins(day.checked_add(1)?)?);
                if !(before < this && this <= *x && *x < next) {
                    return None;
                }
                let midnight = (day as i64).checked_mul(DAY)?;
                Value::Timestamp(if this == *x { midnight } else { midnight + DAY / 2 })
            }
            _ => return None,
        };
        Some((out, compared_as(key)))
    }
    let mut any = false;
    let out = quals
        .iter()
        .map(|q| subst(q, by, eval, &mut any))
        .collect::<crate::error::Result<Vec<_>>>()?;
    Ok(any.then_some(out))
}

/// Run-time partition pruning of a member scan: whether the clauses, with the values known
/// `by` then, exclude it.
pub fn pruned_at(
    quals: &[Expr],
    levels: &[PartLevel],
    by: Known,
    eval: &mut dyn FnMut(&Expr) -> crate::error::Result<Value>,
) -> bool {
    match with_known(quals, by, eval) {
        Ok(Some(q)) => pruned(&q, levels),
        _ => false,
    }
}

/// Whether a key passes every level of a partition constraint.
pub fn check_levels(
    levels: &[PartLevel],
    key_of: &mut dyn FnMut(&[Expr]) -> Result<Vec<Value>>,
) -> Result<bool> {
    for l in levels {
        let key = key_of(&l.key)?;
        crate::catalog::partition::check_hashable(&l.unhashable, &key)?;
        let _g = crate::catalog::partition::under(l.colls.clone());
        if !crate::catalog::partition::compared(Ok(crate::catalog::partition::fits(&l.bound, &l.siblings, &key, &l.types)))? {
            return Ok(false);
        }
    }
    Ok(true)
}
