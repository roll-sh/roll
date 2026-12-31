//! The join search, as Postgres's planner does it (allpaths.c's standard_join_search,
//! joinrels.c, joinpath.c): every FROM item of a group of inner joins (or the two sides of
//! an outer join) gets its paths, parameterized index scans included; join relations are
//! built level by level, each with nested loop, hash and merge join paths kept by
//! add_path; the cheapest path of the whole becomes the plan (a projection restores the
//! column order the rest of the query expects).

use super::*;
use crate::sql::joins::{self, In, InKind, JoinGucs, Jt, QualCost, Semi};
use crate::sql::plan::{JoinMeta, JoinMethod};
use crate::sql::costs::PgMulAdd;
use std::rc::Rc;

pub(super) mod foreign;
mod geqo;
mod lift;
mod partial;

/// A pulled-up subquery's expression over the row it reads (`lift::subst`).
pub(super) fn lift_subst(e: &Expr, map: &[Expr]) -> Expr {
    lift::subst(e, map)
}

/// A planned FROM subquery's join with semi / anti joins, as the join tree its level had
/// before planning, its scans to plan again (`lift::bound_tree`); not one reading a value of
/// an enclosing level (as `lift` pulls up none: a correlated sub-select's level stays apart).
/// `any`: one without them too.
/// The clauses pushed into it since go down to its FROM items, as the level's own WHERE did when its semi / anti joins were made
/// (`sublink::pull_up`): an anti join's or an unmade semi join's rows are its left side's.
pub(super) fn bound_semi_tree(cat: &crate::catalog::Catalog, p: &Plan, bound: &[super::BoundTree], any: bool) -> Option<Plan> {
    let (t, _) = lift::bound_tree(p, bound, any)?;
    if lift::semi_tree_reads_outer(&t) {
        return None;
    }
    let pushed = lift::has_pushed(p);
    Some(match lift::unplanned(Arc::unwrap_or_clone(t)) {
        Plan::Filter { input, pred } if pushed => crate::sql::binder::optimize::add_filter(cat, Arc::unwrap_or_clone(input), pred),
        t => t,
    })
}

/// Whether `bound_semi_tree` has a tree for `p`.
pub(super) fn has_bound_semi_tree(p: &Plan, bound: &[super::BoundTree], any: bool) -> bool {
    lift::bound_tree(p, bound, any).is_some_and(|(t, _)| !lift::semi_tree_reads_outer(&t))
}

/// Whether FROM subqueries are pulled up as written (`Limits::lowered`).
pub(super) fn limits_lowered(ctx: &ExecCtx) -> bool {
    Limits::read(ctx).lowered()
}
mod outerjoins;
mod partitionwise;
mod partmerge;
pub(super) use outerjoins::absorbable;
pub(crate) use lift::lateral_pullable;
pub(super) use partitionwise::{PwJoin, whole_rows};

/// Classes from here to `usize::MAX / 2` are an expression's alone (`Search::side_ec`); those past
/// them are of expressions only (`XMember`).
const OWN_CLASS: usize = usize::MAX / 4;

/// At most this many FROM items in a group: the relation sets are bits of a `u32`.
const MAX_ITEMS: usize = 31;

/// An item of a join problem's list (deconstruct_jointree's joinlist): a FROM item of the
/// group (its leaf), or a sub-list whose items are joined into one relation first
/// (make_rel_from_joinlist), where join_collapse_limit kept JOIN syntax from folding into
/// the list above. The sub-list's relations are relations of the same problem all the
/// same: the equivalence classes, the clauses and every path of its join relation are
/// the group's.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum JItem {
    Leaf(usize),
    List(Vec<JItem>),
}

/// deconstruct_recurse's joinlist of a JoinExpr from its sides' lists: one list when it
/// has at most join_collapse_limit items, else its two parts, a side of several items a
/// sub-list.
pub(super) fn join_expr_list(mut l: Vec<JItem>, mut r: Vec<JItem>, limit: usize) -> Vec<JItem> {
    if l.len() + r.len() <= limit {
        l.append(&mut r);
        return l;
    }
    let part = |mut x: Vec<JItem>| if x.len() == 1 { x.pop().unwrap() } else { JItem::List(x) };
    vec![part(l), part(r)]
}

/// A joinlist without the leaf self-join elimination removed (remove_rel_from_joinlist),
/// the leaves after it renumbered.
fn joinlist_without(list: Vec<JItem>, r: usize) -> Vec<JItem> {
    list.into_iter()
        .filter_map(|it| match it {
            JItem::Leaf(l) if l == r => None,
            JItem::Leaf(l) => Some(JItem::Leaf(if l > r { l - 1 } else { l })),
            JItem::List(sub) => Some(JItem::List(joinlist_without(sub, r))),
        })
        // (A sub-list left with no relation goes too.)
        .filter(|it| !matches!(it, JItem::List(sub) if sub.is_empty()))
        .collect()
}

/// Whether a joinlist has a sub-list (else: one problem of all its leaves).
fn joinlist_nested(list: &[JItem]) -> bool {
    list.iter().any(|it| matches!(it, JItem::List(_)))
}

/// geqo and geqo_threshold.
fn geqo_settings(ctx: &ExecCtx) -> (bool, usize) {
    let s = ctx.sess.settings.borrow();
    (
        s.get_raw("geqo").is_none_or(|v| v != "off" && v != "false"),
        s.get_raw("geqo_threshold").and_then(|v| v.parse::<usize>().ok()).unwrap_or(12),
    )
}

/// deconstruct_recurse's joinlist of a FromExpr so far with its next item's: folded in when
/// that is one member, or the list stays within from_collapse_limit counting the items
/// still to come (`remaining`); else the item's list is a sub-list.
pub(super) fn from_item_list(mut list: Vec<JItem>, mut sub: Vec<JItem>, remaining: usize, limit: usize) -> Vec<JItem> {
    if sub.len() <= 1 || list.len() + sub.len() + remaining <= limit {
        list.append(&mut sub);
    } else {
        list.push(JItem::List(sub));
    }
    list
}

/// A join that continues the FROM list of the join above it (a comma of the same
/// FromExpr): an inner join that isn't JOIN syntax nor the top of a pulled-up subquery's
/// own FROM list.
pub(super) fn from_chain(p: &Plan) -> bool {
    matches!(p, Plan::Join { kind: JoinKind::Inner, meta, .. }
        if meta.from_call.is_none() && !join_expr(meta) && !meta.from_top)
}

/// What limits how a join tree folds into one join problem: join_collapse_limit,
/// from_collapse_limit, and for a subtree that continues a FROM list the items of that
/// list still to come after it.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub join: usize,
    pub from: usize,
    pub remaining: usize,
}

impl Limits {
    /// join_collapse_limit and from_collapse_limit (each at least 1).
    pub(super) fn read(ctx: &ExecCtx) -> Limits {
        let s = ctx.sess.settings.borrow();
        let get = |name: &str| s.get_raw(name).and_then(|v| v.parse::<usize>().ok()).map_or(8, |l| l.max(1));
        Limits {
            join: get("join_collapse_limit"),
            from: get("from_collapse_limit"),
            remaining: 0,
        }
    }

    /// A limit below its default: a FROM subquery's join tree may then stay a sub-list, or
    /// keep sub-lists of its own, by how it was written (its JOIN syntax, its FROM
    /// list), which its planned tree no longer has; `lift` pulls it up as its level had
    /// it before planning.
    pub(super) fn lowered(self) -> bool {
        self.join < 8 || self.from < 8
    }

    /// For an item of its own (a side of JOIN syntax, a FROM item).
    pub(super) fn item(self) -> Limits {
        Limits { remaining: 0, ..self }
    }

    /// For a side of a FROM list's comma: its left side continues the list when it is
    /// another comma of it (`from_chain`), with this join's right side still to come.
    pub(super) fn left_of_comma(self, left: &Plan) -> Limits {
        Limits {
            remaining: if from_chain(left) { self.remaining + 1 } else { 0 },
            ..self
        }
    }
}

/// A FROM list's comma's joinlist from its sides' (deconstruct_recurse's FromExpr loop):
/// the left side's list is the list so far when it continues the FROM list, else the
/// list's first item.
pub(super) fn comma_list(left: &Plan, ll: Vec<JItem>, rl: Vec<JItem>, lim: Limits) -> Vec<JItem> {
    let list = if from_chain(left) { ll } else { from_item_list(Vec::new(), ll, lim.remaining + 1, lim.from) };
    from_item_list(list, rl, lim.remaining, lim.from)
}

/// A FROM item of the group: a slice of the group's row.
struct Leaf {
    plan: Plan,
    off: usize,
    ncols: usize,
    /// A table scan whose paths the planner chooses.
    scan: Option<(ScanPlan, Rel)>,
    rows: f64,
    startup: f64,
    total: f64,
    kind: InKind,
    /// Per column (leaf-local): width, the base column it is, a known distinct count.
    cols: Vec<(u32, Option<VarRef>, Option<f64>)>,
    /// An inheritance Append of table scans: its members (for parameterized paths).
    members: Option<Vec<Member>>,
    /// A UNION ALL appendrel's FROM-less arms (`select 0`, RTE_RESULT members once
    /// pulled up): their places among the Append's inputs and their values, members of
    /// its parameterized paths too (a Result whose One-Time Filter is the join clause).
    fromless: Vec<(usize, Vec<Expr>)>,
    /// A LATERAL item: the values (over the group row) it reads as `Outer(1, k)`, and
    /// the items they come from.
    lateral: Option<(Vec<Expr>, u32)>,
    /// A table scan under the projection computing its virtual generated columns in their
    /// own slots (a nullable side's): the projection, put back over the scan chosen.
    proj: Option<Vec<Expr>>,
    /// A system catalog's scan planned as its stand-in table's (`syscat`): the catalog and
    /// its FROM alias, the scan put back as one of it.
    sys: Option<(crate::catalog::system::SysTable, Option<String>)>,
    /// The disabled nodes of the item's own plan (add_path compares them first).
    disabled: u32,
    /// Its estimate's top node has other paths beside it (`PlanEstimate::has_alt`).
    has_alt: bool,
    /// A whole-row mark's width (ROW_MARK_COPY, `Planner::copy_marks`): set_rel_width's
    /// whole-row Var, part of the relation's reltarget and every join's above it.
    whole: u32,
    /// The relation's own rows (rel->rows): a LATERAL item's `rows` are its parameterized
    /// path's, after the join clauses moved into it (`moved`); else the same.
    rel_rows: f64,
    /// A LATERAL item's join clauses checked by its parameterized path (ppi_clauses): the
    /// items besides it each reads and its selectivity where a join relation is sized
    /// (set_joinrel_size_estimates counts them at the join that brings both sides
    /// together); with the clause over the group's row.
    moved: Vec<(u32, f64, Expr)>,
}

/// How many times a LATERAL item's plan reads its value `k` (`Outer(1, k)`, a frame further
/// in under its own LATERAL joins and sub-selects with parameters): pull_vars_of_level's
/// references, one per occurrence.
fn lateral_refs(p: &Plan, k: usize) -> usize {
    fn exprs(e: &Expr, depth: usize, k: usize, n: &mut usize) {
        e.walk(&mut |x| match x {
            Expr::Outer(l, j, _) if *l == depth && *j == k => *n += 1,
            Expr::Subquery(s) => plan(&s.plan, depth + usize::from(!s.params.is_empty()), k, n),
            _ => {}
        });
    }
    fn plan(p: &Plan, depth: usize, k: usize, n: &mut usize) {
        let mut es = Vec::new();
        crate::sql::explain::node_exprs(p, &mut es);
        for e in es {
            exprs(e, depth, k, n);
        }
        match p {
            Plan::Join { left, right, params, .. } if !params.is_empty() => {
                plan(left, depth, k, n);
                plan(right, depth + 1, k, n);
            }
            _ => {
                for c in crate::sql::explain::plan_inputs(p) {
                    plan(c, depth, k, n);
                }
            }
        }
    }
    let mut n = 0;
    plan(p, 1, k, &mut n);
    n
}

/// A UNION ALL arm without FROM computing plain values (`select 0`): its values.
fn fromless_arm(p: &Plan) -> Option<&Vec<Expr>> {
    let Plan::Project { input, exprs } = p else { return None };
    if !matches!(&**input, Plan::One) {
        return None;
    }
    let mut plain = true;
    for e in exprs {
        plain &= !e.is_volatile() && !e.has_outer_refs() && e.columns().is_empty();
        e.walk(&mut |x| plain &= !matches!(x, Expr::Subquery(_) | Expr::Param(..) | Expr::Agg(..) | Expr::Srf(..)));
    }
    plain.then_some(exprs)
}

/// A FROM item that is a table scan computing virtual generated columns in their slots
/// (`binder::select::materialize_virtuals`): the scan and the projection.
fn virtual_proj(p: &Plan) -> Option<(&ScanPlan, &Vec<Expr>)> {
    let Plan::Project { input, exprs } = p else {
        return None;
    };
    let Plan::Scan(sp) = &**input else {
        return None;
    };
    let ok = exprs.iter().enumerate().all(|(k, e)| match e {
        Expr::Col(j, _) => *j == k,
        _ => sp.table.columns.get(k).is_some_and(|c| c.virtual_gen),
    });
    (ok && exprs.len() == crate::sql::binder::plan_width(input)).then_some((sp, exprs))
}

/// A member scan of an inheritance Append leaf.
struct Member {
    /// Its place among the Append's inputs.
    input: usize,
    scan: ScanPlan,
    rel: Rel,
    /// The member column of each of the leaf's (parent) columns.
    map: Vec<Option<usize>>,
    /// What each of the leaf's columns is over the member's row (a UNION ALL member's
    /// projection: an expression of its columns).
    exprs: Vec<Option<Expr>>,
}

/// A join clause of the group, over the group's row.
#[derive(Clone)]
struct Clause {
    expr: Expr,
    leaves: u32,
    /// `a = b` with the sides over different leaves: (a, b, a's leaves, b's leaves).
    eq: Option<(Expr, Expr, u32, u32)>,
    hashable: bool,
    mergeable: bool,
    /// An equivalence class's equality (a btree family's `=`): mergeable, or under a
    /// nondeterministic collation (whose classes are kept apart from other collations').
    ecable: bool,
    /// Its operator has a commutator: a merge or hash clause with its outer side on the
    /// right is usable (select_mergejoin_clauses / hash_inner_and_outer).
    commutes: bool,
    cost: f64,
    /// An outer join's own clause (ON), not one pushed down to it.
    on: bool,
    /// An equality its equivalence class implies, not written in the query.
    derived: bool,
    /// The outer join this is the condition of (`outerjoins`), the items the clause needs
    /// joined before it is checked, and the items whose null-extended rows it must see.
    sj: Option<usize>,
    req: u32,
    nullable: u32,
    /// The selectivities of the restrictions extracted from this OR clause for single
    /// items (`or_restrictions`), which its own selectivity is divided by in turn so the
    /// join's size stays as it was.
    sel_div: Vec<f64>,
    /// A mergeable `name = text` equality (`Search::ec_name_text`), known once.
    name_text: bool,
}

/// Whether a clause is a mergeable `name = text` equality.
fn mergeable_name_text(mergeable: bool, eq: &Option<(Expr, Expr, u32, u32)>) -> bool {
    mergeable
        && eq
            .as_ref()
            .is_some_and(|(a, b, _, _)| crate::sql::binder::optimize::name_text_pair(&a.ty(), &b.ty()))
}

/// A pathkey of the group: an equivalence class and a direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GKey {
    ec: usize,
    desc: bool,
    nulls_first: bool,
    /// `PathKey::op`: a merge join can go by such an order on both sides, an ORDER BY isn't in it.
    op: Option<&'static str>,
}

/// A join candidate's clause lists and pathkeys: short, and most candidates are turned
/// away before a path is made of them, so they stay inline until one is.
type Ids = smallvec::SmallVec<[usize; 8]>;
type Sides = smallvec::SmallVec<[(usize, bool); 4]>;
type Keys = smallvec::SmallVec<[GKey; 4]>;

#[derive(Clone)]
enum JNode {
    /// A scan leaf by one of its paths; parameterized: the outer expressions (over the
    /// group row) its `Outer(1, k)` values are.
    Scan {
        leaf: usize,
        path: Path,
        params: Vec<Expr>,
        /// The join clauses the scan enforces.
        enforced: Vec<usize>,
        rel: Rc<Rel>,
    },
    Opaque {
        leaf: usize,
        /// What the leaf's top node is (rescan costs).
        kind: InKind,
        /// A LATERAL item's values from the outer side (over the group row).
        params: Vec<Expr>,
        /// An append relation's members merged in this order (over the leaf's row): a
        /// Merge Append path (generate_orderedappend_paths), whether its members were
        /// picked for a fast start.
        merged: Option<Rc<(Vec<SortKey>, bool)>>,
        /// A FROM subquery read by another of its final paths than the cheapest
        /// (set_subquery_pathlist): the item's plan for it (its `Barrier`'s `path` set).
        sub: Option<Rc<Plan>>,
    },
    /// An inheritance Append leaf as parameterized scans of its members (in `members`
    /// order).
    Append {
        leaf: usize,
        scans: Vec<(Path, Rc<Rel>)>,
        params: Vec<Expr>,
        enforced: Vec<usize>,
        /// The FROM-less arms (`Leaf::fromless`): their places among the inputs and the
        /// join clauses each checks, a Result's One-Time Filter.
        fromless: Vec<(usize, Vec<Expr>)>,
    },
    Material(Rc<JP>),
    /// A join relation's partitionwise path (generate_partitionwise_join_paths): the
    /// Append of its child joins, planned on their own, and the group columns it returns.
    Pre { plan: Rc<Plan>, layout: Vec<usize> },
    /// A Memoize over a parameterized inner path: its cache keys (over the group row),
    /// mode, single-row-ness and rescan costs.
    Memoize {
        input: Rc<JP>,
        keys: Vec<Expr>,
        binary: bool,
        singlerow: bool,
        rescan: (f64, f64),
    },
    /// A semi join's right side made unique on its join columns (create_unique_path):
    /// hashed (HashAggregate) or sorted (Unique over a Sort).
    Unique {
        input: Rc<JP>,
        hashed: bool,
        /// The columns it returns: its keys (the first `nkeys`, with no `exprs`), what the
        /// expressions read, then the other columns needed above it, passed through from
        /// each group's first row (the unique path's target is the relation's reltarget).
        cols: Vec<usize>,
        nkeys: usize,
        /// Expressions (over the group's columns) it is also made unique on, sorted: every
        /// key is one then, and `cols` all pass through (semi_rhs_exprs that aren't Vars).
        exprs: Vec<Expr>,
        /// Per key, the nondeterministic collation it is made unique under (empty: none).
        nondet: Vec<Option<String>>,
    },
    /// A Foreign Scan of a join its wrapper runs remotely; in a level with row marks, the
    /// local join path EvalPlanQual rechecks with (fdw_outerpath).
    Foreign { info: std::sync::Arc<crate::ext::postgres_fdw::join::RelInfo>, epq: Option<Rc<JP>> },
    Join {
        method: JoinMethod,
        jt: Jt,
        outer: Rc<JP>,
        inner: Rc<JP>,
        /// Clauses checked by the join itself (by index), and the hash / merge ones.
        quals: Vec<usize>,
        keys: Vec<usize>,
        /// Explicit sorts of the inputs (merge joins).
        outer_sort: Option<Vec<GKey>>,
        inner_sort: Option<Vec<GKey>>,
        material: bool,
        inner_unique: bool,
        semi: Option<Semi>,
        indexed: bool,
        scansel: Option<(f64, f64, f64, f64)>,
        rows: f64,
        batches: u32,
        /// A hash join costed with a clause's bucket statistics as an earlier hash path
        /// left them (`Search::buckets`): the bucket size fraction and MCV frequency used.
        bucket: Option<(f64, f64)>,
        /// The clauses the scans under it check, and its own when it is parameterized
        /// (`enforced_of`, `join_enforced`).
        enforced: Vec<usize>,
    },
}

/// A path of a group relation.
#[derive(Clone)]
struct JP {
    node: JNode,
    rows: f64,
    startup: f64,
    total: f64,
    width: u32,
    disabled: u32,
    keys: Vec<GKey>,
    /// Leaves a parameterized path needs values from.
    req: u32,
    set: u32,
}

impl JP {
    /// The path a Memoize caches (else this one).
    fn memoized(&self) -> &JP {
        match &self.node {
            JNode::Memoize { input, .. } => input,
            _ => self,
        }
    }

    fn input(&self) -> In {
        In {
            rows: self.rows,
            startup: self.startup,
            total: self.total,
            width: self.width,
            disabled: self.disabled,
            kind: match &self.node {
                JNode::Material(_) => InKind::Material,
                JNode::Memoize { rescan, .. } => InKind::Memoize(rescan.0, rescan.1),
                JNode::Opaque { kind, .. } => *kind,
                JNode::Append { .. } | JNode::Unique { .. } | JNode::Pre { .. } | JNode::Foreign { .. } => InKind::Plain,
                JNode::Join {
                    method: JoinMethod::Hash,
                    batches,
                    ..
                } => InKind::HashJoin(*batches),
                JNode::Join { .. } => InKind::Join,
                // (Sequential and bitmap scans can't mark and restore; index scans and
                // sorts can.)
                JNode::Scan { path, .. } => match path.kind {
                    PathKind::Seq | PathKind::Bitmap(_) | PathKind::Tid(..) | PathKind::TidRange(_) => {
                        InKind::NoMark
                    }
                    _ => InKind::Plain,
                },
            },
        }
    }
}

/// A relation of the search: a set of leaves.
struct JRel {
    set: u32,
    rows: f64,
    width: u32,
    paths: Vec<Rc<JP>>,
    /// Parameterized paths (base relations: the cheapest for each set of required leaves;
    /// join relations: those add_path keeps).
    param: Vec<Rc<JP>>,
    /// Its leaves in the order its target list has their columns (build_joinrel_tlist over
    /// the first pair make_join_rel built it from: the first input's, then the second's).
    tl: Vec<usize>,
    /// Its partial paths (partial_pathlist: rows per worker), with their workers.
    partial: Vec<(Rc<JP>, usize)>,
}

/// add_path for group paths (parameterized ones keep to their own required set).
/// Whether a FROM item's plan checks clause `q` (over its row) already: its scan's filter,
/// every member of its Append, through a member's projection of columns.
fn has_qual(p: &Plan, q: &Expr) -> bool {
    let in_parts = |f: &Expr, q: &Expr| {
        let mut parts = Vec::new();
        conjuncts(f.clone(), &mut parts);
        parts.iter().any(|x| super::analyzejoins::same_qual(x, q))
    };
    match p {
        Plan::Scan(sp) => sp.filter.as_ref().is_some_and(|f| in_parts(f, q)),
        Plan::Filter { input, pred } => in_parts(pred, q) || has_qual(input, q),
        Plan::Append { inputs, inh: Some(_), .. } => !inputs.is_empty() && inputs.iter().all(|i| has_qual(i, q)),
        Plan::Project { input, exprs } if exprs.iter().all(|e| matches!(e, Expr::Col(..))) => {
            let mapped = q
                .clone()
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Col(i, t) => match exprs.get(i) {
                            Some(Expr::Col(j, _)) => Expr::Col(*j, t),
                            _ => Expr::Col(i, t),
                        },
                        x => x,
                    })
                })
                .unwrap();
            has_qual(input, &mapped)
        }
        _ => false,
    }
}

fn add_jpath(list: &mut Vec<Rc<JP>>, new: JP, startup: bool) {
    add_jpath_rows(list, new, startup, true)
}

/// compare_path_costs_fuzzily over (startup, total, disabled nodes).
#[inline]
fn fuzzy_costs(a: (f64, f64, u32), b: (f64, f64, u32), fuzz: f64, startup: bool) -> CostCmp {
    if a.2 != b.2 {
        return if a.2 < b.2 { CostCmp::Better1 } else { CostCmp::Better2 };
    }
    if a.1 > b.1 * fuzz {
        if startup && b.0 > a.0 * fuzz {
            return CostCmp::Different;
        }
        return CostCmp::Better2;
    }
    if b.1 > a.1 * fuzz {
        if startup && a.0 > b.0 * fuzz {
            return CostCmp::Different;
        }
        return CostCmp::Better1;
    }
    if a.0 > b.0 * fuzz {
        return CostCmp::Better2;
    }
    if b.0 > a.0 * fuzz {
        return CostCmp::Better1;
    }
    CostCmp::Equal
}

/// compare_pathkeys of two group paths' keys.
#[inline]
fn cmp_gkeys(a: &[GKey], b: &[GKey]) -> KeysCmp {
    let n = a.len().min(b.len());
    if a[..n] != b[..n] {
        return KeysCmp::Different;
    }
    match a.len().cmp(&b.len()) {
        Ordering::Equal => KeysCmp::Equal,
        Ordering::Greater => KeysCmp::Better1,
        Ordering::Less => KeysCmp::Better2,
    }
}

/// What add_path makes of a new path against one in the list.
#[derive(PartialEq, Clone, Copy)]
enum Verdict {
    Both,
    RemoveOld,
    Reject,
}

/// A path as add_path compares it: its costs, rows and keys.
#[derive(Clone, Copy)]
struct Cand<'k> {
    startup: f64,
    total: f64,
    disabled: u32,
    rows: f64,
    keys: &'k [GKey],
}

/// add_path's comparison of a new path with an old one of its parameterization.
#[inline]
fn jpath_verdict(new: &Cand, old: &JP, startup: bool, by_rows: bool) -> Verdict {
    let (nr, or) = if by_rows { (new.rows, old.rows) } else { (0.0, 0.0) };
    let (nc, oc) = ((new.startup, new.total, new.disabled), (old.startup, old.total, old.disabled));
    let cc = fuzzy_costs(nc, oc, FUZZ, startup);
    if cc == CostCmp::Different {
        return Verdict::Both;
    }
    let kc = cmp_gkeys(new.keys, &old.keys);
    if kc == KeysCmp::Different {
        return Verdict::Both;
    }
    match cc {
        CostCmp::Equal => match kc {
            KeysCmp::Better1 if nr <= or => Verdict::RemoveOld,
            KeysCmp::Better1 => Verdict::Both,
            KeysCmp::Better2 if nr < or => Verdict::Both,
            KeysCmp::Better2 => Verdict::Reject,
            _ => {
                if nr < or {
                    Verdict::RemoveOld
                } else if nr > or {
                    Verdict::Reject
                } else if fuzzy_costs(nc, oc, 1.0000000001, startup) == CostCmp::Better1 {
                    Verdict::RemoveOld
                } else {
                    Verdict::Reject
                }
            }
        },
        CostCmp::Better1 if kc != KeysCmp::Better2 && nr <= or => Verdict::RemoveOld,
        CostCmp::Better2 if kc != KeysCmp::Better1 && nr >= or => Verdict::Reject,
        _ => Verdict::Both,
    }
}

/// Whether add_path of a path like `new`, parameterized by `req`, would change `list`: false
/// only when a path in it rejects the new one before the new one has removed any (then
/// add_path leaves the list as it is, and the path needn't be made).
fn would_add(list: &[Rc<JP>], new: &Cand, req: u32, startup: bool, by_rows: bool) -> bool {
    for old in list.iter().filter(|o| o.req == req) {
        match jpath_verdict(new, old, startup, by_rows) {
            Verdict::Reject => return false,
            Verdict::RemoveOld => return true,
            Verdict::Both => {}
        }
    }
    true
}

/// add_path, comparing the paths' rows or not (parameterized join paths: Postgres's of
/// one parameterization have their ParamPathInfo's rows, all the same).
fn add_jpath_rows(list: &mut Vec<Rc<JP>>, new: JP, startup: bool, by_rows: bool) {
    let mut insert_at = 0;
    let mut i = 0;
    while i < list.len() {
        let old = &list[i];
        if old.req != new.req {
            i += 1;
            continue;
        }
        let cand = Cand {
            startup: new.startup,
            total: new.total,
            disabled: new.disabled,
            rows: new.rows,
            keys: &new.keys,
        };
        match jpath_verdict(&cand, old, startup, by_rows) {
            Verdict::RemoveOld => {
                list.remove(i);
            }
            v => {
                if new.disabled > old.disabled || (new.disabled == old.disabled && new.total >= old.total) {
                    insert_at = i + 1;
                }
                i += 1;
                if v == Verdict::Reject {
                    return;
                }
            }
        }
    }
    list.insert(insert_at.min(list.len()), Rc::new(new));
}

fn cheaper(a: &JP, b: &JP, startup: bool) -> bool {
    if a.disabled != b.disabled {
        return a.disabled < b.disabled;
    }
    let (x, y, x2, y2) = if startup {
        (a.startup, b.startup, a.total, b.total)
    } else {
        (a.total, b.total, a.startup, b.startup)
    };
    if x != y {
        return x < y;
    }
    x2 < y2
}

/// set_cheapest: the cheapest unparameterized path by total (or startup) cost.
fn cheapest_of(list: &[Rc<JP>], startup: bool) -> Option<&Rc<JP>> {
    let mut best: Option<&Rc<JP>> = None;
    for p in list.iter().filter(|p| p.req == 0) {
        if best.is_none_or(|b| cheaper(p, b, startup)) {
            best = Some(p);
        }
    }
    best
}

struct Search<'s, 'c, 'a> {
    pl: &'s Planner<'c, 'a>,
    g: JoinGucs,
    leaves: Vec<Leaf>,
    clauses: Vec<Clause>,
    /// The group column of each leaf column, and the leaf of each group column.
    leaf_of: Vec<usize>,
    /// The group's columns needed above it.
    needed: Vec<bool>,
    /// Equivalence class of each group column (a singleton unless equated).
    ec: Vec<usize>,
    /// Each class's collation by name (ec_collation), at its number: the one its clauses
    /// compare under (None: not collatable, or a singleton). Clauses of another collation
    /// make no class with it (process_equivalence keeps them apart).
    ec_coll: Vec<Option<String>>,
    /// Each group column's collation by name; None: not known (`colls::plan_col_collation`).
    col_coll: Vec<Option<String>>,
    /// The join type of a two-leaf outer / semi / anti group (Inner: freely reordered).
    kind: JoinKind,
    rels: Vec<JRel>,
    startup: bool,
    /// The ORDER BY above the group: its keys as far as they are group columns, whether
    /// that is all of them, the LIMIT, and the width the sort sees.
    order: Option<Order>,
    /// The group's outer joins, when it has them inside (`outerjoins`); then the joins'
    /// types come from them.
    sjs: Vec<outerjoins::Sj>,
    general: bool,
    /// The WHERE clauses the group took in (`plan_filtered_join`).
    extra: Vec<Expr>,
    /// The per-row cost of a filter left over the group's top join (`Planner::post_cost`).
    post: f64,
    /// The outer join the join being made implements.
    cur_sj: Option<usize>,
    /// A semi join of a group of semi joins was made an inner one (reduce_unique_semijoins):
    /// its classes stay as they were made, its clauses theirs.
    reduced_semi_classes: bool,
    /// Building a LATERAL item as the inner side of the nested loop that passes it its
    /// values itself (else, inside a parameterized join, they come from an enclosing one).
    lateral_supplied: std::cell::Cell<bool>,
    /// A partitionwise child join's parent leaves' rows (`Planner::pw_loop_rows`).
    loop_rows: Vec<f64>,
    /// A partitionwise child join's search: the leaf sets it may make join relations of
    /// (`Planner::pw_rels`), the whole group's besides; with the parent's leaf count.
    pw_rels: Option<(usize, Vec<u32>)>,
    /// The group is the query level's topmost scan/join relation: its join returns the
    /// scan/join target (apply_scanjoin_target_to_paths), not its reltarget.
    top_level: bool,
    /// PlaceHolderVars evaluated at joins of the group (a pulled-up subquery's outputs an
    /// outer join above nulls), innermost first.
    phvs: Vec<Phv>,
    /// An equivalence class's join clauses made so far (ec_derives: create_join_clause
    /// reuses one either way round, so its first making fixes its operands' order), by
    /// their members in that order; and whether that order is still to be put on the
    /// clause (one a parameterized join path made first).
    derives: std::cell::RefCell<Vec<(usize, usize, bool)>>,
    /// The join relations' ParamPathInfos: (relation, parameterization, rows), the rows
    /// estimated from the first pair of input paths a path of it was made from
    /// (get_joinrel_parampathinfo, get_parameterized_joinrel_size), which every path of
    /// that parameterization has.
    ppi: std::cell::RefCell<Vec<(u32, u32, f64)>>,
    /// `scansel`'s answers by (clause, outer side): every merge path over a clause asks
    /// (RestrictInfo's scansel_cache).
    scansels: std::cell::RefCell<crate::exec::fasthash::HashMap<(usize, bool), (f64, f64, f64, f64)>>,
    /// A hash clause's inner side's (MCV frequency, bucket size fraction) by (clause, outer
    /// side), as the first hash path costed over it found them for its table's buckets
    /// (RestrictInfo's left_/right_bucketsize and mcvfreq, which final_cost_hashjoin
    /// fills once and every later hash path over the clause reads, whatever its own
    /// table's size: a clause first costed hashing a big table keeps that table's
    /// answer for a small join hashed later).
    buckets: std::cell::RefCell<crate::exec::fasthash::HashMap<(usize, bool), (f64, f64)>>,
    /// What the join search asks again and again of the group as it stands while `run`
    /// searches (nothing it reads changes then): the classes' members in order
    /// (`ec_members`), the clauses joining two relation sets (`crossing`), a clause's
    /// selectivity as an inner join's (`clause_sel`; RestrictInfo's norm_selec). Empty
    /// outside `run`.
    memo: SearchMemo,
    /// `rels` by their relation sets (`rel_index`).
    rel_map: hashbrown::HashMap<u32, usize>,
    /// The genetic optimizer is making the join relations (`geqo`): a class's clause is
    /// first made by whichever tour joins its relations first, either way round.
    in_geqo: bool,
    /// The group's joinlist when it has sub-lists (`JItem`; None: one list of every leaf).
    joinlist: Option<Vec<JItem>>,
    /// Per equivalence class with a constant that the restrictions of several items
    /// equate with it (`a.x = 0 AND b.y = 0`: one class, no join clause; or `t1.a = t4.a`
    /// with `t4.a = 1`, the join clause replaced by both restrictions), those items
    /// (have_relevant_eclass_joinclause counts them as joinable: the join is likely small).
    const_ecs: Vec<u32>,
    /// Columns of join clauses a class with a constant absorbed (the lifted tree's
    /// `JoinMeta::kept`): distribute_qual_to_rels still marks them needed where the
    /// clause's relations meet (add_vars_to_targetlist over its relids).
    kept_at: Vec<Vec<usize>>,
    /// The equivalence classes' expression members (`XMember`); as members they are
    /// numbered after the group's columns (`ec.len() + k`).
    xm: Vec<XMember>,
    /// Per leaf, the LATERAL references PlaceHolderVars evaluated at it (direct) or at a
    /// join of it (indirect) read (create_lateral_join_info's ph_lateral pass).
    phv_lat: Vec<(u32, u32)>,
    /// The equalities as written (`JoinMeta::ec_written`) that equate two members of one
    /// class, in deconstruct_jointree's order: process_equivalence's (`ec_members`).
    ec_written: Vec<(usize, usize)>,
    /// The relations a foreign data wrapper can run remotely, with its description of each
    /// (`foreign`), and the join relations it was offered (once each).
    fdw_rels: Vec<(u32, std::sync::Arc<crate::ext::postgres_fdw::join::RelInfo>)>,
    fdw_tried: Vec<u32>,
    /// The base relations the wrapper's descriptions number (bits of `RelInfo::relids`).
    fdw_list: std::cell::RefCell<Vec<crate::ext::postgres_fdw::join::Base>>,
    /// The parallel query settings when the group's relations may have partial paths
    /// (`partial`).
    par: Option<partial::Par>,
    /// The join pairs whose partial paths `partial_pass` makes, in the order made.
    partial_jobs: Vec<partial::Job>,
}

/// `Search::memo`.
#[derive(Default)]
struct SearchMemo {
    on: std::cell::Cell<bool>,
    members: std::cell::RefCell<Option<Rc<Vec<usize>>>>,
    crossing: std::cell::RefCell<hashbrown::HashMap<(u32, u32), Rc<Vec<usize>>>>,
    /// Per clause (NaN: not asked yet).
    sel: std::cell::RefCell<Vec<f64>>,
    /// The columns each clause and PlaceHolderVar reads (`width_of`).
    reads: std::cell::RefCell<Option<Rc<Reads>>>,
    /// `clause_ec` per clause (None: not asked yet).
    ecs: std::cell::RefCell<Vec<Option<Option<usize>>>>,
    /// A hash clause's inner side's bucket statistics for a table of so many buckets, as
    /// estimate_hash_bucket_stats works them out: by (clause, outer side, buckets).
    buckets: std::cell::RefCell<hashbrown::HashMap<(usize, bool, u64), (f64, f64)>>,
    /// `side_ec` of each clause's two operands (None: not asked yet), for the clauses there
    /// were when the first was asked (`sides_of`: a clause made since empties it).
    sides: std::cell::RefCell<Vec<Option<(Option<usize>, Option<usize>)>>>,
    sides_of: std::cell::Cell<usize>,
    /// By class: the leaves with a column in it, and each member column's leaf.
    ec_leaves: std::cell::RefCell<Option<Rc<hashbrown::HashMap<usize, (u32, Vec<u8>)>>>>,
    /// `query_keys`.
    qkeys: std::cell::RefCell<Option<Rc<[GKey]>>>,
    /// By class: the leaves of each mergeable equality with a side in it (`merge_leaves`).
    ec_merge: std::cell::RefCell<Option<Rc<hashbrown::HashMap<usize, Vec<u32>>>>>,
    /// `members` with each one's class and its FROM item as a bit (`first_member`).
    member_info: std::cell::RefCell<Option<Rc<Vec<(usize, u32, usize)>>>>,
}

impl SearchMemo {
    fn set(&self, on: bool) {
        self.on.set(on);
        self.sides.borrow_mut().clear();
        *self.ec_leaves.borrow_mut() = None;
        *self.qkeys.borrow_mut() = None;
        *self.ec_merge.borrow_mut() = None;
        *self.members.borrow_mut() = None;
        *self.member_info.borrow_mut() = None;
        self.crossing.borrow_mut().clear();
        self.sel.borrow_mut().clear();
        self.ecs.borrow_mut().clear();
        self.buckets.borrow_mut().clear();
        *self.reads.borrow_mut() = None;
    }
}

/// An equivalence class member that is an expression of one FROM item's columns, not a
/// column (an EquivalenceMember whose em_expr is no Var: `t1.a = (t3.a + t3.b) / 2` puts
/// `(t3.a + t3.b) / 2` in `t1.a`'s class, add_eq_member).
struct XMember {
    /// Over the group's row.
    expr: Expr,
    /// Its FROM item (em_relids).
    leaf: usize,
    ec: usize,
    /// The collation its clauses compare under (`clause_ident`).
    coll: Option<String>,
}

/// The columns each of the group's clauses and PlaceHolderVars reads (`width_of`).
struct Reads {
    /// By column of the group's row: the clauses, and the PlaceHolderVars, that read it.
    clauses_of: Vec<Vec<u32>>,
    phvs_of: Vec<Vec<u32>>,
}

impl Reads {
    fn by_column(reads: impl Iterator<Item = Vec<usize>>) -> Vec<Vec<u32>> {
        let mut out: Vec<Vec<u32>> = Vec::new();
        for (i, cols) in reads.enumerate() {
            for g in cols {
                if out.len() <= g {
                    out.resize(g + 1, Vec::new());
                }
                if out[g].last() != Some(&(i as u32)) {
                    out[g].push(i as u32);
                }
            }
        }
        out
    }
}

/// A PlaceHolderVar of the group (`plan::phv_projection`): its column of the group's
/// row, its expression over that row (reading lower ones' columns), and the leaves it is
/// evaluated at (ph_eval_at): computed by the lowest join of them all, read as a column
/// above it, nulled with the rows outer joins above null.
struct Phv {
    col: usize,
    expr: Expr,
    eval_at: u32,
    /// The leaves outside its syntactic scope it reads (ph_lateral: a LATERAL subquery's
    /// lateral references): their values come in from a nested loop above.
    lateral: u32,
}

/// The join clauses a parameterized path enforces (its scans', through its joins).
/// has_indexed_join_quals' test of a nested loop's inner side: an index scan whose index
/// conditions are every join clause moved into it (its parameterization's, which come after
/// the relation's own restrictions in its quals). A join clause it checks as a filter (TPC-H
/// q21's `l2.l_suppkey <> l1.l_suppkey`) makes a semi or anti join cost the scan as a plain
/// rescan.
fn index_takes_joins(ip: &JP) -> bool {
    let JNode::Scan { path, enforced, rel, .. } = &ip.node else { return false };
    let PathKind::Index(ix) = &path.kind else { return false };
    let Some(base) = rel.quals.len().checked_sub(enforced.len()) else { return false };
    (base..rel.quals.len()).all(|q| ix.clauses.iter().any(|c| c.qual == q))
}

fn enforced_of(p: &JP) -> &[usize] {
    match &p.node {
        JNode::Scan { enforced, .. } | JNode::Append { enforced, .. } | JNode::Join { enforced, .. } => enforced,
        JNode::Memoize { input, .. } | JNode::Material(input) => enforced_of(input),
        _ => &[],
    }
}

/// `JNode::Join::enforced` of a join of `op` and `ip` checking `quals`, parameterized by
/// `req`: its inputs', and its own clauses when it is parameterized (it checks the clauses
/// joining it to its parameters).
fn join_enforced(op: &JP, ip: &JP, req: u32, quals: &[usize]) -> Vec<usize> {
    let (a, b) = (enforced_of(op), enforced_of(ip));
    let own = if req != 0 { quals } else { &[] };
    let mut v = Vec::with_capacity(a.len() + b.len() + own.len());
    v.extend_from_slice(a);
    v.extend_from_slice(b);
    v.extend_from_slice(own);
    v
}

/// An ORDER BY over a join group.
#[derive(Clone)]
pub(super) struct Order {
    /// (group column, descending, nulls first) per key, while they are plain columns.
    pub keys: Vec<(usize, bool, bool)>,
    pub complete: bool,
    pub limit: Option<(f64, f64)>,
    pub width: u32,
    /// The order of a grouping above (its query_pathkeys): useful to the joins' paths,
    /// but the group isn't sorted for it here.
    pub hint: bool,
}

/// The table and column a join group's column `c` is (through projections of plain
/// columns and filters): a plain table scan's.
fn group_col_table(p: &Plan, c: usize) -> Option<(Arc<crate::catalog::Table>, usize)> {
    match p {
        Plan::Project { input, exprs } => match exprs.get(c)? {
            Expr::Col(j, _) => group_col_table(input, *j),
            _ => None,
        },
        Plan::Filter { input, .. } => group_col_table(input, c),
        Plan::Join { left, right, nleft, .. } => {
            if c < *nleft {
                group_col_table(left, c)
            } else {
                group_col_table(right, c - nleft)
            }
        }
        Plan::Scan(s) if s.table.partkey.is_none() && c < s.table.columns.len() => Some((s.table.clone(), c)),
        _ => None,
    }
}

/// A subquery's own level is more than one table scan under projections, filters, sorts,
/// limits and locks: a grouping, DISTINCT, window, set operation or join of its own, which
/// may keep paths beside its cheapest.
fn own_level_groups(p: &Plan) -> bool {
    match p {
        Plan::Barrier { input, .. }
        | Plan::Project { input, .. }
        | Plan::Filter { input, .. }
        | Plan::Sort { input, .. }
        | Plan::Limit { input, .. }
        | Plan::LockRows { input, .. }
        | Plan::Context { input, .. } => own_level_groups(input),
        Plan::Scan(_) => false,
        _ => true,
    }
}

/// The column a key expression is, through the binder's widening casts.
/// An expression a merge join can sort its side by: of that side's columns, nothing
/// volatile, no sub-select or aggregate.
fn merge_expr(e: &Expr) -> bool {
    let mut ok = !e.columns().is_empty() && !e.is_volatile();
    e.walk(&mut |x| ok &= !matches!(x, Expr::Subquery(_) | Expr::Agg(..) | Expr::Window(..) | Expr::Srf(..) | Expr::Outer(..)));
    ok
}

/// A made base type in a built-in btree family it has no default operator class of: the
/// family's `<` sorts it, shown as `USING <` (the sort operator isn't the type's default).
pub(super) fn made_type_order(cat: &crate::catalog::Catalog, t: &DataType) -> Option<Arc<FuncDef>> {
    let fam = crate::sql::binder::optimize::alias_family(t)?;
    if cat.opclasses.values().any(|c| c.default && c.method == 403 && c.intype == t.oid()) {
        return None;
    }
    crate::sql::func::family_op("<", &fam).ok().map(|r| r.def)
}

/// A made `=` (CREATE OPERATOR): whether it merges (MERGES, and an equality of a btree
/// family), hashes (HASHES, and an equality of a hash family), and has a commutator
/// (get_switched_clauses needs one to put a clause's outer side on the left).
pub(crate) fn user_eq_props(cat: &crate::catalog::Catalog, d: &FuncDef) -> Option<(bool, bool, bool)> {
    let op = crate::sql::costs::user_operator(cat, d)?;
    let (l, r) = (op.left.as_ref()?.oid(), op.right.oid());
    let method = |fam: u32| {
        cat.opfamilies.get(&fam).map(|f| f.method).or_else(|| {
            crate::catalog::system::OPFAMILIES.iter().find(|x| x.0 == fam).map(|x| x.1)
        })
    };
    let member = |am: u32, strategy: i16| {
        cat.opmembers.values().any(|m| {
            !m.func
                && m.number == strategy
                && m.object == op.oid
                && m.left == l
                && m.right == r
                && method(m.family) == Some(am)
        })
    };
    Some((op.merges && member(403, 3), op.hashes && member(405, 1), op.commutator != 0))
}

/// The collation, by name, an equality of group columns `a` and `b` compares under
/// (its inputcollid, as select_common_collation derives it): a COLLATE written over either,
/// else a column's collation other than "default", else "default"; None: not collatable.
fn clause_collation(colls: &[Option<String>], a: &Expr, b: &Expr) -> Option<String> {
    if !a.ty().collatable() {
        return None;
    }
    let mut implicit = None;
    for e in [a, b] {
        match result_collation(colls, e) {
            Some((c, true)) => return Some(c),
            Some((c, false)) => implicit = implicit.or(Some(c)),
            None => implicit = implicit.or(Some(unsaid_collation(colls, e)).filter(|c| c != "default")),
        }
    }
    Some(implicit.unwrap_or_else(|| "default".into()))
}

/// The collation of `e`, over columns of the collations `colls`, where `result_collation` says none: a column's (the default, if
/// it is known), the default of a `name` made of something collatable (`t::name`: that one's), else its type's own.
pub(crate) fn unsaid_collation(colls: &[Option<String>], e: &Expr) -> String {
    let own = e.ty().default_collation().unwrap_or("default");
    match e {
        Expr::Col(g, _) => colls.get(*g).cloned().flatten().unwrap_or_else(|| own.to_string()),
        e if e.children().iter().any(|x| x.ty().collatable()) => "default".into(),
        _ => own.to_string(),
    }
}

/// The collation equality `c` compares under, by name: its operator's (the binder derived it), else, where that has none (the
/// strings' bytes decide, or the clause was made again from a hash key), as `clause_collation` finds it. Never one that takes
/// other strings for equal where the operator doesn't: rows would be sorted as equal that the clause tells apart.
fn clause_ident(cat: &crate::catalog::Catalog, colls: &[Option<String>], c: &Clause) -> Option<String> {
    let (a, b, _, _) = c.eq.as_ref()?;
    // (Its operands' conflict: in a class of such ones, whatever the first one's is. It says nothing of `a = d` beside it.)
    if let Expr::Call(d, ..) = &c.expr
        && crate::sql::binder::no_collation(d)
    {
        return Some(crate::sql::binder::NO_COLLATION.into());
    }
    if let Expr::Call(d, ..) = &c.expr
        && let Some(k) = &d.coll
        && a.ty().collatable()
    {
        return Some(if k.oid == crate::types::collation::DEFAULT_OID { "default".into() } else { k.name.clone() });
    }
    let ident = clause_collation(colls, a, b)?;
    let exact = ident == "default" || crate::types::collation::by_name(cat, &ident).is_none_or(|k| k.deterministic);
    Some(if exact { ident } else { "default".into() })
}

/// The `<` of `ty` under collation `coll`: what a sort by it compares with.
fn order_under(cat: &crate::catalog::Catalog, ty: &DataType, coll: &str) -> Option<Arc<FuncDef>> {
    let c = crate::types::collation::by_name(cat, coll)?;
    let lt = crate::sql::func::family_op("<", ty).ok()?.def;
    Some(Arc::new(FuncDef { coll: Some(c), ..(*lt).clone() }))
}

/// Whether `lt`'s collation orders strings by more than their bytes.
fn by_order(lt: &FuncDef) -> bool {
    lt.coll.as_ref().is_some_and(|c| c.order_oid().is_some())
}

/// The collation `e`'s value has, by name, and whether a COLLATE written in it gives it (assign_collations_walker): from what the
/// value is made of only, no CASE's conditions, nor what a function or operator without a collatable result reads. None: the
/// default, or not known.
pub(crate) fn result_collation(colls: &[Option<String>], e: &Expr) -> Option<(String, bool)> {
    made_collation(colls, e, true)
}

/// `result_collation` without what a function's result has of itself (`FuncDef::ret_coll`): the order of an index over a
/// call from before that was known, which names no collation of its own.
pub(crate) fn unnamed_key_collation(colls: &[Option<String>], e: &Expr) -> Option<String> {
    made_collation(colls, e, false).map(|c| c.0)
}

/// The collation `e`'s value has of its own as a call's result, nothing collatable having gone in (`FuncDef::ret_coll`).
fn call_collation(e: &Expr) -> Option<&str> {
    let (def, args) = match e {
        Expr::Call(f, args, _) => (f, args),
        Expr::Subquery(s) => (&s.call.as_ref()?.def, &s.params),
        _ => return None,
    };
    def.ret_coll.as_deref().filter(|_| !args.iter().any(|a| a.ty().collatable() && !crate::sql::binder::omitted(a)))
}

/// Whether some call in `e` has a collation of its own.
pub(crate) fn has_call_collation(e: &Expr) -> bool {
    let mut any = false;
    e.walk(&mut |x| any |= call_collation(x).is_some());
    any
}

fn made_collation(colls: &[Option<String>], e: &Expr, calls: bool) -> Option<(String, bool)> {
    if !e.ty().collatable() {
        return None;
    }
    if calls && let Some(c) = call_collation(e) {
        return Some((c.to_string(), false));
    }
    let made_of: Vec<&Expr> = match e {
        Expr::Collate(_, c, _) if let Some(own) = crate::sql::binder::body_of(c) => return Some((own.to_string(), false)).filter(|(c, _)| c != "default"),
        Expr::Collate(_, c, l) if *l <= crate::sql::binder::IMPLICIT_COLLATE => {
            // (The default, too: what is under it doesn't say another, a merged function's body say.)
            return Some((c.clone(), false)).filter(|(c, _)| c != "default");
        }
        Expr::Collate(_, c, _) => return Some((c.clone(), true)),
        Expr::CoerceToDomain(x, d) if let Some(c) = &d.coll => {
            let written = crate::sql::binder::collate_under_casts(x);
            return Some(written.map_or_else(|| (c.clone(), false), |(c, _)| (c.to_string(), true)));
        }
        Expr::Col(g, _) => return colls.get(*g).cloned().flatten().filter(|c| c != "default").map(|c| (c, false)),
        Expr::Case { whens, else_, .. } => whens.iter().map(|(_, r)| r).chain(else_.as_deref()).collect(),
        Expr::Subquery(s) if s.call.is_some() => s.params.iter().collect(),
        Expr::Subquery(_) | Expr::Field(..) | Expr::Outer(..) => Vec::new(),
        e => e.children(),
    };
    let mut found: Option<(String, bool)> = None;
    for x in made_of.into_iter().filter(|x| !crate::sql::binder::omitted(x)) {
        match made_collation(colls, x, calls) {
            Some((c, true)) => return Some((c, true)),
            c => found = found.or(c),
        }
    }
    found
}

fn key_col(e: &Expr) -> Option<usize> {
    match key_operand(e) {
        Expr::Col(i, _) => Some(*i),
        // (A COLLATE is a RelabelType to Postgres: the column, as examine_variable sees it.)
        Expr::Collate(x, ..) => key_col(x),
        _ => None,
    }
}

/// `arg` with its operand `core` (found through the relabelings and same-family casts
/// `key_operand` looks through) replaced by `with`, the wrappers kept: a clause's operand
/// translated onto an appendrel member (adjust_appendrel_attrs keeps RelabelTypes).
fn relabeled_as(arg: &Expr, core: &dyn Fn(&Expr) -> bool, with: &Expr) -> Option<Expr> {
    if core(arg) {
        return Some(with.clone());
    }
    match arg {
        Expr::Relabel(x, t) => Some(Expr::Relabel(Box::new(relabeled_as(x, core, with)?), t.clone())),
        Expr::Collate(x, c, l) => Some(Expr::Collate(Box::new(relabeled_as(x, core, with)?), c.clone(), *l)),
        Expr::Cast(x, from, to, f) if !std::ptr::eq(key_operand(arg), arg) => {
            Some(Expr::Cast(Box::new(relabeled_as(x, core, with)?), from.clone(), to.clone(), *f))
        }
        _ => None,
    }
}

/// A built-in numeric type (its coercions to one another are immutable functions).
fn numeric_type(t: &DataType) -> bool {
    matches!(
        t,
        DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Float4 | DataType::Float8 | DataType::Numeric(_)
    )
}

fn mergeable(t: &DataType) -> bool {
    use DataType as T;
    !matches!(
        t,
        T::Json
            | T::Xml
            | T::Point
            | T::Lseg
            | T::Path
            | T::GBox
            | T::Polygon
            | T::Line
            | T::Circle
            | T::Xid
            | T::Cid
            | T::Aclitem
            | T::Unknown
    )
}

impl<'s, 'c, 'a> Search<'s, 'c, 'a> {
    fn leaves_of(&self, e: &Expr) -> u32 {
        let mut m = 0u32;
        for c in e.columns() {
            if let Some(p) = self.phv(c) {
                m |= p.eval_at;
            } else if let Some(&l) = self.leaf_of.get(c) {
                m |= 1 << l;
            }
        }
        m
    }

    /// The PlaceHolderVar group column `g` is, if it is one.
    fn phv(&self, g: usize) -> Option<&Phv> {
        if self.phvs.is_empty() {
            return None;
        }
        self.phvs.iter().find(|p| p.col == g)
    }

    /// `e` with the PlaceHolderVars a row of `layout` doesn't have computed in place (their
    /// expressions: the node evaluating `e`, over the items `set`, is the one computing them, or a scan below).
    /// One evaluated outside `set` stays the column it is, passed in from there: an outer join may have
    /// nulled it since, which its expression wouldn't know.
    fn inline_phvs(&self, e: &Expr, layout: &[usize], set: u32) -> Expr {
        self.inline_phvs_by(e, &|p| layout.contains(&p.col) || p.eval_at & set == 0)
    }

    /// `e` with the PlaceHolderVars `have` says aren't computed yet in place.
    fn inline_phvs_by(&self, e: &Expr, have: &dyn Fn(&Phv) -> bool) -> Expr {
        if self.phvs.is_empty() {
            return e.clone();
        }
        let mut cur = e.clone();
        // (Nested ones: as many rounds as the nesting is deep.)
        for _ in 0..=self.phvs.len() {
            let mut changed = false;
            cur = cur
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Col(g, t) => match self.phv(g).filter(|p| !have(p)) {
                            Some(p) => {
                                changed = true;
                                p.expr.clone()
                            }
                            None => Expr::Col(g, t),
                        },
                        x => x,
                    })
                })
                .unwrap();
            if !changed {
                break;
            }
        }
        cur
    }

    /// The statistics variable behind a group column.
    fn var_of(&self, g: usize) -> (Option<VarRef>, Option<f64>, f64) {
        let l = self.leaf_of[g];
        let leaf = &self.leaves[l];
        // (A PlaceHolderVar: no statistics; a constant one has one value.)
        if let Some(p) = self.phv(g) {
            let one = p.expr.columns().is_empty() && !p.expr.is_volatile();
            return (None, one.then_some(1.0), leaf.rows);
        }
        let (_, v, d) = leaf.cols[g - leaf.off].clone();
        let v = v.map(|mut v| {
            if v.rows <= 0.0 {
                v.rows = leaf.rows;
            }
            v
        });
        (v, d, leaf.rows)
    }

    fn join_var(&self, e: &Expr) -> joins::JoinVar {
        match key_col(e) {
            // A PlaceHolderVar: examine_variable strips it (strip_all_phvs_deep: they don't
            // alter the value distribution of what they hold), the expression examined as
            // it is: a column's statistics, an expression of one relation's columns that
            // relation's, a constant none. (A grouping counts a constant one once,
            // `var_of`; a join's selectivity doesn't.)
            Some(g) if self.phv(g).is_some() => {
                let inner = self.inline_phvs_by(&Expr::Col(g, DataType::Unknown), &|_| false);
                if !matches!(inner, Expr::Col(h, _) if h == g) {
                    return self.join_var(&inner);
                }
                joins::JoinVar {
                    var: None,
                    distinct: None,
                    rel_rows: self.leaves[self.leaf_of[g]].rows,
                }
            }
            Some(g) => {
                let (var, distinct, rows) = self.var_of(g);
                joins::JoinVar {
                    rel_rows: var.as_ref().map_or(rows, |v| v.rows),
                    var,
                    distinct,
                }
            }
            None => {
                let leaves = self.leaves_of(e);
                // examine_variable: an expression an index (or statistics object) of
                // the table has statistics for.
                if leaves.count_ones() == 1 {
                    let leaf = &self.leaves[leaves.trailing_zeros() as usize];
                    if let Some((_, r)) = &leaf.scan {
                        let local = key_operand(e).clone().shift_cols(-(leaf.off as isize));
                        if let Some((_, v)) = r.exprs.iter().find(|(x, _)| x.same_as(&local)) {
                            let mut v = v.clone();
                            v.rows = leaf.rows;
                            return joins::JoinVar {
                                rel_rows: leaf.rows,
                                var: Some(v),
                                distinct: None,
                            };
                        }
                    }
                }
                // An expression of one table's columns without statistics:
                // get_variable_numdistinct takes the table's tuples when fewer than the
                // default.
                let distinct = (leaves.count_ones() == 1)
                    .then(|| &self.leaves[leaves.trailing_zeros() as usize])
                    .and_then(|l| l.scan.as_ref())
                    .map(|(_, r)| r.size.tuples)
                    .filter(|t| *t < costs::DEFAULT_NUM_DISTINCT)
                    .map(costs::clamp_rows);
                joins::JoinVar {
                    var: None,
                    distinct,
                    rel_rows: 0.0,
                }
            }
        }
    }

    /// clause_selectivity of a join clause (JOIN_INNER semantics, or the semi one).
    fn clause_sel(&self, c: &Clause, semi_inner: Option<(u32, f64)>) -> f64 {
        // (While the search runs, a clause of the group's as an inner join's: asked once.)
        let at = (semi_inner.is_none() && self.memo.on.get()).then(|| self.clause_at(c)).flatten();
        if let Some(i) = at {
            let mut sel = self.memo.sel.borrow_mut();
            if sel.len() != self.clauses.len() {
                sel.clear();
                sel.resize(self.clauses.len(), f64::NAN);
            }
            if !sel[i].is_nan() {
                return sel[i];
            }
        }
        let s = self.clause_sel_now(c, semi_inner);
        if let Some(i) = at {
            self.memo.sel.borrow_mut()[i] = s;
        }
        s
    }

    fn clause_sel_now(&self, c: &Clause, semi_inner: Option<(u32, f64)>) -> f64 {
        // (clause_selectivity_ext: a pseudoconstant clause, an outer query's value
        // compared, gates the join and filters no rows. One attached to an outer join is
        // none: distribute_qual_to_rels gives it the join's relations.)
        let attached = match c.sj {
            Some(t) => self.sjs.get(t).is_some_and(|j| j.kind != JoinKind::Semi),
            None => !self.general && c.on && !matches!(self.kind, JoinKind::Inner | JoinKind::Semi),
        };
        if !attached && crate::sql::binder::optimize::pseudo_gate(&c.expr) {
            return 1.0;
        }
        let mut s = self.clause_sel_raw(c, semi_inner);
        // (consider_new_or_clause's adjustment of the cached selectivity.)
        for d in &c.sel_div {
            s = (s / d).min(1.0);
        }
        s
    }

    /// extract_restriction_or_clauses for item `l`: from each join OR clause that can be
    /// moved to it and has something to say about it alone in every arm, the OR of those
    /// parts (over the group row), with the clause's index.
    fn or_restrictions(&self, l: usize) -> Vec<(usize, Expr)> {
        let bit = 1u32 << l;
        let mut out = Vec::new();
        for (ci, c) in self.clauses.iter().enumerate() {
            if c.derived
                || c.leaves & bit == 0
                || c.leaves == bit
                || !matches!(c.expr, Expr::Or(_))
                || !self.movable_to(ci, l)
            {
                continue;
            }
            if let Some(q) = self.extract_or(&c.expr, bit) {
                out.push((ci, q));
            }
        }
        out
    }

    /// extract_or_clause: an OR's arms' parts that are restrictions of `bit` alone, still
    /// ORed (None: some arm has none).
    fn extract_or(&self, e: &Expr, bit: u32) -> Option<Expr> {
        let Expr::Or(arms) = e else {
            return None;
        };
        let mut out = Vec::new();
        for arm in arms {
            let parts: Vec<&Expr> = match arm {
                Expr::And(xs) => xs.iter().collect(),
                x => vec![x],
            };
            let mut subs = Vec::new();
            for p in parts {
                if matches!(p, Expr::Or(_)) {
                    if let Some(x) = self.extract_or(p, bit) {
                        subs.push(x);
                    }
                } else if self.leaves_of(p) == bit && !p.is_volatile() {
                    subs.push(p.clone());
                }
            }
            if subs.is_empty() {
                return None;
            }
            // (Kept flat: no OR right under an OR.)
            match if subs.len() == 1 { subs.pop().unwrap() } else { Expr::And(subs) } {
                Expr::Or(xs) => out.extend(xs),
                x => out.push(x),
            }
        }
        Some(Expr::Or(out))
    }

    fn clause_sel_raw(&self, c: &Clause, semi_inner: Option<(u32, f64)>) -> f64 {
        let cat = &self.pl.cat;
        let fmt = self.pl.ctx.fmt();
        if let Some((a, b, al, bl)) = &c.eq {
            let (ja, jb) = (self.join_var(a), self.join_var(b));
            if let Some((inner_set, inner_rows)) = semi_inner {
                // eqjoinsel_semi with the outer side first.
                let (o, i) = if *bl & inner_set != 0 && *al & inner_set == 0 {
                    (ja, jb)
                } else {
                    (jb, ja)
                };
                let s = joins::eqjoinsel_semi(cat, fmt, &o, &i, inner_rows);
                return s
                    .min(inner_rows * joins::eqjoinsel_inner(cat, fmt, &o, &i))
                    .clamp(0.0, 1.0);
            }
            return joins::eqjoinsel_inner(cat, fmt, &ja, &jb);
        }
        // (An `=` with a PlaceHolderVar whose ph_eval_at takes in the other side's item: a
        // join clause of those items all the same (treat_as_join_clause by its relids),
        // eqjoinsel over the PlaceHolderVar stripped.)
        if let Expr::Call(d, args, _) = &c.expr
            && d.name == "="
            && args.len() == 2
            && semi_inner.is_none()
            && c.leaves.count_ones() > 1
            && !crate::sql::explain::expr_volatile_deep(&c.expr)
            && args.iter().any(|a| key_col(a).is_some_and(|g| self.phv(g).is_some()))
        {
            let (ja, jb) = (self.join_var(&args[0]), self.join_var(&args[1]));
            return joins::eqjoinsel_inner(cat, fmt, &ja, &jb);
        }
        // neqjoinsel: a built-in `<>` between two items' values is the negator's (`=`)
        // eqjoinsel taken from one; for a semi / anti join, one minus the outer side's
        // null fraction.
        if let Expr::Call(d, args, _) = &c.expr
            && d.name == "<>"
            && args.len() == 2
            && crate::sql::costs::user_operator(cat, d).is_none()
            && args[0].ty().without_typmod() == args[1].ty().without_typmod()
            && !crate::sql::explain::expr_volatile_deep(&c.expr)
        {
            let (al, bl) = (self.leaves_of(&args[0]), self.leaves_of(&args[1]));
            if al != 0 && bl != 0 && al & bl == 0 {
                let (ja, jb) = (self.join_var(&args[0]), self.join_var(&args[1]));
                if let Some((inner_set, _)) = semi_inner {
                    let o = if bl & inner_set != 0 && al & inner_set == 0 { &ja } else { &jb };
                    let nf = o
                        .var
                        .as_ref()
                        .and_then(|v| crate::sql::costs::col_stats_of(cat, v))
                        .map_or(0.0, |s| s.nullfrac as f64);
                    return (1.0 - nf).clamp(0.0, 1.0);
                }
                return (1.0 - joins::eqjoinsel_inner(cat, fmt, &ja, &jb)).clamp(0.0, 1.0);
            }
        }
        let vars = |i: usize| self.var_of(i).0;
        let est = Est {
            cat,
            fmt,
            vars: &vars,
            exprs: &[],
            endpoint: Some(&|v, min, c| self.pl.endpoint(v, min, c)),
            distinct: None,
            user: None,
            same_rel: false,
        };
        est.clause(&c.expr)
    }

    /// The equivalence class a merge clause's side sorts by: its column's, or for an
    /// expression the class of the column a mergeable clause equates it with.
    /// `side_ec` of clause `c`'s two operands (an equality's), asked once while the search
    /// runs.
    fn clause_sides(&self, c: usize) -> (Option<usize>, Option<usize>) {
        let on = self.memo.on.get();
        if on {
            if self.memo.sides_of.get() != self.clauses.len() {
                self.memo.sides.borrow_mut().clear();
                self.memo.sides_of.set(self.clauses.len());
            }
            if let Some(Some(s)) = self.memo.sides.borrow().get(c) {
                return *s;
            }
        }
        let s = match self.clauses[c].eq.as_ref() {
            Some((a, b, _, _)) => (self.side_ec(a), self.side_ec(b)),
            None => (None, None),
        };
        if on {
            let mut v = self.memo.sides.borrow_mut();
            if v.len() <= c {
                v.resize(self.clauses.len().max(c + 1), None);
            }
            v[c] = Some(s);
        }
        s
    }

    /// The class of the side of merge or hash clause `c` on the outer input (`outer_is_a`:
    /// its first operand), and of the other.
    fn clause_ecs(&self, c: usize, outer_is_a: bool) -> (Option<usize>, Option<usize>) {
        let (a, b) = self.clause_sides(c);
        if outer_is_a { (a, b) } else { (b, a) }
    }

    /// By class: the leaves with a column in it (a mask), and each member column's leaf.
    fn class_leaves(&self) -> Rc<hashbrown::HashMap<usize, (u32, Vec<u8>)>> {
        let on = self.memo.on.get();
        if on && let Some(m) = self.memo.ec_leaves.borrow().as_ref() {
            return m.clone();
        }
        let mut m: hashbrown::HashMap<usize, (u32, Vec<u8>)> = hashbrown::HashMap::new();
        for g in 0..self.ec.len() {
            let l = self.leaf_of[g];
            let e = m.entry(self.ec[g]).or_default();
            e.0 |= 1u32 << l;
            e.1.push(l as u8);
        }
        let m = Rc::new(m);
        if on {
            *self.memo.ec_leaves.borrow_mut() = Some(m.clone());
        }
        m
    }

    /// By class: the relations (`Clause::leaves`) of each mergeable equality with a side in
    /// the class, for pathkeys_useful_for_merging; made once while the search runs.
    fn merge_leaves(&self) -> Rc<hashbrown::HashMap<usize, Vec<u32>>> {
        let on = self.memo.on.get();
        if on && let Some(m) = self.memo.ec_merge.borrow().as_ref() {
            return m.clone();
        }
        let mut m: hashbrown::HashMap<usize, Vec<u32>> = hashbrown::HashMap::new();
        for (i, c) in self.clauses.iter().enumerate() {
            if !c.mergeable || c.eq.is_none() {
                continue;
            }
            let (a, b) = self.clause_sides(i);
            for ec in [a, b.filter(|_| b != a)].into_iter().flatten() {
                m.entry(ec).or_default().push(c.leaves);
            }
        }
        let m = Rc::new(m);
        if on {
            *self.memo.ec_merge.borrow_mut() = Some(m.clone());
        }
        m
    }

    /// `query_keys`, made once while the search runs.
    fn qkeys(&self) -> Rc<[GKey]> {
        let on = self.memo.on.get();
        if on && let Some(q) = self.memo.qkeys.borrow().as_ref() {
            return q.clone();
        }
        let q: Rc<[GKey]> = self.query_keys().into();
        if on {
            *self.memo.qkeys.borrow_mut() = Some(q.clone());
        }
        q
    }

    fn side_ec(&self, e: &Expr) -> Option<usize> {
        if let Some(g) = key_col(e) {
            return Some(self.ec[g]);
        }
        // (A member of a class of expressions only: its own class.)
        if let Some(m) = self.xm.iter().find(|m| m.expr.same_as(key_operand(e)) && m.ec >= usize::MAX / 2) {
            return Some(m.ec);
        }
        // (With outer joins in the group: a class of its own, as each side of an outer join's
        // clause has. The class of the column a clause equates it with is that column's, whose
        // order isn't the expression's once an outer join has nulled one of the two.)
        // (So has an expression that is no member of a class, one of two items' columns say: no join below makes it equal
        // to the class's others.)
        if !self.classes_hold() || self.mem_id(e).is_none() {
            let sides = self.clauses.iter().filter(|c| c.mergeable).filter_map(|c| c.eq.as_ref());
            return sides.flat_map(|(a, b, _, _)| [a, b]).position(|x| x.same_as(e)).map(|k| OWN_CLASS + k);
        }
        let ec = self.clauses.iter().filter(|c| c.mergeable).find_map(|c| {
            let (a, b, _, _) = c.eq.as_ref()?;
            // (Only an expression side can be `e`, which is no column: a side the same as it
            // would be one too.)
            let (ka, kb) = (key_col(a), key_col(b));
            if ka.is_none() && a.same_as(e) {
                kb.map(|g| self.ec[g])
            } else if kb.is_none() && b.same_as(e) {
                ka.map(|g| self.ec[g])
            } else {
                None
            }
        })?;
        // (Not when a column of the expression's own items is in the class: an order by
        // that column isn't the expression's, no clause between them making it so.)
        let mine = self.leaves_of(e);
        (!(0..self.ec.len()).any(|h| self.ec[h] == ec && (1u32 << self.leaf_of[h]) & mine != 0)).then_some(ec)
    }

    /// What a merge clause's side `e`, an expression, is sorted by when that isn't its own collation's `<`: the clause
    /// compares under the other side's.
    fn expr_order(&self, e: &Expr) -> Option<Arc<FuncDef>> {
        if !e.ty().collatable() {
            return None;
        }
        let c = self.clauses.iter().filter(|c| c.mergeable).find(|c| {
            let side = |x: &&Expr| key_col(x).is_none() && uncollated(key_operand(x)).same_as(uncollated(key_operand(e)));
            c.eq.as_ref().is_some_and(|(a, b, _, _)| [a, b].iter().any(side))
        })?;
        let under = self.clause_coll(c)?;
        let lt = order_under(&self.pl.cat, &e.ty(), &under)?;
        let own = result_collation(&self.col_coll, uncollated(e)).map(|c| c.0).unwrap_or_else(|| unsaid_collation(&self.col_coll, uncollated(e)));
        (own != under || by_order(&lt)).then_some(lt)
    }

    /// An expression member of class `ec` computable over the columns `layout` has: the
    /// expression side of a mergeable clause whose column side is in the class.
    fn ec_expr_in(&self, ec: usize, layout: &[usize]) -> Option<Expr> {
        if (OWN_CLASS..usize::MAX / 2).contains(&ec) {
            let sides = self.clauses.iter().filter(|c| c.mergeable).filter_map(|c| c.eq.as_ref());
            let e = sides.flat_map(|(a, b, _, _)| [a, b]).nth(ec - OWN_CLASS)?;
            return e.columns().iter().all(|g| layout.contains(g)).then(|| e.clone());
        }
        self.clauses.iter().filter(|c| c.mergeable).find_map(|c| {
            let (a, b, _, _) = c.eq.as_ref()?;
            for (x, y) in [(a, b), (b, a)] {
                if key_col(x).is_none()
                    && key_col(y).is_some_and(|g| self.ec[g] == ec)
                    && x.columns().iter().all(|g| layout.contains(g))
                    && self.mem_id(x).is_some()
                {
                    return Some(x.clone());
                }
            }
            None
        })
        // (Or a class of expressions only, `t1::text = t2::text`: its member over them.)
        .or_else(|| {
            self.xm
                .iter()
                .find(|m| m.ec == ec && m.expr.columns().iter().all(|g| layout.contains(g)))
                .map(|m| m.expr.clone())
        })
    }

    /// The equivalence class member a clause side is: a group column, or an expression
    /// member (`xm`, numbered after the columns).
    fn mem_id(&self, e: &Expr) -> Option<usize> {
        if let Some(g) = key_col(e) {
            return Some(g);
        }
        if self.xm.is_empty() {
            return None;
        }
        let e = key_operand(e);
        self.xm.iter().position(|m| m.expr.same_as(e)).map(|k| self.ec.len() + k)
    }

    /// A member's class.
    fn m_ec(&self, g: usize) -> usize {
        match g.checked_sub(self.ec.len()) {
            Some(k) => self.xm[k].ec,
            None => self.ec[g],
        }
    }

    /// A member's FROM item.
    fn m_leaf(&self, g: usize) -> usize {
        match g.checked_sub(self.ec.len()) {
            Some(k) => self.xm[k].leaf,
            None => self.leaf_of[g],
        }
    }

    /// A member as an expression over the group's row (a column typed `ty`).
    fn m_expr(&self, g: usize, ty: DataType) -> Expr {
        match g.checked_sub(self.ec.len()) {
            Some(k) => self.xm[k].expr.clone(),
            None => Expr::Col(g, ty),
        }
    }

    /// The equivalence class of a mergeable equality clause between two of its members
    /// (None: not such a clause).
    fn clause_ec(&self, c: &Clause) -> Option<usize> {
        // (While the search runs, a clause of the group's: asked once.)
        let Some(i) = self.clause_at(c).filter(|_| self.memo.on.get()) else {
            return self.clause_ec_now(c);
        };
        {
            let mut ecs = self.memo.ecs.borrow_mut();
            if ecs.len() != self.clauses.len() {
                ecs.clear();
                ecs.resize(self.clauses.len(), None);
            }
            if let Some(e) = ecs[i] {
                return e;
            }
        }
        let e = self.clause_ec_now(c);
        self.memo.ecs.borrow_mut()[i] = Some(e);
        e
    }

    /// The place of `c` among the group's clauses, when it is one of them.
    #[inline]
    fn clause_at(&self, c: &Clause) -> Option<usize> {
        let (base, p) = (self.clauses.as_ptr() as usize, c as *const Clause as usize);
        let i = p.wrapping_sub(base) / std::mem::size_of::<Clause>();
        (p >= base && i < self.clauses.len()).then_some(i)
    }

    /// In a group with outer joins: clause `c` put its sides in a class (an outer join's own
    /// clause, or one checked above an outer join, equates nothing).
    fn classed(&self, c: &Clause) -> bool {
        c.ecable && c.req == c.leaves && (c.sj.is_none() || self.semi_classes() && self.semi_clause(c))
    }

    fn clause_ec_now(&self, c: &Clause) -> Option<usize> {
        // (A semi join's own clause equates its sides as an inner join's does.)
        if !c.ecable
            || (c.on && !(self.kind == JoinKind::Semi && !self.general) && !(self.semi_classes() && self.semi_clause(c)))
        {
            return None;
        }
        let (a, b, _, _) = c.eq.as_ref()?;
        let (x, y) = (self.mem_id(a)?, self.mem_id(b)?);
        let ec = self.m_ec(x);
        // (`a.x = b.x COLLATE ci` beside `a.x = b.x`: the class is the other one's, and doesn't imply this.)
        (ec == self.m_ec(y) && (c.derived || !self.other_collation(c, ec))).then_some(ec)
    }

    /// The collation class `ec`'s clauses compare under, by name (None: not known).
    fn class_coll(&self, ec: usize) -> Option<&String> {
        match self.ec_coll.get(ec) {
            Some(c) => c.as_ref(),
            None => self.xm.iter().find(|m| m.ec == ec).and_then(|m| m.coll.as_ref()),
        }
    }

    /// The collation clause `c` compares under: its class's when it was derived from it.
    fn clause_coll(&self, c: &Clause) -> Option<String> {
        let of_class = c.eq.as_ref().filter(|_| c.derived).and_then(|(a, _, _, _)| self.class_coll(self.m_ec(self.mem_id(a)?)));
        of_class.cloned().or_else(|| clause_ident(&self.pl.cat, &self.col_coll, c))
    }

    /// Whether clause `c` compares under another collation than class `ec`'s clauses do (process_equivalence keeps such
    /// classes apart).
    fn other_collation(&self, c: &Clause, ec: usize) -> bool {
        self.class_coll(ec).is_some_and(|k| clause_ident(&self.pl.cat, &self.col_coll, c).is_some_and(|c| c != *k))
    }

    /// Whether clause `c` is an equality between members `x` and `y` (either way round), of their class when they share one.
    fn equates(&self, c: &Clause, x: usize, y: usize) -> bool {
        c.eq.as_ref().is_some_and(|(p, q, _, _)| {
            let (p, q) = (self.mem_id(p), self.mem_id(q));
            (p == Some(x) && q == Some(y)) || (p == Some(y) && q == Some(x))
        }) && (c.derived || self.m_ec(x) != self.m_ec(y) || !self.other_collation(c, self.m_ec(x)))
    }

    /// The equivalence class members (group columns, then expression members by their
    /// numbers) in the order their clauses list them.
    /// The group's equalities as written (`written_eqs`) that equate two members of one class,
    /// as member pairs, and each over the group's row (a removed self-join relation's columns
    /// the kept one's, `alias`).
    fn written_pairs(&self, p: &Plan, alias: &[usize]) -> (Vec<(usize, usize)>, Vec<Expr>) {
        let mut written = Vec::new();
        let mut virt = crate::sql::binder::plan_width(p);
        written_eqs(p, 0, &mut virt, self.general, &mut written);
        let mut members = Vec::new();
        for c in self.clauses.iter().filter(|c| !c.derived) {
            if self.clause_ec(c).is_none() {
                continue;
            }
            let (a, b, _, _) = c.eq.as_ref().unwrap();
            members.extend([self.mem_id(a), self.mem_id(b)].into_iter().flatten());
        }
        let (mut pairs, mut exprs) = (Vec::new(), Vec::new());
        for e in written {
            let e = e
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Col(g, t) if g < alias.len() => Expr::Col(alias[g], t),
                        x => x,
                    })
                })
                .expect("remapping a written equality");
            let Expr::Call(_, args, _) = &e else { continue };
            if let (Some(x), Some(y)) = (self.mem_id(&args[0]), self.mem_id(&args[1]))
                && x != y
                && members.contains(&x)
                && members.contains(&y)
                && self.m_ec(x) == self.m_ec(y)
            {
                pairs.push((x, y));
                exprs.push(e);
            }
        }
        (pairs, exprs)
    }

    fn ec_members(&self) -> Rc<Vec<usize>> {
        if !self.memo.on.get() {
            return Rc::new(self.ec_members_now());
        }
        if let Some(m) = &*self.memo.members.borrow() {
            return m.clone();
        }
        let m = Rc::new(self.ec_members_now());
        *self.memo.members.borrow_mut() = Some(m.clone());
        m
    }

    /// `ec_members` (the list given, while the search runs) with each member's class and
    /// its FROM item as a bit.
    fn member_info(&self, members: &[usize]) -> Rc<Vec<(usize, u32, usize)>> {
        if let Some(m) = &*self.memo.member_info.borrow()
            && m.len() == members.len()
        {
            return m.clone();
        }
        let m = Rc::new(members.iter().map(|&g| (self.m_ec(g), 1u32 << self.m_leaf(g), g)).collect::<Vec<_>>());
        *self.memo.member_info.borrow_mut() = Some(m.clone());
        m
    }

    fn ec_members_now(&self) -> Vec<usize> {
        // process_equivalence over the equalities as written, in deconstruct_jointree's
        // order (`ec_written`), then the clauses the group has beyond them (a semi join's,
        // made after the FROM list's): a clause's left member first; two classes merged
        // keep the left member's class's members first (ec1's list_concat).
        let mut lists: Vec<Vec<usize>> = Vec::new();
        let add = |x: usize, y: usize, lists: &mut Vec<Vec<usize>>| {
            let find = |g: usize, lists: &Vec<Vec<usize>>| lists.iter().position(|l| l.contains(&g));
            match (find(x, lists), find(y, lists)) {
                (None, None) if x == y => lists.push(vec![x]),
                (None, None) => lists.push(vec![x, y]),
                (Some(i), None) => lists[i].push(y),
                (None, Some(j)) => lists[j].push(x),
                (Some(i), Some(j)) if i != j => {
                    let moved = std::mem::take(&mut lists[j]);
                    lists[i].extend(moved);
                    lists.remove(j);
                }
                _ => {}
            }
        };
        for &(x, y) in &self.ec_written {
            add(x, y, &mut lists);
        }
        for c in self.clauses.iter().filter(|c| !c.derived) {
            if self.clause_ec(c).is_none() {
                continue;
            }
            let (a, b, _, _) = c.eq.as_ref().unwrap();
            match (self.mem_id(a), self.mem_id(b)) {
                (Some(x), Some(y)) => add(x, y, &mut lists),
                (Some(x), None) | (None, Some(x)) => add(x, x, &mut lists),
                _ => {}
            }
        }
        lists.concat()
    }

    /// The member of class `e` in relation `set` a join clause equates
    /// (generate_join_implied_equalities_normal): a Var (column) before an expression,
    /// else the first in the class.
    fn first_member(&self, members: &[usize], e: usize, set: u32) -> Option<usize> {
        // (While the search runs: the members' classes and items as kept, the class's
        // looked through without asking each member for them.)
        if self.memo.on.get() {
            let info = self.member_info(members);
            let semis = self.sjs.iter().any(|s| matches!(s.kind, JoinKind::Semi | JoinKind::Anti));
            let mut it = info
                .iter()
                .filter(|&&(ec, bit, g)| ec == e && bit & set != 0 && !(semis && self.hidden(self.m_leaf(g), set)))
                .map(|&(_, _, g)| g);
            let first = it.next()?;
            if first < self.ec.len() {
                return Some(first);
            }
            return Some(it.find(|&g| g < self.ec.len()).unwrap_or(first));
        }
        let mut it = members
            .iter()
            .copied()
            .filter(|&g| self.m_ec(g) == e && (1u32 << self.m_leaf(g)) & set != 0 && !self.hidden(self.m_leaf(g), set));
        let first = it.next()?;
        if first < self.ec.len() {
            return Some(first);
        }
        Some(it.find(|&g| g < self.ec.len()).unwrap_or(first))
    }

    /// generate_join_implied_equalities_normal over the rows the inputs' paths return
    /// (`ol`, `il`: their group columns): a class's clause between the relations equates
    /// each one's first member. The search took the first members not on the right of a
    /// semi join made inside the relation (`hidden`: the engine's semi join returns its
    /// left row only); one there whose relation is joined unique-ified returns its columns,
    /// as Postgres's semi join relation does, and its clause is the join's.
    fn returned_members(&self, cs: &[usize], oset: u32, iset: u32, ol: &[usize], il: &[usize]) -> Vec<usize> {
        if self.kind != JoinKind::Inner || self.general && !self.semi_classes() {
            return cs.to_vec();
        }
        let members = self.ec_members();
        let first = |e: usize, set: u32, layout: &[usize]| -> Option<(usize, bool)> {
            let g = self.first_member_in(&members, e, set, layout)?;
            Some((g, self.hidden(self.m_leaf(g), set)))
        };
        cs.iter()
            .map(|&c| {
                let Some(e) = self.clause_ec(&self.clauses[c]) else { return c };
                let (Some((x, hx)), Some((y, hy))) = (first(e, oset, ol), first(e, iset, il)) else { return c };
                if !(hx || hy) || self.equates(&self.clauses[c], x, y) {
                    return c;
                }
                (0..self.clauses.len())
                    .find(|&j| self.clause_ec(&self.clauses[j]) == Some(e) && self.equates(&self.clauses[j], x, y))
                    .unwrap_or(c)
            })
            .collect()
    }

    /// `first_member` among the members a path's row (`layout`, group columns) returns.
    fn first_member_in(&self, members: &[usize], e: usize, set: u32, layout: &[usize]) -> Option<usize> {
        let mut it = members.iter().copied().filter(|&g| {
            self.m_ec(g) == e && (1u32 << self.m_leaf(g)) & set != 0 && self.m_columns(g).iter().all(|c| layout.contains(c))
        });
        let first = it.next()?;
        if first < self.ec.len() {
            return Some(first);
        }
        Some(it.find(|&g| g < self.ec.len()).unwrap_or(first))
    }

    /// The group columns a member reads.
    fn m_columns(&self, g: usize) -> Vec<usize> {
        match g.checked_sub(self.ec.len()) {
            Some(k) => self.xm[k].expr.columns(),
            None => vec![g],
        }
    }

    /// Leaf `l`'s columns don't come out of relation `set`: it is on the right of a semi or
    /// anti join made inside `set` (the engine's semi join returns its left side's row
    /// only, where Postgres's can carry the right side's Vars its reltarget needs). It is made
    /// as soon as the relations it needs of its left side are there (min_lefthand), the rest
    /// of its FROM list (syn_lefthand) joined above it.
    fn hidden(&self, l: usize, set: u32) -> bool {
        self.sjs.iter().any(|s| {
            matches!(s.kind, JoinKind::Semi | JoinKind::Anti) && s.syn_r >> l & 1 == 1 && (s.min_l | s.min_r) & !set == 0
        })
    }

    /// A group with semi joins and no other non-inner join: its semi joins' clauses go into
    /// equivalence classes as its inner joins' do (deconstruct_distribute: a semi join adds
    /// no nonnullable relations, so distribute_qual_to_rels leaves maybe_equivalence on for
    /// its quals; process_equivalence), and so the classes choose its joins' clauses.
    pub(super) fn semi_classes(&self) -> bool {
        self.general
            && (self.reduced_semi_classes
                || self.sjs.iter().any(|j| j.kind == JoinKind::Semi)
                    && self.sjs.iter().all(|j| matches!(j.kind, JoinKind::Semi | JoinKind::Anti)))
            && self.phvs.is_empty()
    }

    /// A clause of one of the group's semi joins: in its classes (`semi_classes`), as an
    /// inner join's is. (An anti join's own clauses are an outer join's: in none.)
    pub(super) fn semi_clause(&self, c: &Clause) -> bool {
        c.sj.is_some_and(|t| self.sjs.get(t).is_some_and(|j| j.kind == JoinKind::Semi))
    }

    /// Add the equalities between equivalence class members of different FROM items the
    /// query doesn't write. A join checks one equality per class, so every pair must have one:
    /// where no clause has the two members' types, the operator the parser finds for them
    /// (18.6 looks in the class's operator families: `int8 = int4`); a class with a pair that
    /// has none is no class, its clauses checked as written (ec_broken).
    fn derive_equalities(&mut self) {
        let members = self.ec_members();
        let n = self.clauses.len();
        let mut add = Vec::new();
        let mut broken: Vec<usize> = Vec::new();
        for (i, &x) in members.iter().enumerate() {
            for &y in &members[i + 1..] {
                if self.m_ec(x) != self.m_ec(y) || self.m_leaf(x) == self.m_leaf(y) || broken.contains(&self.m_ec(x)) {
                    continue;
                }
                let exists = self.clauses[..n].iter().any(|c| self.equates(c, x, y));
                if exists {
                    continue;
                }
                // The class's operator, from one of its clauses over the same types.
                let m_ty = |g: usize| match g.checked_sub(self.ec.len()) {
                    Some(k) => self.xm[k].expr.ty(),
                    None => self.col_type(g),
                };
                let (tx, ty) = (m_ty(x), m_ty(y));
                let mut of_class = self.clauses[..n].iter().filter(|c| self.clause_ec(c) == Some(self.m_ec(x)));
                let same = of_class.clone().find(|c| {
                    c.eq.as_ref().is_some_and(|(a, b, _, _)| {
                        a.ty().without_typmod() == tx.without_typmod()
                            && b.ty().without_typmod() == ty.without_typmod()
                    })
                });
                let int = |t: &DataType| matches!(t, DataType::Int2 | DataType::Int4 | DataType::Int8);
                let found = match same {
                    Some(c) => match &c.expr {
                        Expr::Call(def, _, rt) => Some((c, def.clone(), rt.clone(), true)),
                        _ => None,
                    },
                    // (Hashed and merged across types within integer_ops only.)
                    None => of_class.next().zip(crate::sql::func::resolve_binop("=", &tx, &ty).ok()).and_then(|(c, r)| {
                        (r.arg_types.len() == 2 && r.arg_types[0].same_base(&tx) && r.arg_types[1].same_base(&ty))
                            .then(|| (c, r.def.clone(), DataType::Bool, int(&tx) && int(&ty)))
                    }),
                };
                let Some((template, mut def, rt, sorts)) = found else {
                    broken.push(self.m_ec(x));
                    continue;
                };
                // (The operator found for two other types compares under the class's collation too.)
                if let Expr::Call(d, ..) = &template.expr
                    && def.coll.is_none()
                    && d.coll.is_some()
                {
                    def = Arc::new(crate::sql::func::FuncDef { coll: d.coll.clone(), ..(*def).clone() });
                }
                let (ex, ey) = (self.m_expr(x, tx.clone()), self.m_expr(y, ty.clone()));
                let (lx, ly) = (1u32 << self.m_leaf(x), 1u32 << self.m_leaf(y));
                let expr = Expr::Call(def, vec![ex.clone(), ey.clone()], rt);
                // (The engine merges on a column against an expression, not two of them.)
                let cols = sorts && (key_col(&ex).is_some() || key_col(&ey).is_some());
                let eq = Some((ex, ey, lx, ly));
                add.push(Clause {
                    cost: costs::qual_cost(&expr),
                    expr,
                    leaves: lx | ly,
                    name_text: mergeable_name_text(template.mergeable && cols, &eq),
                    eq,
                    hashable: template.hashable && sorts,
                    mergeable: template.mergeable && cols,
                    ecable: true,
                    commutes: template.commutes,
                    on: false,
                    derived: true,
                    sj: None,
                    req: lx | ly,
                    nullable: 0,
                    sel_div: Vec::new(),
                });
            }
        }
        add.retain(|c| self.clause_ec(c).is_none_or(|e| !broken.contains(&e)));
        self.clauses.extend(add);
        self.dissolve(&broken);
    }

    /// The classes `broken` are none: every member a class of its own.
    fn dissolve(&mut self, broken: &[usize]) {
        for h in 0..self.ec.len() {
            if broken.contains(&self.ec[h]) {
                self.ec[h] = h;
            }
        }
        for (k, m) in self.xm.iter_mut().enumerate() {
            if broken.contains(&m.ec) {
                m.ec = usize::MAX - k;
            }
        }
    }

    /// The orientation an equivalence class's join clauses get from their first
    /// derivation (create_join_clause reuses a clause either way round, never an original
    /// one): before the join search, check_index_predicates for each relation with a
    /// partial index (the other relations' member first), then the index paths of each
    /// relation with an index on a member (its member first), relations in order.
    fn orient_ec_clauses(&mut self) {
        let members = self.ec_members();
        if members.len() < 2 {
            return;
        }
        let mut oriented: Vec<(usize, usize)> = Vec::new();
        let known = |o: &[(usize, usize)], x: usize, y: usize| o.iter().any(|&(p, q)| (p == x && q == y) || (p == y && q == x));
        let leaf_cols = |s: &Self, l: usize, c: usize| -> Option<usize> {
            let g = s.leaves[l].off + c;
            members.contains(&g).then_some(g)
        };
        // (Relations in range table order, as set_base_rel_sizes / set_base_rel_pathlists
        // visit them: a rule action's OLD relation, the statement's, comes before the
        // action's own target though it is last in the action's FROM list.)
        let mut by_rti: Vec<usize> = (0..self.leaves.len()).collect();
        by_rti.sort_by_key(|&l| (self.leaves[l].scan.as_ref().map_or(usize::MAX, |(sp, _)| sp.rti.0), l));
        // (check_index_predicates: one clause per class, its first member in the other
        // relations and its first in this one.)
        for &l in &by_rti {
            let Some((_, rel)) = &self.leaves[l].scan else { continue };
            if !rel.indexes.iter().any(|ii| !ii.pred.is_empty()) {
                continue;
            }
            let mut ecs: Vec<usize> = Vec::new();
            for &g in members.iter() {
                if self.m_leaf(g) == l && !ecs.contains(&self.m_ec(g)) {
                    ecs.push(self.m_ec(g));
                }
            }
            for e in ecs {
                let outer = members.iter().copied().find(|&g| self.m_ec(g) == e && self.m_leaf(g) != l);
                let inner = members.iter().copied().find(|&g| self.m_ec(g) == e && self.m_leaf(g) == l);
                if let (Some(x), Some(y)) = (outer, inner)
                    && !known(&oriented, x, y)
                {
                    oriented.push((x, y));
                }
            }
        }
        // (match_eclass_clauses_to_index: the indexed member with every other one.)
        for &l in &by_rti {
            let Some((_, rel)) = &self.leaves[l].scan else { continue };
            // (An expression index's key that is an expression member of the class too.)
            let off = self.leaves[l].off;
            let mut keyed: Vec<usize> = Vec::new();
            for ii in rel.indexes.iter() {
                if !matches!(ii.am, crate::sql::paths::Am::Btree | crate::sql::paths::Am::Hash) {
                    continue;
                }
                for k in &ii.keys {
                    let g = match k {
                        Expr::Col(c, _) => leaf_cols(self, l, *c),
                        k => self
                            .xm
                            .iter()
                            .position(|m| m.leaf == l && m.expr.clone().shift_cols(-(off as isize)).same_as(k))
                            .map(|x| self.ec.len() + x),
                    };
                    if let Some(g) = g
                        && !keyed.contains(&g)
                    {
                        keyed.push(g);
                    }
                }
            }
            for g in keyed {
                for &h in members.iter() {
                    if self.m_ec(h) == self.m_ec(g) && self.m_leaf(h) != l && !known(&oriented, g, h) {
                        oriented.push((g, h));
                    }
                }
            }
        }
        self.derives.borrow_mut().extend(oriented.iter().map(|&(x, y)| (x, y, false)));
        self.put_orientation(&oriented);
    }

    /// ec_derives during the join search: the class clause between members `x` and `y`
    /// made now, in that order, unless one was made before; `apply`: the order to put on
    /// the clause (else the clause as the search shows it already has it).
    fn note_derived(&self, x: usize, y: usize, apply: bool) {
        let mut d = self.derives.borrow_mut();
        if !d.iter().any(|&(p, q, _)| (p == x && q == y) || (p == y && q == x)) {
            d.push((x, y, apply));
        }
    }

    /// The class clauses whose first making the join search found (a parameterized join
    /// path's, `note_derived`) in that order.
    fn orient_derived(&mut self) {
        let pairs: Vec<(usize, usize)> =
            self.derives.borrow().iter().filter(|d| d.2).map(|&(x, y, _)| (x, y)).collect();
        if !pairs.is_empty() {
            self.put_orientation(&pairs);
        }
    }

    /// The class clauses between the members of `oriented` pairs shown in that order.
    fn put_orientation(&mut self, oriented: &[(usize, usize)]) {
        // (Members by `mem_id`: expression members' clauses too.)
        let flips: Vec<usize> = (0..self.clauses.len())
            .filter(|&i| {
                let c = &self.clauses[i];
                // (A semi join's own clause is a class's as an inner join's is, in a group
                // of semi joins.)
                if !c.ecable || c.on && !(self.semi_classes() && self.semi_clause(c)) {
                    return false;
                }
                let Some((a, b, _, _)) = &c.eq else { return false };
                let (Some(x), Some(y)) = (self.mem_id(a), self.mem_id(b)) else { return false };
                oriented.contains(&(y, x)) && a.ty().without_typmod() == b.ty().without_typmod()
            })
            .collect();
        for i in flips {
            let c = &mut self.clauses[i];
            let Expr::Call(def, args, rt) = &c.expr else { continue };
            if args.len() != 2 {
                continue;
            }
            // (Only the clause as shown: the class's members keep the order their clauses
            // brought them in.)
            c.expr = Expr::Call(def.clone(), vec![args[1].clone(), args[0].clone()], rt.clone());
        }
    }

    /// The clauses joining `a` and `b` (in a set together, in neither alone); clauses of
    /// one leaf or none (an outer join's ON condition on its preserved side, a volatile
    /// one) belong to the last join. Of an equivalence class's equalities just one joins
    /// them: its first member of `a` with its first of `b`.
    fn crossing(&self, a: u32, b: u32) -> Vec<usize> {
        (*self.crossing_rc(a, b)).clone()
    }

    /// Whether any clause joins `a` and `b` (`crossing` not empty).
    fn crosses(&self, a: u32, b: u32) -> bool {
        !self.crossing_rc(a, b).is_empty()
    }

    fn crossing_rc(&self, a: u32, b: u32) -> Rc<Vec<usize>> {
        if self.memo.on.get()
            && let Some(v) = self.memo.crossing.borrow().get(&(a, b))
        {
            return v.clone();
        }
        let mut out = self.crossing_all(a, b);
        out.retain(|&ci| !self.oj_const_redundant(ci, a, b));
        let out = Rc::new(out);
        if self.memo.on.get() {
            self.memo.crossing.borrow_mut().insert((a, b), out.clone());
        }
        out
    }

    /// reconsider_outer_join_clauses: a left join's `x = y` where each side's relation
    /// equates its column with the same constant in its own restrictions (the outer side's
    /// written so, the nullable side's derived from it, `optimize::join`) is true for every
    /// pair it is checked on while neither relation is null-extended yet: Postgres replaces
    /// it with a constant-TRUE clause (its outer-join form, the outer side's column nulled
    /// by a lower outer join, keeps the clause).
    fn oj_const_redundant(&self, ci: usize, a: u32, b: u32) -> bool {
        let c = &self.clauses[ci];
        let left_oj = match c.sj {
            Some(t) => self.sjs.get(t).is_some_and(|j| matches!(j.kind, JoinKind::Left | JoinKind::Anti)),
            None => !self.general && c.on && matches!(self.kind, JoinKind::Left | JoinKind::Right | JoinKind::Anti),
        };
        let Some((x, y, xl, yl)) = &c.eq else { return false };
        if !left_oj || !c.ecable || xl.count_ones() != 1 || yl.count_ones() != 1 {
            return false;
        }
        let constant = |e: &Expr| -> Option<Expr> {
            let g = key_col(e)?;
            let l = *self.leaf_of.get(g)?;
            let col = g - self.leaves[l].off;
            // (A pulled-up view's projection over its table: the table's restrictions,
            // the column through the projection.)
            let (quals, col): (Vec<Expr>, usize) = match (&self.leaves[l].scan, &self.leaves[l].plan) {
                (Some((_, rel)), _) => (rel.quals.clone(), col),
                (None, Plan::Project { input, exprs }) => match (&**input, exprs.get(col)) {
                    (Plan::Scan(sp), Some(Expr::Col(j, _))) => {
                        let mut q = Vec::new();
                        if let Some(f) = &sp.filter {
                            crate::sql::binder::optimize::conjuncts(f.clone(), &mut q);
                        }
                        (q, *j)
                    }
                    _ => return None,
                },
                _ => return None,
            };
            quals.iter().find_map(|q| {
                let Expr::Call(d, args, _) = q else { return None };
                if d.name != "=" || args.len() != 2 {
                    return None;
                }
                match (&args[0], &args[1]) {
                    (k, Expr::Const(..)) if key_col(k) == Some(col) => Some(args[1].clone()),
                    (Expr::Const(..), k) if key_col(k) == Some(col) => Some(args[0].clone()),
                    _ => None,
                }
            })
        };
        let (Some(kx), Some(ky)) = (constant(x), constant(y)) else { return false };
        if !kx.same_as(&ky) || x.ty().without_typmod() != y.ty().without_typmod() {
            return false;
        }
        // (Neither relation nulled by an outer join made inside its side.)
        let side = |l: u32| if l & a != 0 { a } else { b };
        let fresh = |l: u32| {
            self.sjs
                .iter()
                .all(|t| t.syn_r & l == 0 || t.syn_l & side(l) == 0)
        };
        fresh(*xl) && fresh(*yl)
    }

    /// `oj_const_redundant` of clause `ci` at its own outer join (its syntactic sides):
    /// reconsider_outer_join_clauses dropped it from every RestrictInfo list it would
    /// parameterize a path from.
    pub(super) fn oj_const_dropped(&self, ci: usize) -> bool {
        let (a, b) = match self.clauses[ci].sj {
            Some(t) => self.sjs.get(t).map_or((0, 0), |j| (j.syn_l, j.syn_r)),
            None => (0, 0),
        };
        self.oj_const_redundant(ci, a, b)
    }

    fn crossing_all(&self, a: u32, b: u32) -> Vec<usize> {
        // (In a group with outer joins: its clauses as written; with semi joins only,
        // theirs are in classes too, one per class, below.)
        let all: Vec<usize> = if self.general {
            self.general_restrict(a, b)
        } else {
            let u = a | b;
            let full = (1u32 << self.leaves.len()) - 1;
            (0..self.clauses.len())
                .filter(|&i| {
                    let l = self.clauses[i].leaves;
                    l & !u == 0
                        && ((l & !a != 0 && l & !b != 0) || (l.count_ones() <= 1 && u == full))
                })
                .collect()
        };
        if all.is_empty() {
            return all;
        }
        // (What follows chooses among these. In a group with outer joins their own clauses and
        // what waits for them are checked as written, the inner joins' equalities a class each.)
        let mixed = self.general && !self.semi_classes();
        if !mixed && !matches!(self.kind, JoinKind::Inner | JoinKind::Semi) && !self.clauses.iter().any(|c| c.derived) {
            return all;
        }
        let members = self.ec_members();
        let mut chosen: Vec<(usize, usize)> = Vec::new(); // (ec, clause)
        let mut out = Vec::new();
        for &i in &all {
            let c = &self.clauses[i];
            let Some(e) = self.clause_ec(c).filter(|_| !mixed || self.classed(c)) else {
                if !c.derived {
                    out.push(i);
                }
                continue;
            };
            if chosen.iter().any(|(x, _)| *x == e) {
                continue;
            }
            // generate_join_implied_equalities_normal: the first members on each side.
            let first = |s: u32| self.first_member(&members, e, s);
            let pick = match (first(a), first(b)) {
                (Some(x), Some(y)) => all.iter().copied().find(|&j| self.equates(&self.clauses[j], x, y) && (!mixed || self.classed(&self.clauses[j]))),
                _ => None,
            };
            match pick {
                Some(j) => {
                    chosen.push((e, j));
                    out.push(j);
                }
                // generate_join_implied_equalities_broken: no equality between those
                // members (none written, none derivable): the class's own clauses here.
                None => {
                    chosen.push((e, i));
                    for &j in &all {
                        let cj = &self.clauses[j];
                        if !cj.derived && self.clause_ec(cj) == Some(e) && (!mixed || self.classed(cj)) && !out.contains(&j) {
                            out.push(j);
                        }
                    }
                }
            }
        }
        out.sort_unstable();
        out
    }

    fn jt(&self) -> Jt {
        match self.kind {
            JoinKind::Inner => Jt::Inner,
            JoinKind::Left => Jt::Left,
            JoinKind::Right => Jt::Right,
            JoinKind::Full => Jt::Full,
            JoinKind::Semi => Jt::Semi,
            JoinKind::Anti => Jt::Anti,
        }
    }

    /// The width of a relation's columns needed above it (build_joinrel_tlist).
    fn width_of(&self, set: u32) -> u32 {
        // (The columns each clause and PlaceHolderVar reads, once: every column of the set
        // asks about all of them.)
        let reads = self.reads_now();
        let reads = &*reads;
        let mut w = 0;
        for (l, leaf) in self.leaves.iter().enumerate() {
            if set & (1 << l) == 0 {
                continue;
            }
            for k in 0..leaf.ncols {
                let g = leaf.off + k;
                if self.needed_above_in(g, set, Some(reads)) {
                    w += leaf.cols[k].0;
                }
            }
            w += leaf.whole;
        }
        // (The PlaceHolderVars it computes that are needed above it: build_joinrel_tlist.)
        for p in &self.phvs {
            if p.eval_at & !set == 0 && self.needed_above_in(p.col, set, Some(reads)) {
                w += costs::type_width(&p.expr.ty());
            }
        }
        w
    }

    /// Column `g` is needed above relation `set`: by the group's consumers or a clause
    /// reaching outside the set (or a PlaceHolderVar evaluated above it).
    fn needed_above(&self, g: usize, set: u32) -> bool {
        // (While the search runs, the clauses' reads are known: `width_of`.)
        if self.memo.on.get() {
            let reads = self.reads_now();
            return self.needed_above_in(g, set, Some(&reads));
        }
        self.needed_above_in(g, set, None)
    }

    /// The columns each clause and PlaceHolderVar reads, by column (while the search runs
    /// they stay as they are: made once).
    fn reads_now(&self) -> Rc<Reads> {
        let fresh = || {
            Rc::new(Reads {
                clauses_of: Reads::by_column(self.clauses.iter().map(|c| c.expr.columns())),
                phvs_of: Reads::by_column(self.phvs.iter().map(|p| p.expr.columns())),
            })
        };
        if self.memo.on.get() {
            self.memo.reads.borrow_mut().get_or_insert_with(fresh).clone()
        } else {
            fresh()
        }
    }

    /// `needed_above`, with the columns the clauses and PlaceHolderVars read when known.
    fn needed_above_in(&self, g: usize, set: u32, reads: Option<&Reads>) -> bool {
        if self.needed.get(g).copied().unwrap_or(false) {
            return true;
        }
        // (The clauses, and the PlaceHolderVars, reading the column that `f` holds for: from
        // the column's list when the reads are known.)
        let none: Vec<u32> = Vec::new();
        let any_clause = |f: &dyn Fn(&Clause) -> bool| match reads {
            Some(r) => r.clauses_of.get(g).unwrap_or(&none).iter().any(|&i| f(&self.clauses[i as usize])),
            None => self.clauses.iter().any(|c| f(c) && c.expr.columns().contains(&g)),
        };
        let any_phv = |f: &dyn Fn(&Phv) -> bool| match reads {
            Some(r) => r.phvs_of.get(g).unwrap_or(&none).iter().any(|&i| f(&self.phvs[i as usize])),
            None => self.phvs.iter().any(|p| f(p) && p.expr.columns().contains(&g)),
        };
        // (A clause over one side of an outer join only is checked at a join, not below it,
        // where the join is its own (its preserved side's) or it is a WHERE clause on the
        // nullable side (`u.x IS NULL`): what it reads goes up to the relations it requires,
        // as distribute_qual_to_rels adds its Vars with required_relids.)
        let full = (1u32 << self.leaves.len()) - 1;
        // (One over an item alone that wasn't moved into it is checked at a join above it.)
        if any_clause(&|c| (c.leaves | c.req) & !set != 0 || (c.on && !self.general && set != full) || c.leaves.is_power_of_two() && set == c.leaves && set != full) {
            return true;
        }
        // (generate_base_implied_equalities_no_const: an equivalence class's member Vars are
        // needed at every join of the class's relations, its clause there may equate any
        // of them: a semi join's right side's member comes out of it too.)
        if self.kind == JoinKind::Inner
            && self.semi_classes()
            && let Some(&e) = self.ec.get(g)
            && self.leaf_of.get(g).is_some_and(|&l| set >> l & 1 == 1)
            && (0..self.ec.len()).any(|h| h != g && self.ec[h] == e && self.leaf_of.get(h).is_some_and(|&l| set >> l & 1 == 0))
        {
            return true;
        }
        // (A PlaceHolderVar a clause checked above the relation reads (an outer join
        // delays it there): computed here, read there.)
        if self.phv(g).is_some() && any_clause(&|c| c.req & !set != 0) {
            return true;
        }
        any_phv(&|p| p.eval_at & !set != 0 && p.col != g)
    }

    /// Column `g` is one the scan of `set`, an item, has to give: needed above it, or read by a PlaceHolderVar computed at it
    /// (its target's: check_index_only, deparseTargetList).
    /// One reads what another computes in place, however many there are of them.
    fn given_by(&self, g: usize, set: u32) -> bool {
        self.given_by_in(g, set, &self.reads_now())
    }

    /// `given_by`, with the columns the clauses and PlaceHolderVars read.
    fn given_by_in(&self, g: usize, set: u32, reads: &Reads) -> bool {
        self.needed_above_in(g, set, Some(reads))
            || reads.phvs_of.get(g).into_iter().flatten().any(|&i| {
                let p = &self.phvs[i as usize];
                p.eval_at & !set == 0 && p.col != g && self.given_by_in(p.col, set, reads)
            })
    }

    fn rel_index(&self, set: u32) -> Option<usize> {
        self.rel_map.get(&set).copied()
    }

    /// A relation joins `rels`: the first of its set is the set's (`rel_index`; a
    /// unique-ified copy pushed for a while has its original's set).
    fn push_rel(&mut self, rel: JRel) -> usize {
        let i = self.rels.len();
        self.rel_map.entry(rel.set).or_insert(i);
        self.rels.push(rel);
        i
    }

    /// `JoinMeta::tlist` for a join of the relation `set` whose row has the group
    /// columns `layout`: by the join relation's leaf order (`JRel::tl`); empty when that
    /// is the row's own order.
    fn tlist_order(&self, set: u32, layout: &[usize]) -> Vec<usize> {
        let full = (1u32 << self.leaves.len()) - 1;
        if self.top_level && set == full {
            return Vec::new();
        }
        let Some(tl) = self.rel_index(set).map(|i| &self.rels[i].tl) else {
            return Vec::new();
        };
        let rank = |g: usize| self.leaf_of.get(g).and_then(|l| tl.iter().position(|x| x == l)).unwrap_or(usize::MAX);
        let mut order: Vec<usize> = (0..layout.len()).collect();
        order.sort_by_key(|&i| (rank(layout[i]), i));
        if order.iter().enumerate().all(|(i, &j)| i == j) {
            return Vec::new();
        }
        order
    }
}

// ── base relations ──

impl Search<'_, '_, '_> {
    /// A sorted subquery leaf's order (convert_subquery_pathkeys), as far as it is useful
    /// to a merge join or the query's order (truncate_useless_pathkeys).
    fn opaque_keys(&self, l: usize) -> Vec<GKey> {
        let leaf = &self.leaves[l];
        let mut p = &leaf.plan;
        // (Column positions of the leaf's row in the current node's row.)
        let mut map: Vec<Option<usize>> = (0..leaf.ncols).map(Some).collect();
        let mut limit_keys: Option<usize> = None;
        let mut keys = loop {
            match p {
                // (A subquery planned apart: its ORDER BY's keys at most.)
                Plan::Barrier { input, sorted, .. } => {
                    if let Some(n) = sorted {
                        limit_keys = Some(limit_keys.map_or(*n, |m| m.min(*n)));
                    }
                    p = input;
                }
                Plan::Limit { input, .. } | Plan::LockRows { input, .. } | Plan::Filter { input, .. } => p = input,
                Plan::Project { input, exprs } => {
                    map = map
                        .iter()
                        .map(|m| m.and_then(|i| match exprs.get(i) {
                            Some(Expr::Col(j, _)) => Some(*j),
                            _ => None,
                        }))
                        .collect();
                    p = input;
                }
                Plan::Sort { keys, .. } => break keys.clone(),
                // (A materialized CTE's scan keeps its query's order.)
                Plan::CteScan { name, .. } => break crate::sql::explain::cte_order(name),
                // (A subquery's ORDER BY an index scan gives.)
                Plan::Scan(sp) if matches!(sp.access, Access::Index { ordered: true, .. }) => {
                    break crate::sql::paths::index_order(self.pl.ctx, sp);
                }
                // (A sorted grouping's output, its group keys first: the subquery's
                // GroupAggregate path keeps their order, convert_subquery_pathkeys.)
                Plan::Agg { groups, sets: None, .. } if !groups.is_empty() => {
                    let Some(gs) = crate::sql::explain::estimate(&Arc::new(p.clone()), self.pl.ctx).group_sort else {
                        return Vec::new();
                    };
                    break gs
                        .into_iter()
                        .filter_map(|(i, desc, nulls_first)| {
                            groups.get(i).map(|g| crate::sql::plan::SortKey {
                                expr: Expr::Col(i, g.ty()),
                                desc,
                                nulls_first,
                                using: None,
                            })
                        })
                        .collect();
                }
                _ => return Vec::new(),
            }
        };
        if let Some(n) = limit_keys {
            keys.truncate(n);
        }
        let mut out: Vec<GKey> = Vec::new();
        for k in &keys {
            let Expr::Col(c, _) = &k.expr else { break };
            if k.using.is_some() {
                break;
            }
            let Some(local) = map.iter().position(|m| *m == Some(*c)) else {
                break;
            };
            let g = leaf.off + local;
            let gk = GKey {
                ec: self.value_ec(g),
                desc: k.desc,
                nulls_first: k.nulls_first,
                op: None,
            };
            if out.iter().any(|x| x.ec == gk.ec) {
                continue;
            }
            out.push(gk);
        }
        self.useful_leaf_keys(l, out)
    }

    /// truncate_useless_pathkeys for leaf `l`'s pathkeys: as far as the query's order or a
    /// merge join on a clause goes.
    fn useful_leaf_keys(&self, l: usize, mut out: Vec<GKey>) -> Vec<GKey> {
        let q = self.query_keys();
        let ordering = out.iter().zip(&q).take_while(|(a, b)| a == b).count();
        let merging = out
            .iter()
            .take_while(|k| {
                self.clauses.iter().any(|c| {
                    (c.hashable || c.mergeable)
                        && c.eq.as_ref().is_some_and(|(a, b, _, _)| {
                            [a, b].iter().any(|e| key_col(e).is_some_and(|g| {
                                self.ec[g] == k.ec && (1u32 << self.leaf_of[g]) == 1u32 << l
                            }))
                        })
                })
            })
            .count();
        out.truncate(ordering.max(merging));
        out
    }

    /// The leaf's paths: its scan's (merge-useful orderings too) and parameterized index
    /// scans, or its one estimate.
    fn base_rel(&mut self, l: usize) {
        let set = 1u32 << l;
        let width = self.width_of(set);
        let leaf = &self.leaves[l];
        let mut rel = JRel {
            set,
            rows: leaf.rel_rows,
            width,
            paths: Vec::new(),
            param: Vec::new(),
            tl: vec![l],
            partial: Vec::new(),
        };
        match &leaf.scan {
            None => {
                let (params, _) = leaf.lateral.clone().unwrap_or_default();
                // (Parameterized by its lateral_relids: the items it reads, and those they
                // read in turn.)
                let req = if leaf.lateral.is_some() { self.lateral_closure(l) } else { 0 };
                let leaf = &self.leaves[l];
                let keys = self.opaque_keys(l);
                let jp = JP {
                    node: JNode::Opaque {
                        leaf: l,
                        kind: leaf.kind,
                        params,
                        merged: None,
                        sub: None,
                    },
                    rows: leaf.rows,
                    startup: leaf.startup,
                    total: leaf.total,
                    width,
                    disabled: leaf.disabled,
                    keys,
                    req,
                    set,
                };
                // A LATERAL item has only its path parameterized by what it reads.
                if req != 0 {
                    rel.param.push(Rc::new(jp));
                } else {
                    rel.paths.push(Rc::new(jp));
                    if let Some(ap) = self.append_plain_path(l, width) {
                        add_jpath(&mut rel.paths, ap, self.startup);
                    }
                    for mp in self.merged_paths(l, width) {
                        add_jpath(&mut rel.paths, mp, self.startup);
                    }
                    for sp in self.subquery_alt_paths(l, width) {
                        add_jpath(&mut rel.paths, sp, self.startup);
                    }
                    rel.param = self.append_param_paths(l, width).into_iter().map(Rc::new).collect();
                    if let Some(f) = self.fdw_adopt(l) {
                        self.fdw_rels.push((set, std::sync::Arc::new(f)));
                    }
                }
            }
            Some((_, r)) => {
                let mut r = r.shallow_with_quals();
                // (A relation with lateral_relids: its index paths repeat once per row of
                // them, build_index_paths' loop_count.)
                if self.has_lat(l) {
                    r.loop_count = self.loop_count(l, 0);
                }
                let r = Rc::new(r);
                let want = self.leaf_want(l, &r);
                // (Parameterized by its lateral_relids, the join clauses movable into it then
                // checked by its paths: get_baserel_parampathinfo.)
                let lat_rel = if self.has_lat(l) { self.lateral_param_rel(l, &r, self.lateral_closure(l)) } else { None };
                let (pr, params, enforced) = match lat_rel {
                    Some((pr, ps, en)) => (Rc::new(pr), ps, en),
                    None => (r.clone(), Vec::new(), Vec::new()),
                };
                let fdw = self.fdw_base(l);
                let mut fdw_plain = None;
                let paths = self.pl.paths(&pr, &want);
                // (Its partial index and bitmap paths are made along with these.)
                // (A catalog's stand-in has no partial paths: its rows are made whole.)
                if self.par.is_some() && !self.has_lat(l) && fdw.is_none() && self.leaves[l].sys.is_none() {
                    rel.partial = self.base_partial(l, width, &pr, &paths);
                }
                for mut p in paths {
                    // (A wrapper's scan: its own estimate, estimate_path_cost_size's; its
                    // orderings are the remote server's, `fdw_sorted_paths`.)
                    if let Some(f) = &fdw {
                        if !p.keys.is_empty() {
                            continue;
                        }
                        (p.startup, p.total, p.rows) = (f.startup, f.total, f.rows);
                        fdw_plain = Some(p.clone());
                    }
                    let keys = self.gkeys(l, &p.keys);
                    rel.paths.push(Rc::new(JP {
                        rows: p.rows,
                        startup: p.startup,
                        total: p.total,
                        width,
                        disabled: p.disabled,
                        keys,
                        req: 0,
                        set,
                        node: JNode::Scan {
                            leaf: l,
                            path: p,
                            params: params.clone(),
                            enforced: enforced.clone(),
                            rel: pr.clone(),
                        },
                    }));
                }
                let remote_estimate = fdw.as_ref().is_some_and(|f| f.opts.use_remote_estimate);
                if remote_estimate {
                    self.fdw_param_clauses(l);
                }
                if let (Some(f), Some(p)) = (&fdw, &fdw_plain)
                    && params.is_empty()
                {
                    for jp in self.fdw_sorted_paths(l, &pr, width, f, &want, p) {
                        add_jpath(&mut rel.paths, jp, self.startup);
                    }
                }
                rel.param = self.param_paths(l, &r, width);
                if let Some(f) = fdw {
                    if remote_estimate {
                        rel.param.extend(self.fdw_param_paths(l, &r, width).into_iter().map(Rc::new));
                    }
                    self.fdw_rels.push((set, std::sync::Arc::new(f)));
                }
            }
        }
        // (A relation a PlaceHolderVar reading LATERAL values is evaluated at, or at a join
        // of: its lateral_relids parameterize every path of it, as create_lateral_join_info
        // makes them.)
        if self.has_lat(l) {
            let lat = self.lateral_closure(l);
            for p in rel.param.iter_mut() {
                Rc::make_mut(p).req |= lat;
            }
            for p in std::mem::take(&mut rel.paths) {
                let mut p = Rc::unwrap_or_clone(p);
                p.req |= lat;
                add_jpath(&mut rel.param, p, self.startup);
            }
        }
        self.push_rel(rel);
    }

    /// The orderings useful for a scan leaf's paths: the ORDER BY's keys it has a column
    /// for (a prefix), and the columns equated to another leaf's (merge-useful).
    fn leaf_want(&self, l: usize, r: &Rel) -> Want {
        let leaf = &self.leaves[l];
        let set = 1u32 << l;
        let merge_cols: Vec<usize> = (0..leaf.ncols)
            .filter(|k| {
                let g = leaf.off + k;
                self.ec_has_other(g, set)
            })
            .filter(|k| *k < r.table.columns.len())
            .collect();
        let merge: Vec<Expr> = merge_cols.iter().map(|&k| Expr::Col(k, r.table.columns[k].ty.clone())).collect();
        let merge_coll: Vec<Option<String>> =
            merge_cols.iter().map(|&k| self.ec_coll.get(self.ec[leaf.off + k]).cloned().flatten()).collect();
        let mut keys = Vec::new();
        for q in self.query_keys() {
            let col = (0..leaf.ncols.min(r.table.columns.len()))
                .find(|k| self.ec[leaf.off + k] == q.ec);
            match col {
                Some(k) => {
                    // (The ORDER BY's column's collation: its class's, the same.)
                    let expr = Expr::Col(k, r.table.columns[k].ty.clone());
                    keys.push(PathKey {
                        ident: super::derived_collation(&r.table, &expr),
                        expr,
                        desc: q.desc,
                        nulls_first: q.nulls_first,
                        cmp: 0,
                        coll: 0,
                        op: None,
                    })
                }
                None => break,
            }
        }
        Want {
            keys,
            limit: None,
            merge,
            merge_coll,
            group: false,
        }
    }

    /// Merge Append paths of an append relation leaf (generate_orderedappend_paths): its
    /// members merged in an order useful above, for the query's ORDER BY (a prefix of it
    /// over the leaf's columns) or a merge join (a column equated to another leaf's).
    fn merged_paths(&self, l: usize, width: u32) -> Vec<JP> {
        let leaf = &self.leaves[l];
        if leaf.lateral.is_some() || !matches!(leaf.plan, Plan::Append { .. } | Plan::SetOp { .. } | Plan::Project { .. }) {
            return Vec::new();
        }
        let set = 1u32 << l;
        let col_of = |ec: usize| (0..leaf.ncols).find(|k| self.ec[leaf.off + k] == ec);
        let mut cands: Vec<Vec<GKey>> = Vec::new();
        let mut q = Vec::new();
        for k in self.query_keys() {
            if col_of(k.ec).is_none() {
                break;
            }
            q.push(k);
        }
        if !q.is_empty() {
            cands.push(q);
        }
        for k in 0..leaf.ncols {
            let g = leaf.off + k;
            if self.ec_has_other(g, set) {
                let key = vec![GKey { ec: self.ec[g], desc: false, nulls_first: false, op: None }];
                if !cands.iter().any(|c| c[0].ec == key[0].ec) {
                    cands.push(key);
                }
            }
        }
        let needed: Vec<bool> = (0..leaf.ncols).map(|k| self.given_by(leaf.off + k, set)).collect();
        let mut out = Vec::new();
        for gk in cands {
            let keys: Vec<SortKey> = gk
                .iter()
                .filter_map(|k| {
                    let c = col_of(k.ec)?;
                    let col = Expr::Col(c, self.col_type(leaf.off + c));
                    // (In its class's collation: a COLLATE when the column's is another.)
                    let expr = match self.ec_coll.get(k.ec).cloned().flatten() {
                        Some(e) if e != crate::sql::binder::NO_COLLATION && self.col_coll.get(leaf.off + c).cloned().flatten().is_some_and(|o| o != e) => {
                            Expr::Collate(Box::new(col), e, -1)
                        }
                        _ => col,
                    };
                    Some(SortKey {
                        expr,
                        desc: k.desc,
                        nulls_first: k.nulls_first,
                        using: None,
                    })
                })
                .collect();
            for fast in [false, true] {
                if fast && !self.startup {
                    continue;
                }
                let Some((st, total, rows, disabled)) = self.pl.merged_cost(&leaf.plan, &keys, &needed, fast) else {
                    continue;
                };
                let _ = rows;
                out.push(JP {
                    node: JNode::Opaque {
                        leaf: l,
                        kind: InKind::NoMark,
                        params: Vec::new(),
                        merged: Some(Rc::new((keys.clone(), fast))),
                        sub: None,
                    },
                    rows: leaf.rows,
                    startup: st,
                    total,
                    width,
                    disabled,
                    keys: gk.clone(),
                    req: 0,
                    set,
                });
            }
        }
        out
    }

    /// The other final paths of a FROM subquery leaf (set_subquery_pathlist makes a
    /// Subquery Scan path of each, add_path keeps those with a useful order): its sorted
    /// grouping or DISTINCT beside the cheapest (hashed) one, over its cheapest input
    /// sorted or over each index path of its table in a grouping key's order
    /// (add_paths_to_grouping_rel, create_final_distinct_paths).
    fn subquery_alt_paths(&self, l: usize, width: u32) -> Vec<JP> {
        let leaf = &self.leaves[l];
        if leaf.lateral.is_some()
            || !matches!(&leaf.plan, Plan::Barrier { secure: false, alias, path: None, .. } if !alias.is_empty())
        {
            return Vec::new();
        }
        let set = 1u32 << l;
        let q = self.query_keys();
        if !(0..leaf.ncols).any(|k| self.ec_has_other(leaf.off + k, set) || q.iter().any(|x| x.ec == self.ec[leaf.off + k])) {
            return Vec::new();
        }
        // (The subquery's own plan offers paths besides its cheapest only through a grouping,
        // a DISTINCT or a relation's ordered alternatives, which its estimate shows as `alt`s:
        // without one there is nothing to add, and converting it again for its paths was a
        // quarter of a job-queue fetch's planning.)
        let own = leaf.has_alt || own_level_groups(&leaf.plan);
        let mut variants = if own { vec![leaf.plan.clone()] } else { Vec::new() };
        variants.extend(self.pl.grouping_variants(&leaf.plan));
        let mut out = Vec::new();
        for (vi, v) in variants.into_iter().enumerate() {
            let v = Arc::new(v);
            let paths = crate::sql::explain::subquery_paths(&v, self.pl.ctx);
            for (pi, p) in paths.iter().enumerate() {
                // (The leaf's own cheapest path is there already.)
                if (own && vi == 0 && pi == 0) || p.order.is_empty() {
                    continue;
                }
                let mut gk: Vec<GKey> = Vec::new();
                for &(c, desc, nulls_first) in &p.order {
                    let k = GKey { ec: self.order_ec(leaf.off + c), desc, nulls_first, op: None };
                    if !gk.iter().any(|x| x.ec == k.ec) {
                        gk.push(k);
                    }
                }
                let keys = self.useful_leaf_keys(l, gk);
                if keys.is_empty() {
                    continue;
                }
                // (The cheapest of the subquery's paths in this order, or the one cheapest
                // to start: which one EXPLAIN shows and the executor runs.)
                let covers = |o: &[(usize, bool, bool)]| o.len() >= p.order.len() && o[..p.order.len()] == p.order[..];
                let fast = paths
                    .iter()
                    .any(|x| covers(&x.order) && (x.disabled, x.total) < (p.disabled, p.total));
                let sort_keys: Vec<SortKey> = p
                    .order
                    .iter()
                    .map(|&(c, desc, nulls_first)| SortKey {
                        expr: Expr::Col(c, self.col_type(leaf.off + c)),
                        desc,
                        nulls_first,
                        using: None,
                    })
                    .collect();
                let Plan::Barrier { input, alias, cols, secure, sorted, rti, .. } = &*v else { continue };
                let plan = Plan::Barrier {
                    input: input.clone(),
                    alias: alias.clone(),
                    cols: cols.clone(),
                    secure: *secure,
                    sorted: *sorted,
                    path: Some(Arc::new(crate::sql::plan::SubPath { keys: sort_keys, fast })),
                    rti: *rti,
                    copies: Vec::new(),
                };
                out.push(JP {
                    node: JNode::Opaque {
                        leaf: l,
                        kind: leaf.kind,
                        params: Vec::new(),
                        merged: None,
                        sub: Some(Rc::new(plan)),
                    },
                    rows: leaf.rows,
                    startup: p.startup,
                    total: p.total,
                    width,
                    disabled: p.disabled as u32,
                    keys,
                    req: 0,
                    set,
                });
            }
        }
        out
    }

    /// estimate_num_groups over pathkeys of a relation `set` (their classes' first
    /// members there): one table's columns by its statistics; else the product of the
    /// columns' distinct counts, clamped to the rows; the default without statistics.
    fn key_groups(&self, keys: &[GKey], set: u32, rows: f64) -> f64 {
        let fallback = costs::clamp_rows(rows.min(costs::DEFAULT_NUM_DISTINCT));
        let mut cols: Vec<usize> = Vec::new();
        for k in keys {
            let Some(g) = (0..self.ec.len()).find(|&g| self.ec[g] == k.ec && (1u32 << self.leaf_of[g]) & set != 0) else {
                return fallback;
            };
            cols.push(g);
        }
        let l = self.leaf_of[cols[0]];
        if cols.iter().all(|&g| self.leaf_of[g] == l)
            && let Some((_, lr)) = &self.leaves[l].scan
        {
            let off = self.leaves[l].off;
            let exprs: Vec<Expr> = cols.iter().map(|&g| Expr::Col(g - off, DataType::Unknown)).collect();
            let refs: Vec<&Expr> = exprs.iter().collect();
            return self.pl.num_groups(lr, &refs, rows);
        }
        let mut prod = 1.0;
        for &g in &cols {
            let (var, distinct, _) = self.var_of(g);
            match distinct.or_else(|| var.map(|v| v.ndistinct(&self.pl.cat)).filter(|d| !d.1).map(|d| d.0)) {
                Some(d) => prod *= d,
                None => return fallback,
            }
        }
        costs::clamp_rows(prod.min(rows))
    }

    /// The nondeterministic collation an equivalence class's clauses compare under (None:
    /// a deterministic one).
    fn ec_nondet_collation(&self, ec: usize) -> Option<String> {
        self.clauses.iter().filter(|c| self.clause_ec(c) == Some(ec)).find_map(|c| match &c.expr {
            Expr::Call(d, ..) => d.coll.as_ref().filter(|k| !k.deterministic).map(|k| k.name.clone()),
            _ => None,
        })
    }

    /// A class a `name = text` merge clause has a side in: its collation is the
    /// comparison's, the name side's C (a non-default implicit collation beats the
    /// default), so its order is C's. (An outer join's clause too: each side's class is
    /// made with the clause's collation, initialize_mergeclause_eclasses.)
    fn ec_name_text(&self, ec: usize) -> bool {
        self.clauses.iter().any(|c| {
            c.name_text
                && c.eq.as_ref().is_some_and(|(a, b, _, _)| {
                    [a, b].iter().any(|x| key_col(x).is_some_and(|g| self.ec[g] == ec))
                })
        })
    }

    /// Whether column `g` sorts under C by itself: a `name`, or a text column declared
    /// COLLATE "C".
    fn c_ordered(&self, g: usize) -> bool {
        if self.col_type(g).without_typmod() == DataType::Name {
            return true;
        }
        let l = self.leaf_of[g];
        let leaf = &self.leaves[l];
        leaf.cols
            .get(g - leaf.off)
            .and_then(|c| c.1.as_ref())
            .filter(|v| v.expr.is_none())
            .and_then(|v| v.table.columns.get(v.col).and_then(|c| c.collation.clone()))
            .is_some_and(|n| n == "C")
    }

    /// The class column `g`'s own order stands for (a pathkey's EC with its collation): its
    /// class, unless that is a `name = text` class whose C order isn't the column's (its
    /// index or ORDER BY sorts under its own collation: an EC of its own).
    fn order_ec(&self, g: usize) -> usize {
        self.ec_under(g, self.col_coll.get(g).and_then(Option::as_deref))
    }

    /// Column `g`'s class for an order by its values as they are (a sort key without an operator): a class of its own where the
    /// class is compared under a collation of another order, whatever is known of the column's.
    fn value_ec(&self, g: usize) -> usize {
        match self.class_by_value(self.ec[g]) {
            true => self.order_ec(g),
            false => self.ec.len() + g,
        }
    }

    /// Whether class `ec`'s clauses compare strings by their bytes (or none).
    fn class_by_value(&self, ec: usize) -> bool {
        self.ec_coll.get(ec).and_then(Option::as_deref).is_none_or(|c| {
            c == "C" || crate::types::collation::by_name(&self.pl.cat, c).is_some_and(|c| c.order_oid().is_none())
        })
    }

    /// Column `g`'s class for an order under collation `coll` (by name; None: not known): a
    /// class of its own when its class is equated under another collation (an order of
    /// `t` isn't one of `t COLLATE "C"`'s class, and the other way round).
    fn ec_under(&self, g: usize, coll: Option<&str>) -> usize {
        let ec = self.ec[g];
        if self.ec_name_text(ec) && !self.c_ordered(g) {
            return self.ec.len() + g;
        }
        // (A class an expression made, `n + 0 = m`, is past the columns'.)
        let same = match (self.ec_coll.get(ec).and_then(Option::as_deref), coll) {
            (Some(c), Some(o)) => c == o,
            (Some(_), None) => self.class_by_value(ec),
            (None, _) => true,
        };
        if same { ec } else { self.ec.len() + g }
    }

    /// A column's equivalence class has a member in another leaf than `set`'s.
    fn ec_has_other(&self, g: usize, set: u32) -> bool {
        let e = self.ec[g];
        (0..self.ec.len()).any(|h| h != g && self.ec[h] == e && (1u32 << self.leaf_of[h]) & set == 0)
            // (An outer join's own clause: its sides are classes of their own.)
            || self.clauses.iter().any(|c| {
                c.mergeable
                    && c.eq.as_ref().is_some_and(|(a, b, al, bl)| {
                        (key_col(a).is_some_and(|x| self.ec[x] == e) && bl & set == 0)
                            || (key_col(b).is_some_and(|y| self.ec[y] == e) && al & set == 0)
                    })
            })
    }

    /// Path keys over leaf `l`'s table row as group keys.
    fn gkeys(&self, l: usize, keys: &[PathKey]) -> Vec<GKey> {
        let off = self.leaves[l].off;
        let mut out = Vec::new();
        for k in keys {
            // (A made operator family's order is none the group's keys stand for.)
            if k.cmp != 0 {
                break;
            }
            match &k.expr {
                Expr::Col(c, _) => out.push(GKey {
                    ec: match k.ident.as_deref() {
                        Some(i) => self.ec_under(off + c, Some(i)),
                        None => self.order_ec(off + c),
                    },
                    desc: k.desc,
                    nulls_first: k.nulls_first,
                    op: k.op,
                }),
                _ => break,
            }
        }
        out
    }

    /// get_baserel_parampathinfo: the join clauses movable into leaf `l` given the outer
    /// leaves `req` that a path of it with that parameterization checks (past the `nrq`
    /// restriction clauses of `prel`, after those `enforced` already), the values they read
    /// of the outer leaves parameters (`params`).
    fn movable_into(&self, l: usize, req: u32, nrq: usize, prel: &mut Rel, params: &mut Vec<Expr>, enforced: &mut Vec<usize>) {
        let leaf = &self.leaves[l];
        let set = 1u32 << l;
        // get_baserel_parampathinfo: the other join clauses movable into the leaf with
        // these outer leaves are the path's too (its filter), their values of the
        // outer leaves parameters.
        // (An equality of an equivalence class no clause enforced so far has too:
        // generate_join_implied_equalities' one clause per class.)
        let mut ecs: Vec<usize> = enforced
            .iter()
            .filter_map(|&ci| self.clause_ec(&self.clauses[ci]))
            .collect();
        for (ci, c) in self.clauses.iter().enumerate() {
            let ec_taken = c.eq.is_some() && self.clause_ec(c).is_some_and(|e| ecs.contains(&e));
            if enforced.contains(&ci)
                || ec_taken
                || c.leaves & set == 0
                || c.leaves == set
                || c.leaves & !(set | req) != 0
                || c.expr.is_volatile()
                || !self.movable_to(ci, l)
            {
                continue;
            }
            // (A PlaceHolderVar the outer side doesn't compute: evaluated in the scan.)
            let cexpr = self.inline_phvs_by(&c.expr, &|p| p.eval_at & !req == 0);
            let mut plain = true;
            cexpr.walk(&mut |e| {
                if matches!(e, Expr::Outer(..) | Expr::Subquery(_) | Expr::Param(..)) {
                    plain = false;
                }
            });
            if !plain {
                continue;
            }
            let Ok(q) = cexpr.transform(&mut |e| {
                Ok(match e {
                    Expr::Col(g, t) if self.leaf_of.get(g) == Some(&l) => Expr::Col(g - leaf.off, t),
                    Expr::Col(g, t) => {
                        let x = Expr::Col(g, t.clone());
                        let k = match params.iter().position(|p| p.same_as(&x)) {
                            Some(k) => k,
                            None => {
                                params.push(x);
                                params.len() - 1
                            }
                        };
                        Expr::Outer(1, k, t)
                    }
                    e => e,
                })
            }) else {
                continue;
            };
            if let Some(e) = self.clause_ec(c) {
                ecs.push(e);
            }
            prel.quals.push(q);
            enforced.push(ci);
        }
        // ppi_clauses' order: the movable join clauses, then the equivalence classes'
        // (in the order the classes formed): the parameters (a Memoize's cache keys)
        // in the order the clauses read them.
        {
                let mut order: Vec<usize> = (0..enforced.len()).collect();
            order.sort_by_key(|&i| {
                let c = &self.clauses[enforced[i]];
                (c.eq.is_some(), self.clause_ec(c).unwrap_or(usize::MAX), enforced[i])
            });
            let tail: Vec<Expr> = prel.quals.drain(nrq..).collect();
            let mut quals: Vec<Expr> = order.iter().map(|&i| tail[i].clone()).collect();
            *enforced = order.iter().map(|&i| enforced[i]).collect();
            let mut renum: Vec<usize> = Vec::new();
            for q in &quals {
                q.walk(&mut |x| {
                    if let Expr::Outer(1, k, _) = x
                        && !renum.contains(k)
                    {
                        renum.push(*k);
                    }
                });
            }
            for k in 0..params.len() {
                if !renum.contains(&k) {
                    renum.push(k);
                }
            }
            for q in &mut quals {
                *q = std::mem::replace(q, Expr::Const(Value::Null, DataType::Unknown))
                    .transform(&mut |x| {
                        Ok(match x {
                            Expr::Outer(1, k, t) => {
                                Expr::Outer(1, renum.iter().position(|&j| j == k).unwrap(), t)
                            }
                            x => x,
                        })
                    })
                    .unwrap();
            }
            *params = renum.iter().map(|&k| params[k].clone()).collect();
            prel.quals.extend(quals);
        }
    }

    /// A relation with lateral_relids (`has_lat`): its paths parameterized by just them
    /// (set_plain_rel_pathlist's required_outer) over the relation with the join clauses
    /// movable into it given them (get_baserel_parampathinfo). None when there are none.
    fn lateral_param_rel(&self, l: usize, r: &Rc<Rel>, req: u32) -> Option<(Rel, Vec<Expr>, Vec<usize>)> {
        let mut prel = r.shallow_param()?;
        let mut params = Vec::new();
        let mut enforced = Vec::new();
        self.movable_into(l, req, r.quals.len(), &mut prel, &mut params, &mut enforced);
        // (No parameters: no loop passes it a row, which the clauses here are written for, one row further
        // in, nor would the scan check them: the joins do.)
        if enforced.is_empty() || params.is_empty() {
            return None;
        }
        prel.loop_count = self.loop_count(l, req);
        prel.rows = costs::clamp_rows(prel.size.tuples * self.pl.sel(&prel, &prel.quals));
        prel.params = Arc::new(params.clone());
        (prel.qual_startup, prel.qual_cost) = self.pl.rel_quals_cost(&prel, &prel.quals);
        Some((prel, params, enforced))
    }

    /// Parameterized index paths of a scan leaf: for each other leaf (set) with join
    /// clauses an index can use, the cheapest path using them (get_join_index_paths).
    fn param_paths(&self, l: usize, r: &Rc<Rel>, width: u32) -> Vec<Rc<JP>> {
        let leaf = &self.leaves[l];
        let set = 1u32 << l;
        // (local column or index expression, the outer expression over the group row,
        // its leaves, the `=`).
        let mut cands: Vec<(Expr, Expr, u32, usize)> = Vec::new();
        let leaves_of = |e: &Expr| -> u32 { self.leaves_of(e) };
        for (ci, c) in self.clauses.iter().enumerate() {
            if !self.movable_to(ci, l) {
                continue;
            }
            // An equality, or (as match_clause_to_indexcol takes them too) a btree
            // comparison of this leaf's column with the other leaves' values.
            let c_is_cmp = c.eq.is_none();
            let sides = match (&c.eq, &c.expr) {
                (Some((a, b, al, bl)), _) => vec![(a.clone(), b.clone(), *al, *bl)],
                (None, Expr::Call(def, args, _))
                    if args.len() == 2 && matches!(def.name, "<" | "<=" | ">" | ">=") =>
                {
                    let (la, lb) = (leaves_of(&args[0]), leaves_of(&args[1]));
                    // (A SubPlan in it is no volatile function: contain_volatile_functions
                    // looks at its arguments, not its plan.)
                    if la == 0 || lb == 0 || crate::sql::explain::expr_volatile_deep(&c.expr) {
                        continue;
                    }
                    vec![(args[0].clone(), args[1].clone(), la, lb)]
                }
                _ => continue,
            };
            for (a, b, al, bl) in sides {
                for (mine, other, ml, ol) in [(&a, &b, al, bl), (&b, &a, bl, al)] {
                    if ml != set || ol & set != 0 {
                        continue;
                    }
                    // (`text = name` compares under C: an index of a text column of
                    // another collation doesn't match it, IndexCollMatchesExprColl.)
                    if crate::sql::binder::optimize::name_text_pair(&mine.ty(), &other.ty())
                        && mine.ty().without_typmod() != DataType::Name
                        && key_col(mine).is_none_or(|g| {
                            g < leaf.off
                                || r.table.columns.get(g - leaf.off).is_none_or(|col| col.collation.as_deref() != Some("C"))
                        })
                    {
                        continue;
                    }
                    let local = match key_col(mine) {
                        // The row's ctid: a TID scan's condition (TidQualFromRestrictInfo
                        // with a parameter).
                        Some(g)
                            if g >= leaf.off + r.table.columns.len()
                                && g < leaf.off + leaf.ncols
                                && mine.ty() == DataType::Tid
                                && other.ty() == DataType::Tid =>
                        {
                            Expr::Col(g - leaf.off, DataType::Tid)
                        }
                        Some(g) => {
                            if g < leaf.off || g >= leaf.off + r.table.columns.len() {
                                continue;
                            }
                            // (match_join_clauses_to_index: a comparison other than an
                            // equality (no equivalence class's) parameterizes the scan only
                            // over a column some index has as a key.)
                            let c = g - leaf.off;
                            if c_is_cmp
                                && !r.indexes.iter().any(|ii| ii.keys.iter().any(|k| matches!(k, Expr::Col(j, _) if *j == c)))
                            {
                                continue;
                            }
                            Expr::Col(c, r.table.columns[c].ty.clone())
                        }
                        // An expression of this leaf's columns an index has as a key.
                        None => {
                            let cols = mine.columns();
                            if cols.is_empty()
                                || cols.iter().any(|&g| g < leaf.off || g >= leaf.off + r.table.columns.len())
                                || mine.is_volatile()
                            {
                                continue;
                            }
                            let local = mine.clone().shift_cols(-(leaf.off as isize));
                            if !r.indexes.iter().any(|ii| ii.keys.iter().any(|k| k.same_as(&local))) {
                                continue;
                            }
                            local
                        }
                    };
                    cands.push((local, other.clone(), ol, ci));
                }
            }
        }
        let tid_cand = cands.iter().any(|c| matches!(c.0, Expr::Col(_, DataType::Tid)) && c.0.columns()[0] >= r.table.columns.len());
        if cands.is_empty() || (r.indexes.is_empty() && !tid_cand) {
            // (Its OR join clauses may still parameterize an index scan or a BitmapOr.)
            return if r.indexes.is_empty() { Vec::new() } else { self.or_param_paths(l, r, width, set) };
        }
        // consider_index_join_outer_rels: each clause's set of outer leaves, and its union
        // with each set tried before (but not with one using its equivalence class
        // already), up to ten sets a clause.
        // (Per index, of the clauses on its keys: consider_index_join_clauses; a TID scan's
        // own.)
        let outer_sets = |cs: &[&(Expr, Expr, u32, usize)]| -> Vec<u32> {
            let mut reqs: Vec<u32> = Vec::new();
            let limit = 10 * cs.len();
            for c in cs {
                if reqs.contains(&c.2) {
                    continue;
                }
                let ec = self.clause_ec(&self.clauses[c.3]);
                for pos in 0..reqs.len() {
                    let o = reqs[pos];
                    if c.2 & !o == 0 || o & !c.2 == 0 {
                        continue;
                    }
                    if ec.is_some()
                        && cs.iter().any(|d| d.2 & !o == 0 && self.clause_ec(&self.clauses[d.3]) == ec)
                    {
                        continue;
                    }
                    if reqs.len() >= limit {
                        break;
                    }
                    if !reqs.contains(&(c.2 | o)) {
                        reqs.push(c.2 | o);
                    }
                }
                if !reqs.contains(&c.2) {
                    reqs.push(c.2);
                }
            }
            reqs
        };
        let on_key = |ii: &crate::sql::paths::IndexInfo, local: &Expr| {
            ii.keys.iter().any(|k| match (k, local) {
                (Expr::Col(a, _), Expr::Col(b, _)) => a == b,
                (k, l) => k.same_as(l),
            })
        };
        let index_reqs: Vec<Vec<u32>> = r
            .indexes
            .iter()
            .map(|ii| {
                let cs: Vec<&(Expr, Expr, u32, usize)> = cands.iter().filter(|c| on_key(ii, &c.0)).collect();
                outer_sets(&cs)
            })
            .collect();
        let tid_reqs: Vec<u32> = {
            let cs: Vec<&(Expr, Expr, u32, usize)> = cands
                .iter()
                .filter(|c| matches!(c.0, Expr::Col(j, DataType::Tid) if j >= r.table.columns.len()))
                .collect();
            outer_sets(&cs)
        };
        let mut reqs: Vec<u32> = Vec::new();
        for q in index_reqs.iter().flatten().chain(tid_reqs.iter()) {
            if !reqs.contains(q) {
                reqs.push(*q);
            }
        }
        let mut out: Vec<Rc<JP>> = Vec::new();
        let members = self.ec_members();
        // (A relation with lateral_relids: every path of it parameterized by them too, its
        // ParamPathInfo's clauses the join clauses movable into it given them all.)
        let lat = if self.has_lat(l) { self.lateral_closure(l) } else { 0 };
        for req0 in reqs {
            let req = req0 | lat;
            let used: Vec<&(Expr, Expr, u32, usize)> =
                cands.iter().filter(|c| c.2 & !req0 == 0).collect();
            // generate_join_implied_equalities: one clause per equivalence class, between its
            // first members on either side (the one the join's restriction list takes), when
            // that is a candidate here.
            let pick = |e: usize| -> Option<usize> {
                let first = |s: u32| self.first_member(&members, e, s);
                let (x, y) = (first(req)?, first(set)?);
                used.iter().map(|c| c.3).find(|&j| self.equates(&self.clauses[j], x, y))
            };
            let used: Vec<&(Expr, Expr, u32, usize)> = used
                .iter()
                .copied()
                .filter(|c| match self.clause_ec(&self.clauses[c.3]) {
                    Some(e) => pick(e).is_none_or(|j| j == c.3),
                    None => true,
                })
                .collect();
            // The clauses with the outer value as a parameter.
            let Some(mut prel) = r.shallow_param() else {
                continue;
            };
            let mut params = Vec::new();
            let mut enforced = Vec::new();
            for (k, (col, other, _, ci)) in used.iter().enumerate() {
                let Expr::Call(def, args, ty) = &self.clauses[*ci].expr else {
                    continue;
                };
                // (A PlaceHolderVar relabeled to the operator's type: the relabeling stays
                // in the scan's clause, the parameter is the PlaceHolderVar's value.)
                let (param, other) = match other {
                    Expr::Relabel(x, t) if key_col(x).is_some_and(|g| self.phv(g).is_some()) => {
                        (Expr::Relabel(Box::new(Expr::Outer(1, k, x.ty())), t.clone()), &**x)
                    }
                    o => (Expr::Outer(1, k, o.ty()), o),
                };
                let mine_first = args[0].clone().shift_cols(-(leaf.off as isize)).same_as(col)
                    || key_col(&args[0]).is_some_and(|g| matches!(col, Expr::Col(c, _) if g == leaf.off + c));
                let colx = col.clone();
                // (A clause of an equivalence class is generated outer member first
                // (generate_join_implied_equalities), unless the column is an index's key:
                // then index matching made it first, the column first
                // (generate_implied_equalities_for_column).)
                let index_key = r.indexes.iter().any(|ii| {
                    ii.keys.iter().any(|k| {
                        matches!((k, col), (Expr::Col(a, _), Expr::Col(b, _)) if a == b)
                            // (An expression member an index has as a key.)
                            || (!matches!(col, Expr::Col(..)) && k.same_as(col))
                    })
                });
                let symmetric = self.clause_ec(&self.clauses[*ci]).is_some()
                    && args.len() == 2
                    && args[0].ty() == args[1].ty()
                    && def.name == "=";
                // (A written clause between exactly these members is reused as written:
                // ec_search_clause_for_ems.)
                // (A semi join's clause isn't one of its classes' sources: derived afresh.)
                let semi = self.kind == JoinKind::Semi
                    || self.clauses[*ci].sj.is_some_and(|i| self.sjs[i].kind == JoinKind::Semi);
                // create_tidscan_paths also generates equalities for
                // its own column, with ctid on the left.
                let mine_first = if symmetric && (self.clauses[*ci].derived || semi) {
                    index_key || is_ctid(r, col)
                } else {
                    mine_first
                };
                let q = if mine_first {
                    Expr::Call(def.clone(), vec![colx, param], ty.clone())
                } else {
                    Expr::Call(def.clone(), vec![param, colx], ty.clone())
                };
                prel.quals.push(q);
                params.push(other.clone());
                enforced.push(*ci);
            }
            self.movable_into(l, req, r.quals.len(), &mut prel, &mut params, &mut enforced);
            let nrq = r.quals.len();
            prel.loop_count = self.loop_count(l, req);
            prel.rows = costs::clamp_rows(prel.size.tuples * self.pl.sel(&prel, &prel.quals));
            prel.params = Arc::new(params.clone());
            (prel.qual_startup, prel.qual_cost) = self.pl.rel_quals_cost(&prel, &prel.quals);
            let prel = Rc::new(prel);
            let mut best: Vec<Rc<JP>> = Vec::new();
            for (ix, ii) in prel.indexes.iter().enumerate() {
                // (An index's paths are of its own clauses' outer relations.)
                if index_reqs.get(ix).is_some_and(|rs| !rs.contains(&req0)) {
                    continue;
                }
                if !ii.pred.is_empty() && !implied_by(&ii.pred, &prel.quals) {
                    continue;
                }
                let cs = join_clauses_first(match_quals(ii, &prel, None, prel.booleq.as_ref(), self.pl), nrq);
                if !cs.iter().any(|c| c.qual >= nrq) {
                    continue;
                }
                let only = self.pl.g.indexonlyscan && self.pl.index_only(&prel, ii);
                let ip = self.pl.index_path(&prel, ix, cs, Vec::new(), false, only);
                let p = Path {
                    startup: ip.startup,
                    total: ip.total,
                    rows: prel.rows,
                    keys: Vec::new(),
                    disabled: ip.disabled,
                    kind: PathKind::Index(ip),
                };
                let jp = JP {
                    rows: prel.rows,
                    startup: p.startup,
                    total: p.total,
                    width,
                    disabled: p.disabled,
                    keys: Vec::new(),
                    req,
                    set,
                    node: JNode::Scan {
                        leaf: l,
                        path: p,
                        params: params.clone(),
                        enforced: enforced.clone(),
                        rel: prel.clone(),
                    },
                };
                add_jpath(&mut best, jp, false);
            }
            // create_index_paths' bitjoinpaths: the best AND of the bitmap index paths
            // with this parameterization and the restriction ones, under a bitmap heap
            // scan (when it uses a parameterized clause).
            let mut bits: Vec<BPath> = Vec::new();
            let own = r.own_param();
            let own: &Rel = own.as_ref().unwrap_or(r);
            for (ix, ii) in prel.indexes.iter().enumerate() {
                if !ii.pred.is_empty() && !implied_by(&ii.pred, &prel.quals) {
                    continue;
                }
                let cs = join_clauses_first(match_quals(ii, &prel, None, prel.booleq.as_ref(), self.pl), nrq);
                if cs.iter().any(|c| c.qual >= nrq) {
                    let ip = self.pl.index_path(&prel, ix, cs, Vec::new(), false, false);
                    if ip.index_sel < 1.0 {
                        bits.push(BPath::Index(ip));
                    }
                }
                // (The index on the restriction clauses alone.)
                let cs = match_quals(ii, own, None, own.booleq.as_ref(), self.pl);
                if !cs.is_empty() {
                    let ip = self.pl.index_path(own, ix, cs, Vec::new(), false, false);
                    if ip.index_sel < 1.0 {
                        bits.push(BPath::Index(ip));
                    }
                }
            }
            bits.extend(self.pl.bitmap_or_paths(own, &own.quals, &[]));
            if bits.iter().any(|b| b.uses_from(nrq)) {
                let b = self.pl.choose_bitmap_and(&prel, bits);
                if b.uses_from(nrq) {
                    let (st, tot, _, _) = self.pl.bitmap_heap(&prel, &b);
                    let p = Path {
                        kind: PathKind::Bitmap(b),
                        startup: st,
                        total: tot,
                        rows: prel.rows,
                        keys: Vec::new(),
                        disabled: (!self.pl.g.bitmapscan) as u32,
                    };
                    add_jpath(
                        &mut best,
                        JP {
                            rows: prel.rows,
                            startup: p.startup,
                            total: p.total,
                            width,
                            disabled: p.disabled,
                            keys: Vec::new(),
                            req,
                            set,
                            node: JNode::Scan {
                                leaf: l,
                                path: p,
                                params: params.clone(),
                                enforced: enforced.clone(),
                                rel: prel.clone(),
                            },
                        },
                        false,
                    );
                }
            }
            // create_tidscan_paths' parameterized ones: `ctid = outer value`.
            if tid_cand
                && let Some((quals, removed)) = tid_quals(&prel, &self.pl.cat)
                && quals.iter().any(|q| q.has_outer_refs())
            {
                let (st, tot) = self.pl.tid_cost(&prel, &quals);
                let rows = (quals.len() as f64).max(1.0);
                let p = Path {
                    kind: PathKind::Tid(quals, removed),
                    startup: st,
                    total: tot,
                    rows,
                    keys: Vec::new(),
                    disabled: (!self.pl.g.tidscan) as u32,
                };
                add_jpath(
                    &mut best,
                    JP {
                        rows,
                        startup: p.startup,
                        total: p.total,
                        width,
                        disabled: p.disabled,
                        keys: Vec::new(),
                        req,
                        set,
                        node: JNode::Scan {
                            leaf: l,
                            path: p,
                            params: params.clone(),
                            enforced: enforced.clone(),
                            rel: prel.clone(),
                        },
                    },
                    false,
                );
            }
            if let Some(b) = cheapest_param(&best) {
                out.push(b.clone());
            }
        }
        out.extend(self.or_param_paths(l, r, width, set));
        out
    }

    /// generate_bitmap_or_paths over the join OR clauses movable to leaf `l`: a bitmap
    /// heap scan parameterized by the other leaves the clause reads, its arms' index
    /// conditions taking their values from them. A join clause `col op ANY (<other
    /// leaves' array>)` likewise (match_clause_to_indexcol's ScalarArrayOpExpr with an
    /// outer array: an index or bitmap scan parameterized by them).
    fn or_param_paths(&self, l: usize, r: &Rc<Rel>, width: u32, set: u32) -> Vec<Rc<JP>> {
        let leaf = &self.leaves[l];
        let mut out: Vec<Rc<JP>> = Vec::new();
        for (ci, c) in self.clauses.iter().enumerate() {
            let saop = matches!(&c.expr, Expr::ArrayOp { left, right, all: false, .. }
                if self.leaves_of(left) == set && self.leaves_of(right) & set == 0);
            if !(matches!(c.expr, Expr::Or(_)) || saop)
                || c.leaves & set == 0
                || c.leaves == set
                || c.expr.is_volatile()
                || !self.movable_to(ci, l)
                || c.expr.columns().iter().any(|&g| self.phv(g).is_some())
            {
                continue;
            }
            let mut plain = true;
            c.expr.walk(&mut |e| {
                if matches!(e, Expr::Outer(..) | Expr::Subquery(_) | Expr::Param(..)) {
                    plain = false;
                }
            });
            if !plain {
                continue;
            }
            // The leaf's columns as its own, the others' as parameters.
            let mut params: Vec<Expr> = Vec::new();
            let Ok(q) = c.expr.clone().transform(&mut |e| {
                Ok(match e {
                    Expr::Col(g, t) if self.leaf_of.get(g) == Some(&l) => {
                        Expr::Col(g - leaf.off, t)
                    }
                    Expr::Col(g, t) => {
                        let x = Expr::Col(g, t.clone());
                        let k = match params.iter().position(|p| p.same_as(&x)) {
                            Some(k) => k,
                            None => {
                                params.push(x);
                                params.len() - 1
                            }
                        };
                        Expr::Outer(1, k, t)
                    }
                    e => e,
                })
            }) else {
                continue;
            };
            let req = c.leaves & !set;
            let nrq = r.quals.len();
            let Some(mut prel) = r.shallow_param() else {
                continue;
            };
            prel.quals.push(q.clone());
            // get_baserel_parampathinfo: the other join clauses movable into the leaf with
            // these outer leaves (one per equivalence class) are the path's filter too.
            let mut enforced = vec![ci];
            let mut ecs: Vec<usize> = Vec::new();
            for (cj, d) in self.clauses.iter().enumerate() {
                if cj == ci
                    || d.leaves & set == 0
                    || d.leaves == set
                    || d.leaves & !(set | req) != 0
                    || d.expr.is_volatile()
                    || !self.movable_to(cj, l)
                    || d.expr.columns().iter().any(|&g| self.phv(g).is_some())
                {
                    continue;
                }
                if let Some(e) = self.clause_ec(d) {
                    if ecs.contains(&e) {
                        continue;
                    }
                    ecs.push(e);
                }
                let mut plain = true;
                d.expr.walk(&mut |e| {
                    if matches!(e, Expr::Outer(..) | Expr::Subquery(_) | Expr::Param(..)) {
                        plain = false;
                    }
                });
                if !plain {
                    continue;
                }
                let Ok(dq) = d.expr.clone().transform(&mut |e| {
                    Ok(match e {
                        Expr::Col(g, t) if self.leaf_of.get(g) == Some(&l) => Expr::Col(g - leaf.off, t),
                        Expr::Col(g, t) => {
                            let x = Expr::Col(g, t.clone());
                            let k = match params.iter().position(|p| p.same_as(&x)) {
                                Some(k) => k,
                                None => {
                                    params.push(x);
                                    params.len() - 1
                                }
                            };
                            Expr::Outer(1, k, t)
                        }
                        e => e,
                    })
                }) else {
                    continue;
                };
                prel.quals.push(dq);
                enforced.push(cj);
            }
            prel.loop_count = self.loop_count(l, req);
            prel.rows = costs::clamp_rows(prel.size.tuples * self.pl.sel(&prel, &prel.quals));
            prel.params = Arc::new(params.clone());
            (prel.qual_startup, prel.qual_cost) = self.pl.rel_quals_cost(&prel, &prel.quals);
            let prel = Rc::new(prel);
            let mk = |path: Path| JP {
                rows: prel.rows,
                startup: path.startup,
                total: path.total,
                width,
                disabled: path.disabled,
                keys: Vec::new(),
                req,
                set,
                node: JNode::Scan {
                    leaf: l,
                    path,
                    params: params.clone(),
                    enforced: enforced.clone(),
                    rel: prel.clone(),
                },
            };
            let mut best: Vec<Rc<JP>> = Vec::new();
            // The OR as one index condition (match_orclause_to_indexcol), else arm by arm
            // under a BitmapOr.
            let mut bits = Vec::new();
            for (ix, ii) in prel.indexes.iter().enumerate() {
                if !ii.pred.is_empty() && !implied_by(&ii.pred, &prel.quals) {
                    continue;
                }
                let cs = join_clauses_first(match_quals(ii, &prel, None, prel.booleq.as_ref(), self.pl), nrq);
                if !cs.iter().any(|c| c.qual >= nrq) {
                    continue;
                }
                let only = self.pl.g.indexonlyscan && self.pl.index_only(&prel, ii);
                let ip = self.pl.index_path(&prel, ix, cs.clone(), Vec::new(), false, only);
                add_jpath(
                    &mut best,
                    mk(Path {
                        startup: ip.startup,
                        total: ip.total,
                        rows: prel.rows,
                        keys: Vec::new(),
                        disabled: ip.disabled,
                        kind: PathKind::Index(ip),
                    }),
                    false,
                );
                let ip = self.pl.index_path(&prel, ix, cs, Vec::new(), false, false);
                if ip.index_sel < 1.0 {
                    bits.push(BPath::Index(ip));
                }
            }
            let own = r.own_param();
            let own: &Rel = own.as_ref().unwrap_or(r);
            if bits.is_empty() {
                bits = self.pl.bitmap_or_paths(&prel, std::slice::from_ref(&q), &own.quals);
            }
            if !bits.iter().any(|b| b.uses_from(nrq)) {
                if let Some(b) = cheapest_param(&best) {
                    out.push(b.clone());
                }
                continue;
            }
            for (ix, ii) in own.indexes.iter().enumerate() {
                if !ii.pred.is_empty() && !implied_by(&ii.pred, &own.quals) {
                    continue;
                }
                let cs = match_quals(ii, own, None, own.booleq.as_ref(), self.pl);
                if !cs.is_empty() {
                    let ip = self.pl.index_path(own, ix, cs, Vec::new(), false, false);
                    if ip.index_sel < 1.0 {
                        bits.push(BPath::Index(ip));
                    }
                }
            }
            let b = self.pl.choose_bitmap_and(&prel, bits);
            if b.uses_from(nrq) {
                let (st, tot, _, _) = self.pl.bitmap_heap(&prel, &b);
                add_jpath(
                    &mut best,
                    mk(Path {
                        kind: PathKind::Bitmap(b),
                        startup: st,
                        total: tot,
                        rows: prel.rows,
                        keys: Vec::new(),
                        disabled: (!self.pl.g.bitmapscan) as u32,
                    }),
                    false,
                );
            }
            let Some(jp) = cheapest_param(&best).cloned() else {
                continue;
            };
            // (One path per parameterization: the cheapest.)
            match out.iter().position(|o| o.req == req) {
                Some(i) if jp.total < out[i].total => out[i] = jp,
                Some(_) => {}
                None => out.push(jp),
            }
        }
        out
    }
}

impl Search<'_, '_, '_> {
    /// The join clauses `col = <other leaves>` a leaf's column could be an index condition
    /// of: (leaf column, the outer expression, its leaves, the clause).
    /// The join clauses `mine = other` that could parameterize leaf `l`: `mine` over the
    /// leaf's own columns (leaf-local; a column, or an expression of them an index may
    /// have), `other` over the group row, the leaves it reads, the clause.
    fn param_cands(&self, l: usize, ncols: usize) -> Vec<(Expr, Expr, u32, usize)> {
        let leaf = &self.leaves[l];
        let set = 1u32 << l;
        let mut cands = Vec::new();
        for (ci, c) in self.clauses.iter().enumerate() {
            if !self.movable_to(ci, l) {
                continue;
            }
            // (An equality, or a btree comparison of the leaf's column with the other
            // leaves' values, as match_clause_to_indexcol takes it.)
            let (a, b, al, bl) = match (&c.eq, &c.expr) {
                (Some((a, b, al, bl)), _) => (a.clone(), b.clone(), *al, *bl),
                (None, Expr::Call(def, args, _))
                    if args.len() == 2
                        && matches!(def.name, "<" | "<=" | ">" | ">=")
                        && !crate::sql::explain::expr_volatile_deep(&c.expr) =>
                {
                    let (la, lb) = (self.leaves_of(&args[0]), self.leaves_of(&args[1]));
                    if la == 0 || lb == 0 {
                        continue;
                    }
                    (args[0].clone(), args[1].clone(), la, lb)
                }
                _ => continue,
            };
            for (mine, other, ml, ol) in [(&a, &b, &al, &bl), (&b, &a, &bl, &al)] {
                if *ml != set || *ol & set != 0 {
                    continue;
                }
                let local = match key_col(mine) {
                    Some(g) if g >= leaf.off && g < leaf.off + ncols => {
                        Expr::Col(g - leaf.off, key_operand(mine).ty())
                    }
                    Some(_) => continue,
                    None => {
                        let cols = mine.columns();
                        if cols.is_empty()
                            || mine.is_volatile()
                            || cols.iter().any(|&g| g < leaf.off || g >= leaf.off + ncols)
                        {
                            continue;
                        }
                        // (Its values of the queries around: past the row of the loop that will
                        // pass the other side.)
                        super::deepen::expr(mine.clone().shift_cols(-(leaf.off as isize)))
                    }
                };
                cands.push((local, other.clone(), *ol, ci));
            }
        }
        cands
    }

    /// A leaf's rows as an outer relation of a parameterized path: in a partitionwise
    /// child join, its parent relation's.
    fn leaf_loop_rows(&self, j: usize) -> f64 {
        match self.loop_rows.get(j) {
            Some(&r) if self.loop_rows.len() == self.leaves.len() => r,
            _ => self.leaves[j].rows,
        }
    }

    /// The fewest rows of the leaves in `req` (get_loop_count) a scan of leaf `l`
    /// parameterized by them runs for.
    fn loop_count(&self, l: usize, req: u32) -> f64 {
        // (A partitionwise child join's leaves are child relations: their relids are in no
        // SpecialJoinInfo's syn_lefthand, which has their parents', so
        // adjust_rowcount_for_semijoins leaves the parent's rows as they are.)
        let child = self.loop_rows.len() == self.leaves.len();
        self.loop_count_as(l, req, child)
    }

    /// `loop_count`, for a child relation's scan (an appendrel member's) when `child`:
    /// no semi join adjustment (adjust_rowcount_for_semijoins matches the scanned relid
    /// against the semi joins' syn_lefthand, never a child's).
    fn loop_count_as(&self, l: usize, req: u32, child: bool) -> f64 {
        // (build_index_paths' outer_relids start as the relation's lateral_relids.)
        let req = if self.has_lat(l) { req | self.lateral_closure(l) } else { req };
        let n = (0..self.leaves.len())
            .filter(|j| req & (1 << j) != 0)
            .map(|j| {
                let rows = self.leaf_loop_rows(j);
                if child { rows } else { self.semi_loop_rows(l, j, rows) }
            })
            .fold(f64::INFINITY, f64::min)
            .max(1.0);
        if n.is_finite() { n } else { 1.0 }
    }

    /// adjust_rowcount_for_semijoins: leaf `j` on the right of a semi join `l` is on the
    /// left of runs at most once per unique-ified row of its right side (its
    /// semi_rhs_exprs' groups over approximate_joinrel_size's rows).
    fn semi_loop_rows(&self, l: usize, j: usize, mut rows: f64) -> f64 {
        for (t, s) in self.sjs.iter().enumerate() {
            if s.kind != JoinKind::Semi || s.syn_l >> l & 1 == 0 || s.syn_r >> j & 1 == 0 {
                continue;
            }
            let mut keys: Vec<usize> = Vec::new();
            let mut exprs = false;
            for c in &self.clauses {
                let Some((a, b, al, bl)) = c.eq.as_ref().filter(|_| c.sj == Some(t)) else { continue };
                let rhs = if *bl & !s.syn_r == 0 && *bl != 0 {
                    b
                } else if *al & !s.syn_r == 0 && *al != 0 {
                    a
                } else {
                    continue;
                };
                match key_col(rhs) {
                    Some(g) if !keys.contains(&g) => keys.push(g),
                    Some(_) => {}
                    None => exprs = true,
                }
            }
            if keys.is_empty() || exprs {
                continue;
            }
            let nraw: f64 = (0..self.leaves.len()).filter(|&x| s.syn_r >> x & 1 == 1).map(|x| self.leaves[x].rows).product();
            rows = rows.min(self.join_groups(&keys, nraw));
        }
        rows
    }

    /// estimate_num_groups over the columns `keys` of one leaf (an expression list
    /// `keyx` instead, when given): a table's by its scan's statistics, any other's by
    /// their distinct counts or the default.
    fn leaf_groups(&self, l: usize, keys: &[usize], keyx: &[Expr], rows: f64) -> f64 {
        match &self.leaves[l].scan {
            Some((_, lr)) => {
                let off = self.leaves[l].off;
                let keyx: Vec<Expr> = if keyx.is_empty() {
                    keys.iter().map(|&g| Expr::Col(g - off, DataType::Unknown)).collect()
                } else {
                    keyx.iter().map(|e| e.clone().remap_cols(&|g| g - off)).collect()
                };
                let refs: Vec<&Expr> = keyx.iter().collect();
                self.pl.num_groups(lr, &refs, rows)
            }
            // (Columns with statistics of their own, as a CTE's of a table: their distinct
            // counts; any other get_variable_numdistinct's default, the relation's rows when
            // fewer.)
            None => {
                let leaf = &self.leaves[l];
                let mut prod = 1.0;
                for &g in keys {
                    match leaf.cols.get(g - leaf.off) {
                        Some((_, Some(v), _)) => prod *= v.ndistinct(&self.pl.cat).0,
                        Some((_, None, Some(d))) => prod *= *d,
                        _ => prod *= rows.min(costs::DEFAULT_NUM_DISTINCT),
                    }
                }
                costs::clamp_rows(prod.min(rows))
            }
        }
    }

    /// estimate_num_groups over columns of several leaves: each leaf's by its own rows,
    /// the product at most `rows`.
    fn join_groups(&self, keys: &[usize], rows: f64) -> f64 {
        let mut prod = 1.0;
        for l in 0..self.leaves.len() {
            let mine: Vec<usize> = keys.iter().copied().filter(|&g| self.leaf_of[g] == l).collect();
            if !mine.is_empty() {
                prod *= self.leaf_groups(l, &mine, &[], self.leaves[l].rows);
            }
        }
        prod.ceil().min(costs::clamp_rows(rows)).max(1.0)
    }

    /// Parameterized paths of an inheritance Append leaf (add_paths_to_append_rel): for
    /// each set of outer leaves some member has a parameterized index scan for, an Append
    /// of every member's cheapest path with that parameterization (an index scan, or its
    /// sequential scan filtering on the join clauses).
    /// An inheritance Append leaf as the Append of each member's cheapest path
    /// (set_append_rel_pathlist's cheapest_total_path per child, disabled nodes first),
    /// the members' index paths made for the orderings a merge join or the ORDER BY could
    /// use (build_index_paths' useful pathkeys): with a scan kind disabled, a member's full
    /// index scan can be its cheapest path where the item's own plan has its disabled
    /// sequential scan. None when that is the item's plan anyway.
    fn append_plain_path(&self, l: usize, width: u32) -> Option<JP> {
        let leaf = &self.leaves[l];
        let members = leaf.members.as_ref()?;
        if leaf.lateral.is_some() || !leaf.fromless.is_empty() || members.is_empty() || leaf.disabled == 0 {
            return None;
        }
        let set = 1u32 << l;
        let mut scans: Vec<(Path, Rc<Rel>)> = Vec::new();
        for m in members {
            let rel = Rc::new(m.rel.shallow_with_quals());
            let col = |k: usize| m.map.get(k).copied().flatten().filter(|&c| c < rel.table.columns.len());
            let merge: Vec<Expr> = (0..leaf.ncols)
                .filter(|&k| self.ec_has_other(leaf.off + k, set))
                .filter_map(col)
                .map(|c| Expr::Col(c, rel.table.columns[c].ty.clone()))
                .collect();
            let want = Want { keys: Vec::new(), limit: None, merge, merge_coll: Vec::new(), group: false };
            let best = self.pl.paths(&rel, &want).into_iter().min_by(|a, b| {
                (a.disabled, a.total, a.startup).partial_cmp(&(b.disabled, b.total, b.startup)).unwrap_or(std::cmp::Ordering::Equal)
            })?;
            let mut best = best;
            best.keys.clear();
            scans.push((best, rel));
        }
        let disabled: u32 = scans.iter().map(|(p, _)| p.disabled).sum();
        if disabled >= leaf.disabled {
            return None;
        }
        // cost_append: the first member's startup, a half cpu_tuple_cost per row over several.
        let rows: f64 = scans.iter().map(|(p, _)| p.rows).sum();
        let mut total: f64 = scans.iter().map(|(p, _)| p.total).sum();
        if scans.len() > 1 {
            total += CPU_TUPLE_COST * 0.5 * rows;
        }
        Some(JP {
            rows: leaf.rows,
            startup: scans[0].0.startup,
            total,
            width,
            disabled,
            keys: Vec::new(),
            req: 0,
            set,
            node: JNode::Append { leaf: l, scans, params: Vec::new(), enforced: Vec::new(), fromless: Vec::new() },
        })
    }

    fn append_param_paths(&self, l: usize, width: u32) -> Vec<JP> {
        let leaf = &self.leaves[l];
        let Some(members) = &leaf.members else {
            return Vec::new();
        };
        let set = 1u32 << l;
        let cands = self.param_cands(l, leaf.ncols);
        // (A relation with lateral_relids: all its paths parameterized by them too, the join
        // clauses movable into it then its members' filters, sequential scans or not.)
        let lat = if self.has_lat(l) { self.lateral_closure(l) } else { 0 };
        if cands.is_empty() && lat == 0 {
            return Vec::new();
        }
        let mut reqs: Vec<u32> = Vec::new();
        if lat != 0 && cands.iter().any(|c| c.2 & !lat == 0) {
            reqs.push(lat);
        }
        for c in &cands {
            if !reqs.contains(&(c.2 | lat)) {
                reqs.push(c.2 | lat);
            }
        }
        let mut out = Vec::new();
        'req: for req in reqs {
            let used: Vec<&(Expr, Expr, u32, usize)> =
                cands.iter().filter(|c| c.2 & !req == 0).collect();
            // (A nested loop parameter is the outer Var itself, the clause's relabeling of it
            // over the parameter: `(t1_4.c)::text`, replace_nestloop_params.)
            let core_of = |o: &Expr| -> Expr {
                let k = key_operand(o).clone();
                if relabeled_as(o, &|e| e.same_as(&k), &k).is_some() { k } else { o.clone() }
            };
            let params: Vec<Expr> = used.iter().map(|c| core_of(&c.1)).collect();
            let enforced: Vec<usize> = used.iter().map(|c| c.3).collect();
            let mut scans = Vec::new();
            let mut any_index = false;
            for m in members {
                let Some(mut prel) = m.rel.shallow_param() else {
                    continue 'req;
                };
                let nrq = prel.quals.len();
                for (k, (mine, other, _, ci)) in used.iter().enumerate() {
                    // The leaf's value as the member has it (its columns: columns, or a
                    // UNION ALL member's expressions of its columns).
                    let mut missing = false;
                    let colx = match mine {
                        Expr::Col(pcol, _) => match m.exprs.get(*pcol) {
                            Some(Some(x)) => x.clone(),
                            _ => continue 'req,
                        },
                        e => e
                            .clone()
                            .transform(&mut |x| {
                                Ok(match x {
                                    Expr::Col(c, t) => match m.exprs.get(c) {
                                        Some(Some(x)) => x.clone(),
                                        _ => {
                                            missing = true;
                                            Expr::Col(c, t)
                                        }
                                    },
                                    x => x,
                                })
                            })
                            .unwrap(),
                    };
                    if missing {
                        continue 'req;
                    }
                    let pcol = mine.columns().first().copied().unwrap_or(0);
                    let Expr::Call(def, args, ty) = &self.clauses[*ci].expr else {
                        continue 'req;
                    };
                    let other_core = &params[k];
                    let param = Expr::Outer(1, k, other_core.ty());
                    // (An inner join's clause from its equivalence class: the outer
                    // side's member first; an outer join's as written.)
                    let written = match mine {
                        Expr::Col(..) => key_col(&args[0]).is_some_and(|g| g == leaf.off + pcol),
                        _ => {
                            let c = args[0].columns();
                            !c.is_empty() && c.iter().all(|&g| g >= leaf.off && g < leaf.off + leaf.ncols)
                        }
                    };
                    let mine_first = if self.kind == JoinKind::Inner
                        && !self.clauses[*ci].on
                        && args[0].ty().without_typmod() == args[1].ty().without_typmod()
                        && self.clauses[*ci].eq.is_some()
                    {
                        false
                    } else {
                        written
                    };
                    // (adjust_appendrel_attrs translates the parent's clause as it is: the
                    // operands keep their RelabelTypes, `((t1_4.c)::text = (c)::text)` of a
                    // varchar comparison.)
                    let (colx, param) = match (mine, &args[..]) {
                        (Expr::Col(..), [a0, a1]) => {
                            let (mo, oo) = if written { (a0, a1) } else { (a1, a0) };
                            let g0 = leaf.off + pcol;
                            let mine_w = relabeled_as(mo, &|e| matches!(e, Expr::Col(g, _) if *g == g0), &colx);
                            let other_w = relabeled_as(oo, &|e| e.same_as(other_core), &param)
                                .or_else(|| relabeled_as(other, &|e| e.same_as(other_core), &param));
                            (mine_w.unwrap_or(colx), other_w.unwrap_or(param))
                        }
                        _ => {
                            let other_w = relabeled_as(other, &|e| e.same_as(other_core), &param);
                            (colx, other_w.unwrap_or(param))
                        }
                    };
                    prel.quals.push(if mine_first {
                        Expr::Call(def.clone(), vec![colx, param], ty.clone())
                    } else {
                        Expr::Call(def.clone(), vec![param, colx], ty.clone())
                    });
                }
                prel.loop_count = self.loop_count_as(l, req, true);
                prel.rows = costs::clamp_rows(prel.size.tuples * self.pl.sel(&prel, &prel.quals));
                prel.params = Arc::new(params.clone());
                (prel.qual_startup, prel.qual_cost) = self.pl.rel_quals_cost(&prel, &prel.quals);
                let prel = Rc::new(prel);
                // The member's sequential scan, reparameterized: the join clauses filter.
                let seq_total = prel.qual_startup
                    + self.pl.g.seq_page_cost * prel.size.pages
                    + (CPU_TUPLE_COST + prel.qual_cost) * prel.size.tuples;
                let mut best = Path {
                    kind: PathKind::Seq,
                    startup: prel.qual_startup,
                    total: seq_total,
                    rows: prel.rows,
                    keys: Vec::new(),
                    disabled: (!self.pl.g.seqscan) as u32,
                };
                let mut indexed = false;
                for (ix, ii) in prel.indexes.iter().enumerate() {
                    if !ii.pred.is_empty() && !implied_by(&ii.pred, &prel.quals) {
                        continue;
                    }
                    let cs = join_clauses_first(match_quals(ii, &prel, None, prel.booleq.as_ref(), self.pl), nrq);
                    if !cs.iter().any(|c| c.qual >= nrq) {
                        continue;
                    }
                    let only = self.pl.g.indexonlyscan && self.pl.index_only(&prel, ii);
                    let ip = self.pl.index_path(&prel, ix, cs, Vec::new(), false, only);
                    let better = if ip.disabled != best.disabled {
                        ip.disabled < best.disabled
                    } else {
                        ip.total < best.total || (ip.total == best.total && ip.startup < best.startup)
                    };
                    if better {
                        indexed = true;
                        best = Path {
                            startup: ip.startup,
                            total: ip.total,
                            rows: prel.rows,
                            keys: Vec::new(),
                            disabled: ip.disabled,
                            kind: PathKind::Index(ip),
                        };
                    }
                }
                // The member's parameterized bitmap heap scan (create_index_paths'
                // bitjoinpaths, as for a plain relation: `param_paths`), a path of the
                // member's list get_cheapest_parameterized_child_path picks from too.
                let mut bits: Vec<BPath> = Vec::new();
                let own = m.rel.own_param();
                let own: &Rel = own.as_ref().unwrap_or(&m.rel);
                for (ix, ii) in prel.indexes.iter().enumerate() {
                    if !ii.pred.is_empty() && !implied_by(&ii.pred, &prel.quals) {
                        continue;
                    }
                    let cs = join_clauses_first(match_quals(ii, &prel, None, prel.booleq.as_ref(), self.pl), nrq);
                    if cs.iter().any(|c| c.qual >= nrq) {
                        let ip = self.pl.index_path(&prel, ix, cs, Vec::new(), false, false);
                        if ip.index_sel < 1.0 {
                            bits.push(BPath::Index(ip));
                        }
                    }
                    let cs = match_quals(ii, own, None, own.booleq.as_ref(), self.pl);
                    if !cs.is_empty() {
                        let ip = self.pl.index_path(own, ix, cs, Vec::new(), false, false);
                        if ip.index_sel < 1.0 {
                            bits.push(BPath::Index(ip));
                        }
                    }
                }
                if bits.iter().any(|b| b.uses_from(nrq)) {
                    bits.extend(self.pl.bitmap_or_paths(own, &own.quals, &[]));
                    let b = self.pl.choose_bitmap_and(&prel, bits);
                    if b.uses_from(nrq) {
                        let (st, tot, _, _) = self.pl.bitmap_heap(&prel, &b);
                        let disabled = (!self.pl.g.bitmapscan) as u32;
                        let better = if disabled != best.disabled {
                            disabled < best.disabled
                        } else {
                            tot < best.total || (tot == best.total && st < best.startup)
                        };
                        if better {
                            indexed = true;
                            best = Path {
                                kind: PathKind::Bitmap(b),
                                startup: st,
                                total: tot,
                                rows: prel.rows,
                                keys: Vec::new(),
                                disabled,
                            };
                        }
                    }
                }
                // (The member's target list computes the leaf's values: a UNION ALL arm's
                // expressions, per row (cost_index's pathtarget cost).)
                let tl: f64 = (0..leaf.ncols)
                    .filter(|&k| self.given_by(leaf.off + k, set))
                    .filter_map(|k| m.exprs.get(k).cloned().flatten())
                    .filter(|e| !matches!(e, Expr::Col(..)))
                    .map(|e| costs::qual_cost(&e))
                    .sum();
                best.total += tl * best.rows;
                any_index |= indexed;
                scans.push((best, prel));
            }
            if !any_index && lat == 0 || scans.is_empty() {
                continue;
            }
            // The FROM-less arms: a RESULT relation's path reparameterized
            // (reparameterize_path's T_Result), its clauses over the arm's values, costed
            // by cost_resultscan (its one tuple, the clauses once; one row).
            let mut fromless: Vec<(usize, Vec<Expr>)> = Vec::new();
            let mut arm_costs: Vec<(usize, f64, f64)> = Vec::new();
            for (input, vals) in &leaf.fromless {
                let mut quals = Vec::new();
                for (k, (mine, other, _, ci)) in used.iter().enumerate() {
                    let Some(colx) = (match mine {
                        Expr::Col(pcol, _) => vals.get(*pcol).cloned(),
                        e => {
                            let mut missing = false;
                            let x = e
                                .clone()
                                .transform(&mut |x| {
                                    Ok(match x {
                                        Expr::Col(c, t) => vals.get(c).cloned().unwrap_or_else(|| {
                                            missing = true;
                                            Expr::Col(c, t)
                                        }),
                                        x => x,
                                    })
                                })
                                .unwrap();
                            (!missing).then_some(x)
                        }
                    }) else {
                        continue 'req;
                    };
                    let Expr::Call(def, args, ty) = &self.clauses[*ci].expr else {
                        continue 'req;
                    };
                    let other_core = &params[k];
                    let param = Expr::Outer(1, k, other_core.ty());
                    let param = relabeled_as(other, &|e| e.same_as(other_core), &param).unwrap_or(param);
                    // (The class's clause with the outer member first; an outer join's as
                    // written.)
                    let pcol = mine.columns().first().copied().unwrap_or(0);
                    let written = matches!(mine, Expr::Col(..)) && key_col(&args[0]).is_some_and(|g| g == leaf.off + pcol);
                    let mine_first = !(self.kind == JoinKind::Inner && !self.clauses[*ci].on && self.clauses[*ci].eq.is_some()) && written;
                    quals.push(if mine_first {
                        Expr::Call(def.clone(), vec![colx, param], ty.clone())
                    } else {
                        Expr::Call(def.clone(), vec![param, colx], ty.clone())
                    });
                }
                let qc: f64 = quals.iter().map(costs::qual_cost).sum();
                arm_costs.push((*input, 0.0, CPU_TUPLE_COST + qc));
                fromless.push((*input, quals));
            }
            // cost_append (one member: the member's own costs), its first member's startup.
            let first_scan = members.first().map_or(usize::MAX, |m| m.input);
            let startup = match arm_costs.iter().find(|a| a.0 < first_scan) {
                Some(a) => a.1,
                None => scans[0].0.startup,
            };
            let rows: f64 = scans.iter().map(|(p, _)| p.rows).sum::<f64>() + arm_costs.len() as f64;
            let mut total: f64 = scans.iter().map(|(p, _)| p.total).sum::<f64>() + arm_costs.iter().map(|a| a.2).sum::<f64>();
            let disabled: u32 = scans.iter().map(|(p, _)| p.disabled).sum();
            if scans.len() + arm_costs.len() > 1 {
                total += CPU_TUPLE_COST * 0.5 * rows;
            }
            out.push(JP {
                rows,
                startup,
                total,
                width,
                disabled,
                keys: Vec::new(),
                req,
                set,
                node: JNode::Append {
                    leaf: l,
                    scans,
                    params,
                    enforced,
                    fromless,
                },
            });
        }
        out
    }
}

/// The leaves whose columns path `p` doesn't return: the right sides of the semi and anti
/// joins in it (the engine's semi join returns the rows of the side they come from only).
fn semi_hidden(p: &JP) -> u32 {
    match &p.node {
        JNode::Join { jt, outer, inner, .. } => {
            let below = semi_hidden(outer) | semi_hidden(inner);
            match jt {
                Jt::Semi | Jt::Anti => below | inner.set,
                Jt::RightSemi | Jt::RightAnti => below | outer.set,
                _ => below,
            }
        }
        JNode::Material(x) => semi_hidden(x),
        JNode::Memoize { input, .. } | JNode::Unique { input, .. } => semi_hidden(input),
        _ => 0,
    }
}

fn cheapest_param(list: &[Rc<JP>]) -> Option<&Rc<JP>> {
    let mut best: Option<&Rc<JP>> = None;
    for p in list {
        if best.is_none_or(|b| cheaper(p, b, false)) {
            best = Some(p);
        }
    }
    best
}

/// query_is_distinct_for: a query level's plan returns no two rows equal in `cols` (its
/// output columns): grouped by columns among them, DISTINCT (ON) on them, a UNION,
/// INTERSECT or EXCEPT (not ALL) over all of them, or one row.
fn distinct_for(p: &Plan, cols: &[usize]) -> bool {
    match p {
        Plan::Sort { input, .. } | Plan::Limit { input, .. } | Plan::Filter { input, .. } => distinct_for(input, cols),
        Plan::Project { input, exprs } => {
            let mut inner = Vec::new();
            for &c in cols {
                if let Some(Expr::Col(j, _)) = exprs.get(c) {
                    inner.push(*j);
                }
            }
            match &**input {
                Plan::Agg { groups, sets: None, .. } => {
                    (0..groups.len()).all(|g| inner.contains(&g))
                }
                _ => distinct_for(input, &inner),
            }
        }
        Plan::Agg { groups, sets: None, .. } => (0..groups.len()).all(|g| cols.contains(&g)),
        Plan::Distinct { input, on: None, .. } => {
            (0..crate::sql::binder::plan_width(input)).all(|g| cols.contains(&g))
        }
        Plan::Distinct { on: Some(on), .. } => {
            !on.is_empty() && on.iter().all(|e| matches!(e, Expr::Col(j, _) if cols.contains(j)))
        }
        Plan::SetOp { all: false, .. } => (0..crate::sql::binder::plan_width(p)).all(|g| cols.contains(&g)),
        _ => false,
    }
}

impl Rel {
    /// A copy to add parameterized quals to.
    pub(super) fn shallow_with_quals(&self) -> Rel {
        let mut r = self.shallow();
        r.quals = self.quals.clone();
        r
    }

    /// The same, for a nested loop's parameterized inner side: it runs with the outer row
    /// as a frame of its own (`Outer(1, k)`), so the values of enclosing query levels its
    /// quals read are a level further out. None when a sub-select in them reads those.
    fn shallow_param(&self) -> Option<Rel> {
        let mut r = self.shallow();
        r.quals = self.quals.iter().map(deepen_outer).collect::<Option<_>>()?;
        Some(r)
    }

    /// The relation with its own clauses alone, for the paths over them that are ANDed with a
    /// parameterized one's (`shallow_param`, which has been made): None when it is as it is.
    /// (Left as they were, `d2 = x.d2` of the query around became the index condition
    /// `d2 = r6.n1`, the nested loop's first value.)
    fn own_param(&self) -> Option<Rel> {
        self.quals.iter().any(|q| q.has_outer_refs()).then(|| self.shallow_param()).flatten()
    }
}

/// `e` read one frame further in (see `Rel::shallow_param`); None when a sub-select in it
/// reads an enclosing query level's values itself.
pub(super) fn deepen_outer(e: &Expr) -> Option<Expr> {
    let mut ok = true;
    e.walk(&mut |x| {
        if let Expr::Subquery(s) = x {
            ok &= !crate::exec::reads_enclosing(&s.plan, usize::from(!s.params.is_empty()));
        }
    });
    if !ok {
        return None;
    }
    Some(super::deepen::expr(e.clone()))
}

// ── join relations ──

/// What add_paths_to_joinrel works with for one (outer, inner) pair.
/// A semi join done as an inner join with its right side unique-ified, on the inner or
/// the outer side (JOIN_UNIQUE_INNER / JOIN_UNIQUE_OUTER).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Uniq {
    No,
    Inner,
    Outer,
}

struct Extra<'r> {
    jt: Jt,
    uniq: Uniq,
    restrict: &'r [usize],
    inner_unique: bool,
    semi: Option<Semi>,
    rows: f64,
    width: u32,
    set: u32,
}

impl Search<'_, '_, '_> {
    /// add_paths_to_joinrel's param_source_rels: the relations a path of the join of `set`
    /// may be parameterized by, those outside the minimal right side of an outer join whose
    /// right side the join is in.
    fn param_source_rels(&self, set: u32) -> u32 {
        let all = if self.leaves.len() >= 32 { u32::MAX } else { (1u32 << self.leaves.len()) - 1 };
        let mut src = 0;
        for sj in &self.sjs {
            if set & sj.min_r != 0 && set & sj.min_l == 0 {
                src |= all & !sj.min_r;
            }
        }
        // (A relation with LATERAL references outside it has no paths but ones
        // parameterized by them: its residual lateral_relids may parameterize the join.)
        src | self.lateral_relids(set)
    }

    /// The items leaf `l` reads LATERAL values from, directly or through the items it
    /// reads (create_lateral_join_info's transitive closure of lateral_relids).
    fn lateral_closure(&self, l: usize) -> u32 {
        let direct = |k: usize| self.lat_direct(k) | self.phv_lat.get(k).map_or(0, |x| x.1);
        let mut deps = direct(l);
        loop {
            let mut more = deps;
            for k in 0..self.leaves.len() {
                if deps & (1u32 << k) != 0 {
                    more |= direct(k);
                }
            }
            more &= !(1u32 << l);
            if more == deps {
                return deps;
            }
            deps = more;
        }
    }

    /// A relation's lateral_relids (min_join_parameterization): the items outside it its
    /// items read LATERAL values from, directly or not. Every path of it is parameterized
    /// by at least these.
    fn lateral_relids(&self, set: u32) -> u32 {
        (0..self.leaves.len())
            .filter(|&l| set & (1u32 << l) != 0 && self.has_lat(l))
            .fold(0u32, |m, l| m | self.lateral_closure(l))
            & !set
    }

    /// Leaf `l`'s direct_lateral_relids: the items its values (a LATERAL item's) and the
    /// PlaceHolderVars evaluated at it read.
    fn lat_direct(&self, l: usize) -> u32 {
        self.leaves[l].lateral.as_ref().map_or(0, |(_, d)| *d) | self.phv_lat.get(l).map_or(0, |x| x.0)
    }

    /// Leaf `l` has lateral_relids: it reads LATERAL values, or a PlaceHolderVar evaluated
    /// at it or a join of it does.
    fn has_lat(&self, l: usize) -> bool {
        self.leaves[l].lateral.is_some() || self.phv_lat.get(l).is_some_and(|x| x.0 | x.1 != 0)
    }

    /// The group columns outside `set` the PlaceHolderVars evaluated within it read (their
    /// ph_lateral Vars): a nested loop above passes them in.
    fn phv_outside(&self, set: u32) -> Vec<Expr> {
        let mut out: Vec<Expr> = Vec::new();
        for p in &self.phvs {
            if p.lateral == 0 || p.eval_at & !set != 0 {
                continue;
            }
            p.expr.walk(&mut |x| {
                if let Expr::Col(g, _) = x
                    && match self.phv(*g) {
                        Some(p) => p.eval_at & set == 0,
                        None => self.leaf_of.get(*g).is_some_and(|&l| set & (1u32 << l) == 0),
                    }
                    && !out.iter().any(|y| y.same_as(x))
                {
                    out.push(x.clone());
                }
            });
        }
        out
    }

    /// A relation's direct_lateral_relids: the items outside it its items read directly.
    fn direct_lateral_relids(&self, set: u32) -> u32 {
        // (A join relation's: its inputs', and the ph_lateral of the PlaceHolderVars
        // computable at it, emitted or not: add_placeholders_to_joinrel.)
        let phv = self
            .phvs
            .iter()
            .filter(|p| p.lateral != 0 && p.eval_at & !set == 0)
            .fold(0u32, |m, p| m | p.lateral);
        (0..self.leaves.len())
            .filter(|&l| set & (1u32 << l) != 0)
            .fold(phv, |m, l| m | self.lat_direct(l))
            & !set
    }

    /// Whether some item reads LATERAL values from base relation `set` (its
    /// lateral_referencers; a join relation has none).
    fn lateral_referenced(&self, set: u32) -> bool {
        set.count_ones() == 1
            && (0..self.leaves.len())
                .any(|l| self.has_lat(l) && self.lateral_closure(l) & set != 0)
    }

    /// join_is_legal's LATERAL checks for joining `a` and `b` (as the caller passes them,
    /// before an outer join's sides are put in order): references both ways are
    /// impossible; one way the join is a nested loop with the referencing side inside,
    /// which an outer join `sj` whose left side is the other (`reversed`), a unique-ified
    /// semi join or a FULL JOIN can't be, and the reference must be direct. Then the join's
    /// remaining lateral_relids must not be (even indirectly) inside an outer join's
    /// right side with it.
    fn lateral_legal(&self, a: u32, b: u32, sj: Option<usize>, reversed: bool, unique: bool) -> bool {
        let fwd = a & self.lateral_relids(b) != 0;
        let rev = b & self.lateral_relids(a) != 0;
        if fwd && rev {
            return false;
        }
        let full = sj.is_some_and(|t| self.sjs[t].kind == JoinKind::Full);
        if fwd {
            if sj.is_some() && (reversed || unique || full) {
                return false;
            }
            if a & self.direct_lateral_relids(b) == 0 {
                return false;
            }
        } else if rev {
            if sj.is_some() && (!reversed || unique || full) {
                return false;
            }
            if b & self.direct_lateral_relids(a) == 0 {
                return false;
            }
        }
        let join = a | b;
        let lat = self.lateral_relids(join);
        if lat != 0 {
            let mut plus_rhs = join;
            loop {
                let mut more = false;
                for s in &self.sjs {
                    if s.kind != JoinKind::Full && s.min_l & plus_rhs != 0 && s.min_r & !plus_rhs != 0 {
                        plus_rhs |= s.min_r;
                        more = true;
                    }
                }
                if !more {
                    break;
                }
            }
            if plus_rhs & lat != 0 {
                return false;
            }
        }
        true
    }

    /// Whether `a` and `b` are an item that reads LATERAL values and items it reads them
    /// from (have_join_order_restriction's direct lateral references).
    fn lateral_pair(&self, a: u32, b: u32) -> bool {
        // (The rels' direct_lateral_relids: a join rel's take the ph_lateral of the
        // PlaceHolderVars computable at it.)
        a & self.direct_lateral_relids(b) != 0 || b & self.direct_lateral_relids(a) != 0
    }

    /// make_join_rel.
    fn make_join_rel(&mut self, r1: usize, r2: usize) {
        let (mut r1, mut r2) = (r1, r2);
        let mut unique_only = false;
        let jt = if self.general {
            let Some((sj, rev, u)) = self.join_is_legal_u(self.rels[r1].set, self.rels[r2].set) else {
                return;
            };
            if !self.lateral_legal(self.rels[r1].set, self.rels[r2].set, sj, rev, u) {
                return;
            }
            unique_only = u;
            if rev {
                std::mem::swap(&mut r1, &mut r2);
            }
            self.cur_sj = sj;
            match sj.map(|t| self.sjs[t].kind) {
                None => Jt::Inner,
                Some(JoinKind::Semi) => Jt::Semi,
                Some(JoinKind::Anti) => Jt::Anti,
                Some(_) => Jt::Left,
            }
        } else {
            self.jt()
        };
        let (s1, s2) = (self.rels[r1].set, self.rels[r2].set);
        if !self.general && !self.lateral_legal(s1, s2, None, false, false) {
            return;
        }
        let set = s1 | s2;
        // (A partitionwise child join: try_partitionwise_join makes the child of a join
        // relation whose parent is partitioned only, from pairs of partitioned inputs.)
        if let Some((n, ok)) = &self.pw_rels
            && *n == self.leaves.len()
            && set != (1u32 << n) - 1
            && !ok.contains(&set)
        {
            return;
        }
        // (The pair's clauses, as kept: read by every path of both orders.)
        let restrict = self.crossing_rc(s1, s2);
        let restrict: &[usize] = &restrict;
        let ri = match self.rel_index(set) {
            Some(i) => i,
            None => {
                // (build_joinrel_restrictlist: the class clauses joining the pair made now,
                // as the search shows them, unless made before; one the class derives
                // (create_join_clause, not written) shown so, its first relation's member
                // first.)
                if self.kind == JoinKind::Inner && self.ec_mode() {
                    for &ci in restrict {
                        let c = &self.clauses[ci];
                        // (A semi join's own clause is a class's in a group of semi joins:
                        // generate_join_implied_equalities_normal makes the join's clause
                        // anew (parent_ec set: never the source clause as written).)
                        let semi = self.semi_classes() && self.semi_clause(c);
                        if !c.ecable || c.on && !semi {
                            continue;
                        }
                        if let Some((a, b, al, _)) = &c.eq
                            && let (Some(x), Some(y)) = (self.mem_id(a), self.mem_id(b))
                        {
                            let (x, y) = if *al & s1 != 0 { (x, y) } else { (y, x) };
                            self.note_derived(x, y, c.derived || semi || self.in_geqo);
                        }
                    }
                }
                // build_join_rel: the size from this first pair.
                let rows = self.join_size(jt, r1, r2, restrict);
                let mut tl = self.rels[r1].tl.clone();
                tl.extend(self.rels[r2].tl.iter().copied());
                self.push_rel(JRel {
                    set,
                    rows,
                    width: self.width_of(set),
                    paths: Vec::new(),
                    param: Vec::new(),
                    tl,
                    partial: Vec::new(),
                });
                self.rels.len() - 1
            }
        };
        match jt {
            Jt::Inner => {
                self.add_paths(ri, r1, r2, Jt::Inner, restrict);
                self.add_paths(ri, r2, r1, Jt::Inner, restrict);
            }
            Jt::Left => {
                self.add_paths(ri, r1, r2, Jt::Left, restrict);
                self.add_paths(ri, r2, r1, Jt::Right, restrict);
            }
            // (A RIGHT JOIN is a LEFT one with its sides swapped to the planner: its paths
            // that way round first, as populate_joinrel_with_paths makes them.)
            Jt::Right => {
                self.add_paths(ri, r2, r1, Jt::Left, restrict);
                self.add_paths(ri, r1, r2, Jt::Right, restrict);
            }
            Jt::Full => {
                self.add_paths(ri, r1, r2, Jt::Full, restrict);
                self.add_paths(ri, r2, r1, Jt::Full, restrict);
            }
            Jt::Semi => {
                if !unique_only {
                    self.add_paths(ri, r1, r2, Jt::Semi, restrict);
                    self.add_paths(ri, r2, r1, Jt::RightSemi, restrict);
                }
                // The right side unique-ified, then an inner join either way round (on all
                // its semi join clauses when the left side isn't all of the semi join's).
                let uclauses = if unique_only { self.semi_rhs_clauses(self.rels[r2].set) } else { restrict.to_vec() };
                if let Some(u) = self.unique_rel(r2, &uclauses) {
                    self.rels.push(u);
                    let ui = self.rels.len() - 1;
                    self.add_paths_u(ri, r1, ui, Jt::Inner, Uniq::Inner, restrict);
                    if let Some(j) = self.partial_jobs.last_mut().filter(|j| j.uniq == Uniq::Inner && j.inner == ui) {
                        j.unique_of = Some((r2, uclauses.clone()));
                    }
                    self.add_paths_u(ri, ui, r1, Jt::Inner, Uniq::Outer, restrict);
                    self.rels.pop();
                }
            }
            Jt::Anti => {
                self.add_paths(ri, r1, r2, Jt::Anti, restrict);
                self.add_paths(ri, r2, r1, Jt::RightAnti, restrict);
            }
            Jt::RightSemi | Jt::RightAnti => {}
        }
    }

    /// The member of `g`'s class inside `rset` that a written equality across `rset`'s
    /// boundary equates (a semi join's own qual as written, `ec_written`).
    fn written_rhs(&self, g: usize, rset: u32) -> Option<usize> {
        let e = self.m_ec(g);
        let inside = |m: usize| (1u32 << self.m_leaf(m)) & rset != 0;
        self.ec_written.iter().find_map(|&(x, y)| {
            (self.m_ec(x) == e && inside(x) != inside(y))
                .then(|| if inside(x) { x } else { y })
                .filter(|&m| m < self.ec.len() && self.phv(m).is_none())
        })
    }

    /// The semi join's right side (a leaf, or a join of several) made unique on the
    /// columns its equality clauses compare (create_unique_path): None when the clauses
    /// aren't all such equalities, or every such column is equated to a constant.
    fn unique_rel(&self, r: usize, restrict: &[usize]) -> Option<JRel> {
        let rset = self.rels[r].set;
        if restrict.is_empty() {
            return None;
        }
        // (The side may be a join of several items: create_unique_path over a join
        // relation, its semi_rhs_exprs over any of them.)
        let inside = |x: u32| x != 0 && x & !rset == 0;
        let in_side = |g: usize| self.leaf_of.get(g).is_some_and(|&l| rset >> l & 1 == 1);
        let mut cols = Vec::new();
        let mut exprs: Vec<Expr> = Vec::new();
        // (Per key, the nondeterministic collation its clause compares under: rows it finds
        // equal are the same one. A key two clauses compare differently isn't one of these.)
        let (mut col_coll, mut expr_coll) = (Vec::new(), Vec::new());
        let (mut can_btree, mut can_hash) = (true, true);
        for &c in restrict {
            let cl = &self.clauses[c];
            let (a, b, al, bl) = cl.eq.as_ref()?;
            let rhs = if inside(*bl) && *al & rset == 0 {
                b
            } else if inside(*al) && *bl & rset == 0 {
                a
            } else {
                return None;
            };
            can_btree &= cl.mergeable;
            can_hash &= cl.hashable;
            let coll = match &cl.expr {
                Expr::Call(d, ..) => d.coll.as_ref().filter(|k| !k.deterministic).map(|k| k.name.clone()),
                _ => None,
            };
            // (An expression of the side's columns: unique-ified on it, by sorting or
            // hashing on its value.)
            // (compute_semijoin_info's semi_rhs_exprs are the right-hand operands of the
            // semi join's quals as written, not the class member a clause made of them
            // equates: `t2.x` of `t3.p = t2.x AND t2.x = t1.a`.)
            // (`t.x::bpchar` of a text column: unique by that, not by the column.)
            let Some(g) = key_col(rhs).filter(|&g| self.phv(g).is_none() && !crate::sql::binder::optimize::blank_trims(rhs)).map(|g| self.written_rhs(g, rset).unwrap_or(g)) else {
                let ok = !rhs.columns().is_empty()
                    && rhs.columns().iter().all(|&g| in_side(g) && self.phv(g).is_none())
                    && !rhs.is_volatile()
                    && !rhs.has_outer_refs();
                if !ok {
                    return None;
                }
                match exprs.iter().position(|x| x.same_as(rhs)) {
                    Some(k) if expr_coll[k] != coll => return None,
                    Some(_) => {}
                    None => {
                        exprs.push(rhs.clone());
                        expr_coll.push(coll);
                    }
                }
                continue;
            };
            // (A column equated to a constant needs no unique-ifying: where that says it is one value, not one of several its
            // collation takes for equal.)
            let gl = self.leaf_of[g];
            let constant = match &self.leaves[gl].scan {
                Some((_, rel)) => rel.quals.iter().any(|q| const_equality(q, g - self.leaves[gl].off) == Some(None)),
                None => false,
            };
            match cols.iter().position(|&x| x == g) {
                _ if constant && coll.is_none() => {}
                Some(k) if col_coll[k] != coll => return None,
                Some(_) => {}
                None => {
                    cols.push(g);
                    col_coll.push(coll);
                }
            }
        }
        if (cols.is_empty() && exprs.is_empty()) || !(can_btree || can_hash) {
            return None;
        }
        let mut nondet: Vec<Option<String>> = col_coll.into_iter().chain(expr_coll).collect();
        if nondet.iter().all(Option::is_none) {
            nondet.clear();
        }
        // (With an expression among the keys, every key is one: the plain columns too.)
        if !exprs.is_empty() {
            let mut all: Vec<Expr> = cols.iter().map(|&g| Expr::Col(g, self.col_type(g))).collect();
            all.append(&mut exprs);
            exprs = all;
        }
        // (The columns the expressions read come out too: the join clause computes them
        // again over them.)
        let nkeys = if exprs.is_empty() { cols.len() } else { exprs.len() };
        let mut out_cols = cols.clone();
        for e in &exprs {
            for g in e.columns() {
                if !out_cols.contains(&g) {
                    out_cols.push(g);
                }
            }
        }
        let rel = &self.rels[r];
        let input = cheapest_of(&rel.paths, false)?.clone();
        let rows_in = rel.rows;
        let groups = if rset.count_ones() == 1 {
            self.leaf_groups(rset.trailing_zeros() as usize, &out_cols, &exprs, rows_in)
        } else {
            if !exprs.is_empty() {
                return None;
            }
            self.join_groups(&out_cols, rows_in)
        };
        // (create_unique_path's target is the relation's: the other columns needed above it
        // come out too, each group's first row's, e.g. an expression member's columns a
        // parameterized path above reads.)
        for (l, leaf) in self.leaves.iter().enumerate() {
            if rset >> l & 1 == 0 {
                continue;
            }
            if self.hidden(l, rset) {
                continue;
            }
            for g in leaf.off..leaf.off + leaf.ncols {
                if !out_cols.contains(&g) && self.phv(g).is_none() && self.needed_above(g, rset) {
                    out_cols.push(g);
                }
            }
        }
        let n = nkeys as f64;
        let width = input.width;
        // Sort + Unique.
        let sort = can_btree.then(|| {
            let (st, tot) = costs::sort_cost(input.total, rows_in, width, None);
            (
                input.disabled + (!self.pl.g.sort) as u32,
                st,
                CPU_OPERATOR_COST.pg_mul_add(rows_in * n, tot),
            )
        });
        // HashAggregate, when the table fits in hash_mem.
        let hash_mem = self.g.work_mem * self.g.hash_mem_multiplier * 1024.0;
        let hash = (can_hash && (width as f64 + 64.0) * groups <= hash_mem).then(|| {
            let st = (CPU_OPERATOR_COST * n).pg_mul_add(rows_in, input.total);
            (
                input.disabled + (!self.pl.g.hashagg) as u32,
                st,
                CPU_TUPLE_COST.pg_mul_add(groups, st),
            )
        });
        let (hashed, (disabled, startup, total)) = match (sort, hash) {
            (Some(s), Some(h)) => {
                if h.0 < s.0 || (h.0 == s.0 && h.2 < s.2) {
                    (true, h)
                } else {
                    (false, s)
                }
            }
            (Some(s), None) => (false, s),
            (None, Some(h)) => (true, h),
            (None, None) => return None,
        };
        Some(JRel {
            set: rset,
            rows: rel.rows,
            width: rel.width,
            tl: rel.tl.clone(),
            partial: Vec::new(),
            paths: vec![Rc::new(JP {
                rows: groups,
                startup,
                total,
                width,
                disabled,
                keys: Vec::new(),
                req: 0,
                set: rset,
                node: JNode::Unique {
                    input,
                    hashed,
                    nondet,
                    cols: out_cols,
                    nkeys,
                    exprs,
                },
            })],
            param: Vec::new(),
        })
    }

    /// get_foreign_key_join_selectivity: foreign keys from a table on one side to one on
    /// the other whose every column pair a join clause equates. Each referencing row
    /// matches one referenced row: the selectivity is 1 / the referenced table's tuples
    /// (for a semi / anti join with the referenced table inside: its restrictions'
    /// selectivity), instead of the matching clauses'. Returns it and those clauses.
    fn fk_selectivity(&self, jt: Jt, oset: u32, iset: u32, restrict: &[usize]) -> (f64, Vec<usize>) {
        let cat = &self.pl.cat;
        let mut sel = 1.0;
        let mut removed: Vec<usize> = Vec::new();
        let semi = matches!(jt, Jt::Semi | Jt::Anti | Jt::RightSemi | Jt::RightAnti);
        let constant = |g: usize| {
            if self.phv(g).is_some() {
                return false;
            }
            let l = self.leaf_of[g];
            let leaf = &self.leaves[l];
            match &leaf.scan {
                Some((_, rel)) => rel.quals.iter().any(|q| const_equality(q, g - leaf.off).is_some()),
                None => false,
            }
        };
        for (cl, cleaf) in self.leaves.iter().enumerate() {
            let Some((cs, crel)) = &cleaf.scan else { continue };
            if !cat.children(cs.table.oid).is_empty() {
                continue;
            }
            for con in &cs.table.constraints {
                let crate::catalog::ConstraintKind::ForeignKey {
                    columns,
                    ref_table,
                    ref_columns,
                    ..
                } = &con.kind
                else {
                    continue;
                };
                if !con.enforced || !cat.children(*ref_table).is_empty() {
                    continue;
                }
                for (rl, rleaf) in self.leaves.iter().enumerate() {
                    let Some((rs, rrel)) = &rleaf.scan else { continue };
                    if rl == cl || rs.table.oid != *ref_table {
                        continue;
                    }
                    let (cb, rb) = (1u32 << cl, 1u32 << rl);
                    let ref_outer = if cb & oset != 0 && rb & iset != 0 {
                        false
                    } else if rb & oset != 0 && cb & iset != 0 {
                        true
                    } else {
                        continue;
                    };
                    if semi && (ref_outer || iset.count_ones() != 1) {
                        continue;
                    }
                    let mut mine: Vec<usize> = Vec::new();
                    let mut ok = true;
                    // (The referencing columns' `= constant` restrictions, of the columns
                    // matched through a class with a constant.)
                    let mut const_quals: Vec<Expr> = Vec::new();
                    for (&cc, &rc) in columns.iter().zip(ref_columns) {
                        let (gc, gr) = (cleaf.off + cc, rleaf.off + rc);
                        if constant(gc) || constant(gr) {
                            // match_eclasses_to_foreign_key_col: both columns in one class
                            // with a constant (nconst_ec), which made no join clause.
                            let konst = |leaf: &Leaf, rel: &Rel, g: usize| {
                                rel.quals.iter().find(|q| const_equality(q, g - leaf.off).is_some()).and_then(|q| {
                                    let Expr::Call(_, a, _) = q else { return None };
                                    let k = if key_col(&a[0]) == Some(g - leaf.off) { &a[1] } else { &a[0] };
                                    Some((q.clone(), k.clone()))
                                })
                            };
                            match (konst(cleaf, crel, gc), konst(rleaf, rrel, gr)) {
                                (Some((cq, ck)), Some((_, rk)))
                                    if self.ec[gc] == self.ec[gr] || ck.same_as(&rk) =>
                                {
                                    const_quals.push(cq);
                                    continue;
                                }
                                _ => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        let matching: Vec<usize> = restrict
                            .iter()
                            .copied()
                            .filter(|c| !removed.contains(c) && !mine.contains(c))
                            .filter(|&c| {
                                let Some((a, b, _, _)) = &self.clauses[c].eq else {
                                    return false;
                                };
                                let (Expr::Col(x, _), Expr::Col(y, _)) = (a, b) else {
                                    return false;
                                };
                                let pair = (*x == gc && *y == gr) || (*x == gr && *y == gc);
                                // (A clause of the pair's equivalence class matches too.)
                                let same_ec = self.ec[gc] == self.ec[gr]
                                    && self.ec[*x] == self.ec[gc]
                                    && self.ec[*y] == self.ec[gc];
                                pair || same_ec
                            })
                            .collect();
                        if matching.is_empty() {
                            ok = false;
                            break;
                        }
                        mine.extend(matching);
                    }
                    if !ok {
                        continue;
                    }
                    removed.extend(mine);
                    let tuples = rrel.size.tuples.max(1.0);
                    sel *= if semi { rleaf.rows / tuples } else { 1.0 / tuples };
                    // (get_foreign_key_join_selectivity: the class's `var = constant`
                    // restriction already shrank the referencing side; its selectivity is
                    // divided out, not counted twice.)
                    for q in const_quals {
                        let s0 = self.pl.sel(crel, std::slice::from_ref(&q));
                        if s0 > 0.0 {
                            sel /= s0;
                        }
                    }
                }
            }
        }
        (sel.clamp(0.0, 1.0), removed)
    }

    /// calc_joinrel_size_estimate.
    fn join_size(&self, jt: Jt, outer: usize, inner: usize, restrict: &[usize]) -> f64 {
        let (o, i) = (&self.rels[outer], &self.rels[inner]);
        let semi = matches!(jt, Jt::Semi | Jt::Anti).then_some((i.set, i.rows));
        let (fksel, fk_clauses) = self.fk_selectivity(jt, o.set, i.set, restrict);
        let mut jsel = fksel;
        let mut psel = 1.0;
        for &c in restrict {
            if fk_clauses.contains(&c) {
                continue;
            }
            let s = self.clause_sel(&self.clauses[c], semi);
            if matches!(jt, Jt::Inner | Jt::Semi) || self.clauses[c].on {
                jsel *= s;
            } else {
                psel *= s;
            }
        }
        joins::join_rows(jt, o.rows, i.rows, jsel * self.moved_sel(o.set, i.set), psel)
    }

    /// The selectivity of the join clauses LATERAL items' parameterized paths check
    /// (`Leaf::moved`) that a join of `a` and `b` brings together: in its restrictlist
    /// (build_joinrel_restrictlist), so in the join relation's size.
    fn moved_sel(&self, a: u32, b: u32) -> f64 {
        let set = a | b;
        let mut sel = 1.0;
        for (l, leaf) in self.leaves.iter().enumerate() {
            for (src, s, _) in &leaf.moved {
                let span = src | (1u32 << l);
                if span & !set == 0 && span & !a != 0 && span & !b != 0 {
                    sel *= s;
                }
            }
        }
        sel
    }

    /// The join selectivity of the clauses moved into LATERAL items other than
    /// subqueries (their RestrictInfos' first estimate is the join relation's).
    fn moved_sels(&mut self) {
        for l in 0..self.leaves.len() {
            for k in 0..self.leaves[l].moved.len() {
                if !self.leaves[l].moved[k].1.is_nan() {
                    continue;
                }
                let e = self.leaves[l].moved[k].2.clone();
                let leaves = self.leaves_of(&e);
                let eq = match &e {
                    Expr::Call(d, args, _)
                        if d.name == "=" && args.len() == 2 && !crate::sql::explain::expr_volatile_deep(&e) =>
                    {
                        let (al, bl) = (self.leaves_of(&args[0]), self.leaves_of(&args[1]));
                        (al != 0 && bl != 0 && al & bl == 0).then(|| (args[0].clone(), args[1].clone(), al, bl))
                    }
                    _ => None,
                };
                let c = Clause {
                    expr: e,
                    leaves,
                    eq,
                    hashable: false,
                    mergeable: false,
                    ecable: false,
                    commutes: true,
                    cost: 0.0,
                    on: false,
                    derived: false,
                    sj: None,
                    req: leaves,
                    nullable: 0,
                    sel_div: Vec::new(),
                    name_text: false,
                };
                let s = self.clause_sel(&c, None);
                self.leaves[l].moved[k].1 = s;
            }
        }
    }

    /// innerrel_is_unique: the inner relation is one table with a unique index whose every
    /// column a clause equates to the outer side.
    /// reduce_unique_semijoins over a group's semi joins: one whose right side is a single
    /// item with at most one match per row by the join's clauses is an inner join, its
    /// clauses ordinary join clauses.
    fn reduce_unique_semijoins(&mut self) {
        let mut t = 0;
        while t < self.sjs.len() {
            let sj = &self.sjs[t];
            let own: Vec<usize> = (0..self.clauses.len()).filter(|&c| self.clauses[c].sj == Some(t)).collect();
            let reducible = sj.kind == JoinKind::Semi
                && sj.min_r.count_ones() == 1
                && sj.syn_r == sj.min_r
                && own.iter().all(|&c| self.clauses[c].nullable == 0)
                // (One row: whatever its clauses, which may all be in the LATERAL item.)
                && (!own.is_empty() && self.inner_unique(sj.min_r, &own) || one_row_any(&self.leaves[sj.min_r.trailing_zeros() as usize].plan));
            if !reducible {
                t += 1;
                continue;
            }
            self.reduced_semi_classes |= self.semi_classes();
            self.sjs.remove(t);
            for c in &mut self.clauses {
                match c.sj {
                    Some(k) if k == t => {
                        c.sj = None;
                        c.req = c.leaves;
                        c.on = false;
                    }
                    Some(k) if k > t => c.sj = Some(k - 1),
                    _ => {}
                }
            }
        }
    }

    fn inner_unique(&self, inner: u32, restrict: &[usize]) -> bool {
        if inner.count_ones() != 1 {
            return false;
        }
        let l = inner.trailing_zeros() as usize;
        let leaf = &self.leaves[l];
        // (Not a PlaceHolderVar evaluated at the item: no column of its.)
        let column = |g: usize| (leaf.off..leaf.off + leaf.ncols).contains(&g);
        // A subquery distinct on the columns the join equates (rel_is_distinct_for's
        // query_is_distinct_for: its GROUP BY keys, DISTINCT outputs, or a single row).
        // (Its level's plan as the leaf, or a sub-select an IN made the right side of the
        // semi join: a grouping under its HAVING's filter.)
        let grouped = |p: &Plan| {
            let mut q = p;
            loop {
                match q {
                    Plan::Filter { input, .. } | Plan::Project { input, .. } | Plan::Sort { input, .. } => q = input,
                    Plan::Agg { sets: None, .. } | Plan::Distinct { on: None, .. } => return true,
                    _ => return false,
                }
            }
        };
        let sub = match &leaf.plan {
            Plan::Barrier { input, .. } => Some(&**input),
            p @ Plan::SetOp { .. } => Some(p),
            p if grouped(p) => Some(p),
            _ => None,
        };
        if leaf.scan.is_none()
            && let Some(input) = sub
        {
            let mut cols = Vec::new();
            for &c in restrict {
                // (Equal under a nondeterministic collation isn't the grouping's equal.)
                if matches!(&self.clauses[c].expr, Expr::Call(d, ..)
                    if d.coll.as_ref().is_some_and(|c| !c.deterministic))
                {
                    continue;
                }
                if let Some((a, b, al, bl)) = &self.clauses[c].eq {
                    for (x, xl, yl) in [(a, al, bl), (b, bl, al)] {
                        if *xl == inner
                            && *yl & inner == 0
                            && let Some(g) = key_col(x).filter(|&g| column(g))
                            && !crate::sql::binder::optimize::blank_trims(x)
                        {
                            cols.push(g - leaf.off);
                        }
                    }
                }
            }
            return distinct_for(input, &cols);
        }
        // (A pulled-up subquery's scan computing its PlaceHolderVars: through the
        // projection's columns.)
        let dummy_table = match &leaf.plan {
            Plan::Empty { info: Some(i), .. } => i.table.and_then(|o| self.pl.cat.table(o)),
            _ => None,
        };
        let (t, proj): (&std::sync::Arc<crate::catalog::Table>, Option<&Vec<Expr>>) = match (&leaf.scan, &leaf.plan) {
            (Some((s, _)), _) => (&s.table, None),
            // (A table found empty, its columns the table's: its unique indexes all the
            // same.)
            (None, Plan::Empty { .. }) if dummy_table.is_some() => (dummy_table.unwrap(), None),
            (None, Plan::Project { input, exprs }) => match &**input {
                Plan::Scan(s) => (&s.table, Some(exprs)),
                _ => return false,
            },
            // A partitioned table's members: its own unique indexes, which hold the
            // partition key (unique across the partitions), over its columns.
            (None, Plan::Append { inputs, inh: Some(_), .. }) => {
                let mut m: &Plan = match inputs.first() {
                    Some(m) => m,
                    None => return false,
                };
                while let Plan::Project { input, .. } | Plan::Filter { input, .. } = m {
                    m = input;
                }
                let Plan::Scan(ms) = m else { return false };
                match ms.table.inherits.first().and_then(|o| self.pl.cat.table(*o)) {
                    Some(p) if p.partkey.is_some() => (p, None),
                    _ => return false,
                }
            }
            _ => return false,
        };
        let mut cols = Vec::new();
        for &c in restrict {
            // (Equal under a nondeterministic collation the index's column doesn't have:
            // not the index's notion of equal, IndexCollMatchesExprColl.)
            let nondet = match &self.clauses[c].expr {
                Expr::Call(d, ..) => d.coll.as_ref().filter(|c| !c.deterministic).map(|c| c.name.clone()),
                _ => None,
            };
            if let Some((a, b, al, bl)) = &self.clauses[c].eq {
                for (x, xl, yl) in [(a, al, bl), (b, bl, al)] {
                    if *xl == inner
                        && *yl & inner == 0
                        && let Some(g) = key_col(x).filter(|&g| column(g))
                        && !crate::sql::binder::optimize::blank_trims(x)
                    {
                        let col = match proj {
                            None => g - leaf.off,
                            Some(ex) => match ex.get(g - leaf.off) {
                                Some(Expr::Col(j, _)) => *j,
                                _ => continue,
                            },
                        };
                        cols.push((col, nondet.clone()));
                    }
                }
            }
        }
        // (relation_has_unique_index_for: the relation's own `col = constant` restrictions
        // count too.)
        if let Some((_, rel)) = leaf.scan.as_ref().filter(|_| !restrict.is_empty()) {
            for k in 0..t.columns.len() {
                cols.extend(rel.quals.iter().filter_map(|q| Some((k, const_equality(q, k)?))));
            }
        }
        let cat = &self.pl.cat;
        cat.table_indexes(t)
            .iter()
            .chain(t.pkey_index.and_then(|o| cat.index(o)))
            .any(|ix| {
                let by = |c: &crate::catalog::IndexColumn, k: usize| {
                    let own = crate::sql::binder::optimize::key_column_collation(t, c);
                    cols.iter().any(|(i, under)| *i == k && (under.is_none() || *under == own))
                };
                cat.proves_unique(t, ix) && ix.columns.iter().all(|c| matches!(c.key, crate::catalog::IndexKey::Column(k) if by(c, k)))
            })
    }

    /// compute_semi_anti_join_factors. The match fraction is a semi join's selectivity
    /// when the join belongs to the group's semi / anti join (the right leaf its inner
    /// side, whichever way round this path has it).
    fn semi_factors(&self, jt: Jt, inner: usize, restrict: &[usize]) -> Semi {
        let i = &self.rels[inner];
        let semi = if self.general {
            self.cur_sj
                .filter(|&t| matches!(self.sjs[t].kind, JoinKind::Semi | JoinKind::Anti))
                .map(|t| {
                    let rs = self.sjs[t].syn_r;
                    match self.rels.iter().find(|r| r.set == rs) {
                        Some(r) => (r.set, r.rows),
                        None => (i.set, i.rows),
                    }
                })
        } else {
            matches!(self.kind, JoinKind::Semi | JoinKind::Anti).then(|| {
                let r = self.rels.iter().find(|r| r.set == 2).expect("the right leaf");
                (r.set, r.rows)
            })
        };
        let quals: Vec<usize> = restrict
            .iter()
            .copied()
            .filter(|&c| {
                !matches!(jt, Jt::Anti | Jt::RightAnti | Jt::Left | Jt::Right | Jt::Full)
                    || self.clauses[c].on
            })
            .collect();
        let mut jsel = 1.0;
        let mut nsel = 1.0;
        for &c in &quals {
            jsel *= self.clause_sel(&self.clauses[c], semi);
            nsel *= self.clause_sel(&self.clauses[c], None);
        }
        let avg = if jsel > 0.0 {
            (nsel * i.rows / jsel).max(1.0)
        } else {
            1.0
        };
        Semi {
            outer_match_frac: jsel,
            match_count: avg,
        }
    }

    /// add_paths_to_joinrel.
    fn add_paths(&mut self, ri: usize, outer: usize, inner: usize, jt: Jt, restrict: &[usize]) {
        self.add_paths_u(ri, outer, inner, jt, Uniq::No, restrict)
    }

    fn add_paths_u(
        &mut self,
        ri: usize,
        outer: usize,
        inner: usize,
        jt: Jt,
        uniq: Uniq,
        restrict: &[usize],
    ) {
        let (ex, merge, hash) = self.pair_setup(ri, outer, inner, jt, uniq, restrict);
        // (Right semi joins hash only; right and full joins merge on every clause.)
        // (select_mergejoin_clauses: constant clauses the executor checks itself, as for
        // FULL JOIN ON false.)
        let merge_ok = jt != Jt::RightSemi
            && !(matches!(jt, Jt::Full | Jt::Right | Jt::RightAnti)
                && merge.len()
                    != restrict
                        .iter()
                        .filter(|&&c| self.clauses[c].on && !matches!(self.clauses[c].expr, Expr::Const(..)))
                        .count());
        // (With merge joins off, PostgreSQL selects no merge clauses (but for a FULL JOIN):
        // match_unsorted_outer then tries no merge join, and costs none (mergejoinscansel's
        // probes of a column's actual end).)
        let merge_on = self.g.mergejoin || jt == Jt::Full;
        if merge_ok && merge_on && !merge.is_empty() {
            self.sort_inner_and_outer(ri, outer, inner, &merge, &ex);
        }
        if merge_ok {
            self.match_unsorted_outer(ri, outer, inner, if merge_on { &merge } else { &[] }, &ex);
        }
        if (self.g.hashjoin || jt == Jt::Full) && !hash.is_empty() {
            self.hash_inner_and_outer(ri, outer, inner, &hash, &ex);
        }
        // (Its partial paths come after the search, when a parallel plan could win: the
        // pair is noted for that pass, `partial_pass`.)
        if self.par.is_some() && uniq != Uniq::Outer && jt != Jt::RightSemi {
            self.partial_jobs.push(partial::Job {
                ri,
                outer,
                inner,
                jt,
                uniq,
                restrict: restrict.to_vec(),
                cur_sj: self.cur_sj,
                unique_of: None,
            });
        }
        if !self.fdw_rels.is_empty() {
            self.foreign_join_path(ri, outer, inner, jt, uniq, restrict);
        }
    }

    /// add_paths_to_joinrel's JoinPathExtraData for the pair, and its merge and hash
    /// clauses.
    fn pair_setup<'r>(
        &self,
        ri: usize,
        outer: usize,
        inner: usize,
        jt: Jt,
        uniq: Uniq,
        restrict: &'r [usize],
    ) -> (Extra<'r>, Sides, Sides) {
        let (oset, iset) = (self.rels[outer].set, self.rels[inner].set);
        let inner_unique = match (jt, uniq) {
            (Jt::Semi | Jt::Anti, _) => false,
            // (add_paths_to_joinrel's JOIN_UNIQUE_INNER: unique for the outer side only
            // when it has all of the semi join's minimal left side; a part of it may
            // meet several of the unique-ified rows.)
            (_, Uniq::Inner) => match self.cur_sj.filter(|_| self.general) {
                Some(t) => self.sjs[t].min_l & !oset == 0,
                None => true,
            },
            _ => self.inner_unique(iset, restrict),
        };
        let semi = (matches!(jt, Jt::Semi | Jt::Anti) || inner_unique)
            .then(|| self.semi_factors(jt, inner, restrict));
        let ex = Extra {
            jt,
            uniq,
            restrict,
            inner_unique,
            semi,
            rows: self.rels[ri].rows,
            width: self.rels[ri].width,
            set: oset | iset,
        };
        // The clauses usable to merge or hash: equalities with one side in each input.
        let sides: Sides = restrict
            .iter()
            .filter_map(|&c| {
                let cl = &self.clauses[c];
                if jt.is_outer() && (!cl.on || self.others_semi(jt, cl)) {
                    return None;
                }
                let (_, _, al, bl) = cl.eq.as_ref()?;
                if *al & !oset == 0 && *bl & !iset == 0 {
                    Some((c, true))
                } else if *al & !iset == 0 && *bl & !oset == 0 {
                    Some((c, false))
                } else {
                    None
                }
            })
            .collect();
        // (A semi or anti join merges on an expression of its side too: select_mergejoin_clauses.)
        let merge: Sides = sides
            .iter()
            .copied()
            .filter(|&(c, oa)| {
                let cl = &self.clauses[c];
                cl.mergeable && (oa || cl.commutes)
            })
            .collect();
        let hash: Sides = sides
            .iter()
            .copied()
            .filter(|&(c, oa)| self.clauses[c].hashable && (oa || self.clauses[c].commutes))
            .collect();
        (ex, merge, hash)
    }
}

impl Jt {
    fn is_outer(self) -> bool {
        matches!(self, Jt::Left | Jt::Right | Jt::Full | Jt::Anti | Jt::RightAnti)
    }
}

/// Item `p` is an IN's correlated sub-select of an aggregate that became an InitPlan's MIN or MAX
/// (`ANY_subquery` of no FROM): one row, a semi join with it an inner one.
fn one_row_any(mut p: &Plan) -> bool {
    while let Plan::Filter { input, .. } = p {
        p = input;
    }
    let Plan::Barrier { input, alias, .. } = p else { return false };
    let mut p: &Plan = input;
    while let Plan::Project { input, .. } = p {
        p = input;
    }
    alias == "ANY_subquery" && matches!(p, Plan::One)
}

/// Key `k` of a unique path, compared under its nondeterministic collation if it has one.
fn under(nondet: &[Option<String>], k: usize, e: Expr) -> Expr {
    match nondet.get(k) {
        Some(Some(name)) => Expr::Collate(Box::new(e), name.clone(), -1),
        _ => e,
    }
}

/// `col = constant` on column `col` of a scan's row, as its own type compares: the nondeterministic collation it compares under, if
/// it does.
fn const_equality(q: &Expr, col: usize) -> Option<Option<String>> {
    use crate::sql::binder::optimize::{blank_trims, pseudo_constant};
    let Expr::Call(d, args, _) = q else { return None };
    if d.name != "=" || args.len() != 2 {
        return None;
    }
    let by = |e: &Expr, k: &Expr| key_col(e) == Some(col) && pseudo_constant(k) && !blank_trims(e);
    (by(&args[0], &args[1]) || by(&args[1], &args[0])).then(|| d.coll.as_ref().filter(|c| !c.deterministic).map(|c| c.name.clone()))
}

// ── the three join methods ──

impl Search<'_, '_, '_> {
    /// build_join_pathkeys: the outer path's order, as far as it is still useful (to the
    /// rest of the search or the query).
    fn join_pathkeys(&self, jt: Jt, set: u32, outer_set: u32, outer_keys: &[GKey]) -> Keys {
        if matches!(jt, Jt::Full | Jt::Right) || outer_keys.is_empty() {
            return Keys::new();
        }
        let leaves = self.class_leaves();
        let mask = |ec: usize| leaves.get(&ec).map_or(0, |l| l.0);
        // (An outer side sorted by an expression has the class of the column a clause
        // equates it with; past an outer join's null-extended rows that is no order of
        // the column's: only classes with members on the outer side go on.)
        let outer_keys = if jt != Jt::Left {
            outer_keys
        } else {
            let n = outer_keys.iter().take_while(|k| mask(k.ec) & outer_set != 0).count();
            &outer_keys[..n]
        };
        // truncate_useless_pathkeys: as far as the ORDER BY or a later merge can use them.
        let q = self.qkeys();
        let ordering = outer_keys
            .iter()
            .zip(q.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let mut merging = 0;
        let merges = self.merge_leaves();
        for k in outer_keys {
            // (pathkeys_useful_for_merging: a class with members still to join, or a
            // mergeable clause between the rel and the rest on that class, as an outer
            // join's clause is.)
            let useful = mask(k.ec) & !set != 0
                || merges.get(&k.ec).is_some_and(|ls| ls.iter().any(|&l| l & set != 0 && l & !set != 0));
            let right_desc = q.iter().find(|x| x.ec == k.ec).is_some_and(|x| x.desc);
            if !useful || k.desc != right_desc {
                break;
            }
            merging += 1;
        }
        Keys::from_slice(&outer_keys[..ordering.max(merging)])
    }

    fn sort_inner_and_outer(
        &mut self,
        ri: usize,
        outer: usize,
        inner: usize,
        merge: &[(usize, bool)],
        ex: &Extra,
    ) {
        let (Some(op), Some(ip)) = (self.cheapest_total(outer), self.cheapest_total(inner)) else {
            return;
        };
        if op.req & self.rels[inner].set != 0 || ip.req & self.rels[outer].set != 0 {
            return;
        }
        let all = self.outer_keys_for_merge(merge, ex.set);
        for f in 0..all.len() {
            let mut okeys = all.clone();
            if f > 0 {
                let k = okeys.remove(f);
                okeys.insert(0, k);
            }
            let clauses = self.clauses_for_outer_keys(&okeys, merge);
            let ikeys = self.inner_keys_for(&clauses, &okeys);
            let pk = self.join_pathkeys(ex.jt, ex.set, op.set, &okeys);
            self.try_merge(ri, &op, &ip, &pk, &clauses, Some(&okeys), Some(&ikeys), ex);
        }
    }

    /// find_mergeclauses_for_outer_pathkeys: the clauses in the order of the outer keys.
    fn clauses_for_outer_keys(&self, okeys: &[GKey], merge: &[(usize, bool)]) -> Sides {
        let mut out = Sides::new();
        for k in okeys {
            let mut found = false;
            for &(c, oa) in merge {
                if self.clause_ecs(c, oa).0 == Some(k.ec) && !out.contains(&(c, oa)) {
                    if !self.classes_hold() && out.iter().any(|&d| self.sorted_apart((c, oa), d)) {
                        continue;
                    }
                    out.push((c, oa));
                    found = true;
                }
            }
            if !found {
                break;
            }
        }
        out
    }

    /// Whether two merge clauses read two members of one class on a side: each side is sorted
    /// by a class once, on one of them. Where the group's classes don't make its members equal
    /// in every row of the side (a group with outer joins: they hold where their clauses are
    /// checked), the other isn't sorted by, and its clause can be no merge clause besides the
    /// first: the join's filter.
    fn sorted_apart(&self, (c, ca): (usize, bool), (d, da): (usize, bool)) -> bool {
        let sides = |c: usize, oa: bool| {
            let (a, b, _, _) = self.clauses[c].eq.as_ref()?;
            Some(if oa { (key_operand(a), key_operand(b)) } else { (key_operand(b), key_operand(a)) })
        };
        let (Some((co, ci)), Some((dn, di))) = (sides(c, ca), sides(d, da)) else { return true };
        let ((coe, cie), (doe, die)) = (self.clause_ecs(c, ca), self.clause_ecs(d, da));
        (coe == doe && !co.same_as(dn)) || (cie == die && !ci.same_as(di))
    }

    /// Whether clause `c`, checked at outer join `jt`, is a semi join's own: that join's
    /// filter (RINFO_IS_PUSHED_DOWN), never its join clause.
    fn others_semi(&self, jt: Jt, c: &Clause) -> bool {
        matches!(jt, Jt::Left | Jt::Right | Jt::Full)
            && c.sj.is_some_and(|t| self.sjs.get(t).is_some_and(|j| j.kind == JoinKind::Semi))
    }

    /// make_inner_pathkeys_for_merge: per clause its inner side's class, in the direction
    /// of the outer key it matches (a class already listed is redundant).
    fn inner_keys_for(&self, clauses: &[(usize, bool)], okeys: &[GKey]) -> Keys {
        let mut out = Keys::new();
        for &(c, oa) in clauses {
            let (Some(oec), Some(iec)) = self.clause_ecs(c, oa) else {
                continue;
            };
            let ok = okeys.iter().find(|k| k.ec == oec);
            let k = GKey {
                ec: iec,
                desc: ok.is_some_and(|k| k.desc),
                nulls_first: ok.is_some_and(|k| k.nulls_first),
                op: ok.and_then(|k| k.op),
            };
            if !out.iter().any(|x| x.ec == k.ec) {
                out.push(k);
            }
        }
        out
    }

    /// select_outer_pathkeys_for_merge: the merge clauses' outer classes, the query's
    /// order first when it is all of them (or they are a prefix of it), then the rest by
    /// how many later joins they may still serve, ascending.
    fn outer_keys_for_merge(&self, merge: &[(usize, bool)], set: u32) -> Keys {
        if merge.is_empty() {
            return Keys::new();
        }
        let leaves = self.class_leaves();
        let mut ecs: smallvec::SmallVec<[(usize, i64); 4]> = smallvec::SmallVec::new();
        for &(c, oa) in merge {
            let Some(ec) = self.clause_ecs(c, oa).0 else { continue };
            if ecs.iter().any(|(e, _)| *e == ec) {
                continue;
            }
            let score = leaves.get(&ec).map_or(0, |l| l.1.iter().filter(|&&h| (1u32 << h) & set == 0).count()) as i64;
            ecs.push((ec, score));
        }
        if ecs.is_empty() {
            return Keys::new();
        }
        let mut out = Keys::new();
        let q = self.qkeys();
        if !q.is_empty() {
            let matches = q.iter().take_while(|k| ecs.iter().any(|(e, _)| *e == k.ec)).count();
            if matches == q.len() {
                for k in q.iter() {
                    if let Some(x) = ecs.iter_mut().find(|(e, _)| *e == k.ec) {
                        x.1 = -1;
                    }
                }
                out = Keys::from_slice(&q);
            } else if matches == merge.len() {
                return Keys::from_slice(&q[..matches]);
            }
        }
        loop {
            let mut best = 0;
            for j in 1..ecs.len() {
                if ecs[j].1 > ecs[best].1 {
                    best = j;
                }
            }
            if ecs[best].1 < 0 {
                break;
            }
            ecs[best].1 = -1;
            out.push(GKey {
                ec: ecs[best].0,
                desc: false,
                nulls_first: false,
                op: None,
            });
        }
        out
    }

    fn match_unsorted_outer(
        &mut self,
        ri: usize,
        outer: usize,
        inner: usize,
        merge: &[(usize, bool)],
        ex: &Extra,
    ) {
        let (nest_ok, useall) = match ex.jt {
            Jt::Inner | Jt::Left | Jt::Semi | Jt::Anti => (true, false),
            Jt::Right | Jt::Full | Jt::RightAnti => (false, true),
            Jt::RightSemi => return,
        };
        let inner_total = cheapest_of(&self.rels[inner].paths, false).cloned();
        // (The inner relation's cheapest_total_path, its least parameterized one when it has
        // lateral_relids, materialized unless the outer side parameterizes it.)
        let mat_src = inner_total.clone().or_else(|| {
            let oset = self.rels[outer].set;
            self.cheapest_total(inner).filter(|p| p.req != 0 && p.req & oset == 0 && self.lateral_relids(p.set) != 0)
        });
        let matpath = match &mat_src {
            Some(p)
                if nest_ok
                    && ex.uniq != Uniq::Inner
                    && self.g.material
                    && !p.input().kind.materializes() =>
            {
                let m = joins::material(&p.input(), &self.g);
                Some(Rc::new(JP {
                    node: JNode::Material(p.clone()),
                    rows: m.rows,
                    startup: m.startup,
                    total: m.total,
                    width: p.width,
                    disabled: m.disabled,
                    keys: p.keys.clone(),
                    req: p.req,
                    set: p.set,
                }))
            }
            _ => None,
        };
        let inner_params: smallvec::SmallVec<[Rc<JP>; 8]> = inner_total
            .iter()
            .cloned()
            .chain(
                self.rels[inner]
                    .param
                    .iter()
                    // (Or parameterized by others too: a parameterized join path's inner
                    // side, which try_nestloop keeps or not.)
                    .filter(|_| ex.uniq != Uniq::Inner)
                    .cloned(),
            )
            .collect();
        // (In a group with outer joins, parameterized outer paths too: the join path is
        // parameterized by what they read, when an outer join above allows it.)
        if self.general && matches!(ex.jt, Jt::Inner | Jt::Left) {
            let iset = self.rels[inner].set;
            let pouter: Vec<Rc<JP>> = self.rels[outer]
                .param
                .iter()
                .filter(|p| p.req & iset == 0)
                .cloned()
                .collect();
            for op in &pouter {
                for ip in &inner_params {
                    self.try_nestloop(ri, op, ip, &[], ex);
                }
                if let Some(m) = &matpath {
                    self.try_nestloop(ri, op, m, &[], ex);
                }
            }
        }
        // (The outer relation's paths one by one: the join's paths go to another relation.)
        for oi in 0..self.rels[outer].paths.len() {
            let op = &self.rels[outer].paths[oi].clone();
            if op.req != 0 {
                continue;
            }
            let pk = self.join_pathkeys(ex.jt, ex.set, op.set, &op.keys);
            if nest_ok {
                for ip in &inner_params {
                    self.try_nestloop(ri, op, ip, &pk, ex);
                    // A Memoize over a parameterized inner path may make it cheaper.
                    if let Some(m) = self.memoize_path(outer, op, ip, ex) {
                        self.try_nestloop(ri, op, &Rc::new(m), &pk, ex);
                    }
                }
                if let Some(m) = &matpath {
                    self.try_nestloop(ri, op, m, &pk, ex);
                }
            }
            // (A unique-ified outer side: nested loops only.)
            if ex.uniq == Uniq::Outer {
                continue;
            }
            let Some(it) = &inner_total else { continue };
            // generate_mergejoin_paths: a presorted outer side.
            let clauses = self.clauses_for_outer_keys(&op.keys, merge);
            // (A FULL JOIN on constants only: a merge join with no merge clauses.)
            let keyless = ex.jt == Jt::Full && merge.is_empty();
            if (clauses.is_empty() && !keyless) || (useall && clauses.len() != merge.len()) {
                continue;
            }
            let ikeys = self.inner_keys_for(&clauses, &op.keys);
            self.try_merge(ri, op, it, &pk, &clauses, None, Some(&ikeys), ex);
            // (A unique-ified inner side is that one path, sorted.)
            if ex.uniq == Uniq::Inner {
                continue;
            }
            // Inner paths already in (a prefix of) that order.
            let mut cheapest_total: Option<Rc<JP>> = it
                .keys
                .starts_with(&ikeys)
                .then(|| it.clone());
            let mut cheapest_startup = cheapest_total.clone();
            for n in (1..=ikeys.len()).rev() {
                let trial = &ikeys[..n];
                // (The clauses of the first n keys, for either path.)
                let cl = &clauses[..n.min(clauses.len())];
                let best = |s: &Self, by_startup: bool| {
                    s.rels[inner]
                        .paths
                        .iter()
                        .filter(|p| p.req == 0 && p.keys.starts_with(trial))
                        .fold(None::<&Rc<JP>>, |b, p| match b {
                            Some(b) if !cheaper(p, b, by_startup) => Some(b),
                            _ => Some(p),
                        })
                        .cloned()
                };
                if let Some(c) = best(self, false)
                    && cheapest_total.as_ref().is_none_or(|b| cheaper(&c, b, false))
                {
                    self.try_merge(ri, op, &c, &pk, cl, None, None, ex);
                    cheapest_total = Some(c);
                }
                if let Some(c) = best(self, true)
                    && cheapest_startup.as_ref().is_none_or(|b| cheaper(&c, b, true))
                {
                    let same = cheapest_total
                        .as_ref()
                        .is_some_and(|t| t.total == c.total && t.startup == c.startup);
                    if !same {
                        self.try_merge(ri, op, &c, &pk, cl, None, None, ex);
                    }
                    cheapest_startup = Some(c);
                }
                if useall {
                    break;
                }
            }
        }
    }

    fn hash_inner_and_outer(
        &mut self,
        ri: usize,
        outer: usize,
        inner: usize,
        hash: &[(usize, bool)],
        ex: &Extra,
    ) {
        // (A relation with LATERAL references has only parameterized paths: its
        // cheapest_total_path is the least parameterized one, set_cheapest.)
        let (Some(ot), Some(it)) = (self.cheapest_total(outer), self.cheapest_total(inner)) else {
            return;
        };
        let (oset, iset) = (self.rels[outer].set, self.rels[inner].set);
        if ot.req & iset != 0 || it.req & oset != 0 {
            return;
        }
        let os = cheapest_of(&self.rels[outer].paths, true).cloned();
        if let Some(os) = &os {
            self.try_hash(ri, os, &it, hash, ex);
        }
        // Each of the outer side's cheapest_parameterized_paths with each of the inner
        // side's (a pair parameterized by relations outside the join only when those may
        // parameterize it: param_source_rels).
        // (set_cheapest's cheapest_parameterized_paths of each side: the cheapest
        // unparameterized path, then the parameterized ones; by place, the lists not copied.)
        let on = self.rels[outer].param.len();
        let inn = self.rels[inner].param.len();
        let ot0 = cheapest_of(&self.rels[outer].paths, false).cloned();
        let it0 = cheapest_of(&self.rels[inner].paths, false).cloned();
        for oi in 0..=on {
            let op = match oi {
                0 => match &ot0 {
                    Some(p) => p.clone(),
                    None => continue,
                },
                _ => self.rels[outer].param[oi - 1].clone(),
            };
            let op = &op;
            if op.req & iset != 0 {
                continue;
            }
            for ii in 0..=inn {
                let ip = match ii {
                    0 => match &it0 {
                        Some(p) => p.clone(),
                        None => continue,
                    },
                    _ => self.rels[inner].param[ii - 1].clone(),
                };
                let ip = &ip;
                if ip.req & oset != 0 {
                    continue;
                }
                let tried = os.as_ref().is_some_and(|os| {
                    os.req == 0 && op.req == 0 && os.total == op.total && os.startup == op.startup
                }) && ip.req == it.req
                    && ip.total == it.total;
                if tried {
                    continue;
                }
                self.try_hash(ri, op, ip, hash, ex);
            }
        }
    }

    /// set_cheapest's cheapest_total_path: the cheapest unparameterized path, else (a
    /// relation with LATERAL references) the parameterized path with the fewest required
    /// relations, the cheapest of those.
    fn cheapest_total(&self, r: usize) -> Option<Rc<JP>> {
        if let Some(p) = cheapest_of(&self.rels[r].paths, false) {
            return Some(p.clone());
        }
        self.rels[r]
            .param
            .iter()
            .min_by(|a, b| {
                a.req
                    .count_ones()
                    .cmp(&b.req.count_ones())
                    .then(a.disabled.cmp(&b.disabled))
                    .then(a.total.total_cmp(&b.total))
            })
            .cloned()
    }

    /// get_memoize_path: a Memoize over parameterized inner path `ip` (cached on the
    /// outer values its join clauses read), when its parameters can be hashed.
    fn memoize_path(&self, outer: usize, op: &JP, ip: &JP, ex: &Extra) -> Option<JP> {
        if !self.g.memoize || self.rels[outer].rows < 2.0 || ip.req == 0 {
            return None;
        }
        // A LATERAL item: cached by the values it reads, compared as bytes.
        if let JNode::Opaque { params, leaf, .. } = &ip.node
            && !params.is_empty()
        {
            if params.iter().any(|e| e.is_volatile() || !memo_hashable(&e.ty())) {
                return None;
            }
            if lateral_join_leaf(&self.leaves[*leaf].plan) {
                return None;
            }
            let keys = super::lateral_memo_keys(&self.leaves[*leaf].plan, params);
            let sub = ip.input();
            let calls = costs::clamp_rows(op.rows);
            let (ndistinct, key_width) = self.memo_groups(&keys, calls);
            let rescan = joins::memoize_rescan(&sub, calls, ndistinct, key_width, &self.g);
            return Some(JP {
                node: JNode::Memoize {
                    input: Rc::new(ip.clone()),
                    keys,
                    binary: true,
                    singlerow: false,
                    rescan,
                },
                rows: ip.rows,
                startup: ip.startup + CPU_TUPLE_COST,
                total: ip.total + CPU_TUPLE_COST,
                width: ip.width,
                disabled: ip.disabled,
                keys: ip.keys.clone(),
                req: ip.req,
                set: ip.set,
            });
        }
        // (A parameterized scan, or an append relation's members scanned so.)
        let (JNode::Scan { enforced, .. } | JNode::Append { enforced, .. }) = &ip.node else {
            return None;
        };
        if enforced.is_empty() {
            return None;
        }
        if !ex.inner_unique && matches!(ex.jt, Jt::Semi | Jt::Anti) {
            return None;
        }
        // A unique inner side caches single rows: only if every join clause is a
        // parameter of the inner path.
        if ex.inner_unique && ex.restrict.iter().any(|c| !enforced.contains(c)) {
            return None;
        }
        let leaves_of = |e: &Expr| -> u32 { self.leaves_of(e) };
        let mut keys: Vec<Expr> = Vec::new();
        let mut binary = false;
        for &c in enforced {
            let cl = &self.clauses[c];
            // (contain_volatile_functions: a SubPlan by its arguments, as param_paths has
            // it, so a clause over a sub-select caches by the sub-select's value.)
            if crate::sql::explain::expr_volatile_deep(&cl.expr) {
                return None;
            }
            // paraminfo_get_equal_hashops: the clause's outer side, hashable. (One whose value
            // comes from a nested loop further up has no side in this outer relation: nothing
            // to cache by, clause_sides_match_join.)
            let sides = |x: u32, y: u32| x & !op.set == 0 && y & !ip.set == 0;
            let outer_side = match &cl.eq {
                Some((a, _, al, bl)) if sides(*al, *bl) => a.clone(),
                Some((_, b, al, bl)) if sides(*bl, *al) => b.clone(),
                Some(_) => return None,
                None => match &cl.expr {
                    Expr::Call(_, args, _) if args.len() == 2 => {
                        let (la, lb) = (leaves_of(&args[0]), leaves_of(&args[1]));
                        if la != 0 && la & !op.set == 0 && lb & op.set == 0 {
                            args[0].clone()
                        } else if lb != 0 && lb & !op.set == 0 && la & op.set == 0 {
                            args[1].clone()
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                },
            };
            if !memo_hashable(&outer_side.ty()) {
                return None;
            }
            let hj = pg_hashjoinable(&outer_side.ty());
            if !keys.iter().any(|k| k.same_as(&outer_side)) {
                keys.push(outer_side);
            }
            // A join operator that doesn't hash may tell apart what hashing can't.
            if !(cl.eq.is_some() && hj) {
                binary = true;
            }
        }
        let sub = ip.input();
        let calls = costs::clamp_rows(op.rows);
        let (ndistinct, key_width) = self.memo_groups(&keys, calls);
        let rescan = joins::memoize_rescan(&sub, calls, ndistinct, key_width, &self.g);
        Some(JP {
            node: JNode::Memoize {
                input: Rc::new(ip.clone()),
                keys,
                binary,
                singlerow: ex.inner_unique,
                rescan,
            },
            rows: ip.rows,
            startup: ip.startup + CPU_TUPLE_COST,
            total: ip.total + CPU_TUPLE_COST,
            width: ip.width,
            disabled: ip.disabled,
            keys: ip.keys.clone(),
            req: ip.req,
            set: ip.set,
        })
    }

    /// estimate_num_groups over a Memoize's keys for `rows` calls (None: it used a
    /// default), and the keys' widths.
    fn memo_groups(&self, keys: &[Expr], rows: f64) -> (Option<f64>, f64) {
        let mut width = 0.0;
        // The group variables: a column, or the columns an expression reads.
        let mut vars: Vec<usize> = Vec::new();
        for k in keys {
            match key_col(k).filter(|&g| self.phv(g).is_none()) {
                Some(g) => {
                    let l = self.leaf_of[g];
                    width += self.leaves[l].cols[g - self.leaves[l].off].0 as f64;
                    if !vars.contains(&g) {
                        vars.push(g);
                    }
                }
                None => {
                    width += costs::type_width(&k.ty()) as f64;
                    for g in k.columns() {
                        if !vars.contains(&g) {
                            vars.push(g);
                        }
                    }
                }
            }
        }
        // (A column of a FROM item that isn't a table scan, a subquery's output: its
        // relation is the item, examine_variable's vardata->rel.)
        let vs: Vec<_> = vars
            .into_iter()
            .map(|g| {
                let l = self.leaf_of[g];
                let leaf = &self.leaves[l];
                let opaque = leaf.scan.is_none() && leaf.members.is_none() && self.phv(g).is_none();
                (self.var_of(g), opaque.then(|| ((1u64 << 40) | l as u64, costs::clamp_rows(leaf.rows))))
            })
            .collect();
        (joins::memo_ndistinct_keyed(&self.pl.cat, &vs, rows), width)
    }

    /// get_joinrel_parampathinfo: the clauses a join path parameterized by `req_all` (beyond
    /// the join's own restriction list `quals`) checks: the join clauses movable into the
    /// join given those relations, and an equivalence class's clause between the
    /// parameters and the outer side when the inner path enforces the class's clause.
    #[allow(clippy::too_many_arguments)]
    fn param_clauses(
        &self,
        set: u32,
        req_all: u32,
        op: &JP,
        ip: &JP,
        star: bool,
        enforced: &[usize],
        quals: &mut Ids,
    ) {
        // get_joinrel_parampathinfo's equivalence classes: a class's clause between the
        // parameters and the join that the inner path enforces is replaced by one between
        // the parameters and the outer side's member (else nothing would equate those).
        {
            let members = self.ec_members();
            let in_set = |g: usize, s: u32| (1u32 << self.m_leaf(g)) & s != 0;
            let mut ecs: Vec<usize> = Vec::new();
            for &g in members.iter() {
                if !ecs.contains(&self.m_ec(g)) {
                    ecs.push(self.m_ec(g));
                }
            }
            for e in ecs {
                let first = |s: u32| self.first_member(&members, e, s);
                let (Some(x), Some(y)) = (first(req_all), first(set)) else { continue };
                if !in_set(y, ip.set) {
                    // (The class's clause between the parameters and the join's member: on
                    // the outer side it is no clause the inner path enforces, and this join
                    // checks it unless the outer path takes it, parameterized by them
                    // (join_clause_is_movable_into).)
                    if (1u32 << self.m_leaf(x)) & op.req == 0
                        && let Some(j) = (0..self.clauses.len()).find(|&j| self.equates(&self.clauses[j], x, y))
                        && !quals.contains(&j)
                        && !enforced.contains(&j)
                    {
                        quals.push(j);
                        if self.kind == JoinKind::Inner && self.ec_mode() {
                            self.note_derived(x, y, true);
                        }
                    }
                    continue;
                }
                let Some(z) = first(op.set) else { continue };
                let found = (0..self.clauses.len()).find(|&j| self.equates(&self.clauses[j], x, z));
                if let Some(j) = found
                    && !quals.contains(&j)
                    && !enforced.contains(&j)
                {
                    quals.push(j);
                    // (generate_join_implied_equalities_for_ecs makes it the parameters'
                    // member first, unless it was made before.)
                    if self.kind == JoinKind::Inner && self.ec_mode() {
                        self.note_derived(x, z, true);
                    }
                }
            }
        }
        // (A join path parameterized by an outer join's left side checks the join clauses
        // movable into it from there: get_joinrel_parampathinfo.)
        // (Not one of a class with a semi join's right side made in it: that side's columns
        // aren't in its rows, and the class's equality with the left side's is checked.)
        if !star {
            let unseen = semi_hidden(op) | semi_hidden(ip);
            for (ci, c) in self.clauses.iter().enumerate() {
                if quals.contains(&ci)
                    || enforced.contains(&ci)
                    || c.leaves & unseen != 0 && self.clause_ec(c).is_some()
                    || c.leaves & !(set | req_all) != 0
                    || c.leaves & req_all == 0
                    || c.leaves & set == 0
                    || c.expr.is_volatile()
                    || (0..self.leaves.len())
                        .filter(|l| c.leaves & set & (1u32 << l) != 0)
                        .any(|l| !self.movable_to(ci, l))
                {
                    continue;
                }
                quals.push(ci);
            }
        }
    }

    fn try_nestloop(&mut self, ri: usize, op: &Rc<JP>, ip: &Rc<JP>, keys: &[GKey], ex: &Extra) {
        self.try_nestloop_w(ri, op, ip, keys, ex, None)
    }

    /// try_nestloop_path, or with `part` (the outer side's workers: `op` is a partial path)
    /// try_partial_nestloop_path.
    fn try_nestloop_w(&mut self, ri: usize, op: &Rc<JP>, ip: &Rc<JP>, keys: &[GKey], ex: &Extra, part: Option<usize>) {
        // An inner (or outer) path parameterized by more than the join: a join path itself
        // parameterized by the rest. Either an inner join's nested loop with the outer side
        // plain (allow_star_schema_join), or, in a group with outer joins, one parameterized
        // by relations an outer join above has on its left (param_source_rels).
        let req_all = (ip.req | op.req) & !ex.set;
        let param_join = req_all != 0;
        // (allow_star_schema_join: the outer side gives some of the inner side's
        // parameters, not all.)
        let star = ex.jt == Jt::Inner
            && op.req == 0
            && !self.general
            && ip.req & op.set != 0
            && matches!(ip.node, JNode::Scan { .. } | JNode::Join { .. });
        let sourced = param_join
            && self.general
            && matches!(ex.jt, Jt::Inner | Jt::Left)
            && op.req & ip.set == 0
            && req_all & self.param_source_rels(ex.set) != 0;
        if param_join && !(star || sourced) {
            return;
        }
        if !param_join && op.req != 0 {
            return;
        }
        // (A partial path is never parameterized: the inner side's parameters all come from
        // the outer side.)
        if part.is_some() && param_join {
            return;
        }
        // (Nor can an outer side give a column of a semi join's right side inside it.)
        // (By the path: a semi join of part of its syntactic left side, its min_lefthand,
        // leaves the rest to join above it, which an equivalence class may parameterize
        // by the right side's member (Hibernate's EXISTS over a join of three tables); a
        // unique-ified right side, joined as an inner join, returns its columns.)
        if ip.req & op.set != 0 && {
            let hid = semi_hidden(op);
            hid != 0
                && self
                    .outer_params(ip)
                    .iter()
                    .flat_map(Expr::columns)
                    .filter_map(|g| self.leaf_of.get(g).copied())
                    .any(|l| l < self.leaves.len() && hid >> l & 1 == 1)
        } {
            return;
        }
        // (`hidden` is of a semi or anti join's right side: without one, nothing to look for.)
        if ip.req & op.set != 0
            && self.sjs.iter().any(|s| matches!(s.kind, JoinKind::Semi | JoinKind::Anti))
            && self
                .outer_params(ip)
                .iter()
                .flat_map(Expr::columns)
                .filter_map(|g| self.leaf_of.get(g).copied())
                .any(|l| l < self.leaves.len() && op.set >> l & 1 == 1 && self.hidden(l, op.set))
        {
            return;
        }
        // (A unique-ified outer side returns its reltarget: the inner side's parameters
        // from it must be among those columns.)
        if let JNode::Unique { cols, .. } = &op.node
            && ip.req & op.set != 0
            && self
                .outer_params(ip)
                .iter()
                .flat_map(Expr::columns)
                .any(|g| self.leaves_of(&Expr::Col(g, DataType::Unknown)) & op.set != 0 && !cols.contains(&g))
        {
            return;
        }
        // (Postgres 18 has no have_dangerous_phv: a PlaceHolderVar the inner side reads as a
        // parameter whose relations the outer side has some of is added to the outer plan's
        // target list, computed over the outer side and the values its own parameterization
        // brings (create_nestloop_plan, identify_current_nestloop_params). One needing
        // relations neither gives isn't planned here. (The parameterization is the join
        // path's, PATH_REQ_OUTER of the nested loop: what the outer side's comes to plus what
        // the inner side needs from outside the join.)
        if param_join
            && self.phvs.iter().any(|p| {
                p.eval_at & !ip.req == 0 && p.eval_at & op.set != 0 && p.eval_at & !(op.set | op.req | req_all) != 0
            })
        {
            return;
        }
        // (The clauses the two inputs' scans enforce: read where they are, one list made of
        // them only for a parameterized join's own clauses.)
        let (ei, eo) = (enforced_of(ip.memoized()), enforced_of(op));
        // (An equivalence class's clause with a member this join first makes whole, one
        // reading both sides (a PlaceHolderVar evaluated over relations of each): its
        // instance here is generate_join_implied_equalities' new_members clause, not marked
        // redundant (no parent_ec), so not the one a parameterized path below enforces.)
        // (PlaceHolderVars aren't class members here: an inner join's equality of one with
        // a column is taken as the class's clause it would be.)
        let split = |c: usize| {
            let cl = &self.clauses[c];
            !cl.on
                && cl.sj.is_none()
                && cl.eq.as_ref().is_some_and(|(a, b, la, lb)| {
                    [(a, *la), (b, *lb)].iter().any(|(e, m)| {
                        m & op.set != 0
                            && m & ip.set != 0
                            && (key_col(e).is_some_and(|g| self.phv(g).is_some())
                                // (Or an expression member reading relations of each side,
                                // `(a.x + b.y) = t.z`: one of the class's new_members here.)
                                || cl.ecable && key_col(e).is_none())
                    })
                })
        };
        let mut quals: Ids = ex
            .restrict
            .iter()
            .copied()
            .filter(|&c| !(ei.contains(&c) || eo.contains(&c)) || split(c))
            .collect();
        if param_join {
            let mut enforced = Ids::from_slice(ei);
            enforced.extend_from_slice(eo);
            self.param_clauses(ex.set, req_all, op, ip, star, &enforced, &mut quals);
        }
        let full = (1u32 << self.leaves.len()) - 1;
        let post = if ex.set == full { self.post } else { 0.0 };
        let qc: f64 = quals.iter().map(|&c| self.clauses[c].cost).sum::<f64>() + post;
        let indexed = ip.req != 0 && quals.is_empty() && !(ei.is_empty() && eo.is_empty()) && index_takes_joins(ip);
        let mut inner = ip.input();
        if indexed {
            inner.kind = InKind::IndexedJoin;
        }
        // (A parameterized join's rows: the outer side's times the inner's, as the
        // parameters restrict it, times the join's other clauses.)
        let rows = if param_join {
            let sel: f64 = quals.iter().map(|&q| self.clause_sel(&self.clauses[q], None)).product();
            self.ppi_rows(ex.set, req_all, costs::clamp_rows(op.rows * ip.rows * sel).min(ex.rows))
        } else {
            ex.rows
        };
        let c = joins::nestloop(
            ex.jt,
            &op.input(),
            &inner,
            ex.inner_unique,
            ex.semi,
            rows,
            QualCost {
                startup: 0.0,
                per_tuple: qc,
            },
            &self.g,
        );
        // (add_path would turn it away: not made.)
        let nkeys: &[GKey] = if param_join { &[] } else { keys };
        let nrows = if param_join { rows } else { ex.rows };
        if part.is_none() && !self.would_add_join(ri, if param_join { req_all } else { 0 }, &c, nrows, nkeys) {
            return;
        }
        let enf = join_enforced(op, ip, if param_join { req_all } else { 0 }, &quals);
        if param_join {
            let req = req_all;
            let jp = JP {
                node: JNode::Join {
                    method: JoinMethod::NestLoop,
                    jt: ex.jt,
                    outer: op.clone(),
                    inner: ip.clone(),
                    quals: quals.into_vec(),
                    keys: Vec::new(),
                    outer_sort: None,
                    inner_sort: None,
                    material: matches!(ip.node, JNode::Material(_)),
                    inner_unique: ex.inner_unique,
                    semi: ex.semi,
                    indexed,
                    scansel: None,
                    rows,
                    batches: 1,
                    bucket: None,
                    enforced: enf,
                },
                rows,
                startup: c.startup,
                total: c.total,
                width: ex.width,
                disabled: c.disabled,
                keys: Vec::new(),
                req,
                set: ex.set,
            };
            self.add_join_path(ri, jp);
            return;
        }
        let jp = JP {
            node: JNode::Join {
                method: JoinMethod::NestLoop,
                jt: ex.jt,
                outer: op.clone(),
                inner: ip.clone(),
                quals: quals.into_vec(),
                keys: Vec::new(),
                outer_sort: None,
                inner_sort: None,
                material: matches!(ip.node, JNode::Material(_)),
                inner_unique: ex.inner_unique,
                semi: ex.semi,
                indexed,
                scansel: None,
                rows: ex.rows,
                batches: 1,
                bucket: None,
                enforced: enf,
            },
            rows: ex.rows,
            startup: c.startup,
            total: c.total,
            width: ex.width,
            disabled: c.disabled,
            keys: keys.to_vec(),
            req: 0,
            set: ex.set,
        };
        if let Some(w) = part {
            self.add_partial(ri, jp, w);
            return;
        }
        let startup = self.startup;
        add_jpath(&mut self.rels[ri].paths, jp, startup);
    }

    fn try_hash(&mut self, ri: usize, op: &Rc<JP>, ip: &Rc<JP>, hash: &[(usize, bool)], ex: &Extra) {
        self.try_hash_w(ri, op, ip, hash, ex, None)
    }

    /// try_hashjoin_path, or with `part` (the outer side's workers, and the inner side's
    /// for a Parallel Hash over its partial path) try_partial_hashjoin_path.
    fn try_hash_w(
        &mut self,
        ri: usize,
        op: &Rc<JP>,
        ip: &Rc<JP>,
        hash: &[(usize, bool)],
        ex: &Extra,
        part: Option<(usize, Option<usize>)>,
    ) {
        let keys: Ids = hash.iter().map(|h| h.0).collect();
        let mut quals: Ids = ex
            .restrict
            .iter()
            .copied()
            .filter(|c| !keys.contains(c))
            .collect();
        let Some((req, prows)) = self.nonnest_param(op, ip, ex, &mut quals, &keys) else {
            return;
        };
        if part.is_some() && req != 0 {
            return;
        }
        // (A Parallel Hash's shared table: the inner side's rows over all its processes.)
        let shared = match (part, &self.par) {
            (Some((ow, Some(iw))), Some(par)) => Some((ip.rows * par.cfg.divisor(iw), ow)),
            _ => None,
        };
        let (nb, nbatch) = match shared {
            Some((total, ow)) => joins::parallel_hash_table_size(total, ip.width, &self.g, ow),
            None => joins::hash_table_size(ip.rows, ip.width, &self.g),
        };
        let vb = nb as f64 * nbatch as f64;
        let mut bucket = (1.0_f64, 1.0_f64);
        let mut inner_sel = 1.0;
        for &(c, _) in hash {
            inner_sel *= self.clause_sel(&self.clauses[c], None);
        }
        // estimate_multivariate_bucketsize: the inner keys of one relation with
        // statistics objects first, by their n-distinct coefficients.
        let inner_var = |c: usize, outer_is_a: bool| {
            let (a, b, _, _) = self.clauses[c].eq.as_ref().unwrap();
            self.join_var(if outer_is_a { b } else { a })
        };
        let mut others = Sides::new();
        if hash.len() > 1 {
            let cat = &self.pl.cat;
            let mut groups: Vec<(u32, Vec<(usize, bool)>, Vec<crate::sql::extstat::GroupVar>)> =
                Vec::new();
            for &(c, o) in hash {
                let jv = inner_var(c, o);
                match jv.var {
                    Some(v) if cat.statistics.values().any(|s| s.table == v.table.oid) => {
                        let gv = crate::sql::extstat::GroupVar::of(cat, &v);
                        match groups.iter_mut().find(|g| g.0 == v.table.oid) {
                            Some(g) => {
                                g.1.push((c, o));
                                g.2.push(gv);
                            }
                            None => groups.push((v.table.oid, vec![(c, o)], vec![gv])),
                        }
                    }
                    _ => others.push((c, o)),
                }
            }
            let mut nd: f64 = 1.0;
            for (_, cs, vars) in groups {
                let (d, left) = crate::sql::extstat::bucket_ndistinct(self.pl.ctx, vars);
                nd = nd.max(d);
                others.extend(left.into_iter().map(|i| cs[i]));
            }
            bucket.0 = 1.0 / nd;
        } else {
            others = Sides::from_slice(hash);
        }
        // final_cost_hashjoin runs for a path add_path_precheck lets through
        // (try_hashjoin_path, try_partial_hashjoin_path): only such a path leaves its
        // clauses' bucket statistics behind. (A unique-ified inner side reads none.)
        let unique_inner = matches!(ip.node, JNode::Unique { .. });
        let fills = !unique_inner && {
            let c0 = joins::hashjoin_initial(&op.input(), &ip.input(), keys.len(), shared, &self.g);
            match part {
                Some(_) => self.partial_precheck(ri, &c0),
                None => self.precheck(ri, &c0, req),
            }
        };
        let mut carried = false;
        if unique_inner {
            others.clear();
        }
        for &(c, outer_is_a) in &others {
            let bkey = (c, outer_is_a, vb.to_bits());
            let known = self.memo.buckets.borrow().get(&bkey).copied().filter(|_| self.memo.on.get());
            let fresh = known.unwrap_or_else(|| {
                let jv = inner_var(c, outer_is_a);
                match (&jv.var, jv.distinct.filter(|d| *d >= 1.0)) {
                    // (A unique column (a single grouping key): as many values as rows.)
                    (Some(_), Some(d)) => (0.0, if d > vb { 1.0 / vb } else { 1.0 / d }),
                    // (A known distinct count, as of a unique ctid: estimate_hash_bucket_stats
                    // without statistics.)
                    (None, Some(d)) => (0.0, if d > vb { 1.0 / vb } else { 1.0 / d }),
                    (None, None) => (0.0, 0.1_f64.max(1.0 / vb)),
                    (Some(_), None) => joins::bucket_stats(&self.pl.cat, jv.var.as_ref(), jv.rel_rows, vb),
                }
            });
            if known.is_none() && self.memo.on.get() {
                self.memo.buckets.borrow_mut().insert(bkey, fresh);
            }
            let kept = self.buckets.borrow().get(&(c, outer_is_a)).copied();
            let (mcv, bs) = kept.unwrap_or_else(|| {
                if fills {
                    self.buckets.borrow_mut().insert((c, outer_is_a), fresh);
                }
                fresh
            });
            carried |= (mcv, bs) != fresh;
            bucket.0 = bucket.0.min(bs);
            bucket.1 = bucket.1.min(mcv);
        }
        let info = joins::HashInfo {
            nclauses: keys.len(),
            hash_quals: QualCost {
                startup: 0.0,
                per_tuple: keys.iter().map(|&c| self.clauses[c].cost).sum(),
            },
            other_quals: QualCost {
                startup: 0.0,
                per_tuple: quals.iter().map(|&c| self.clauses[c].cost).sum::<f64>()
                    + if ex.set == (1u32 << self.leaves.len()) - 1 { self.post } else { 0.0 },
            },
            // (A unique-ified inner side: one row per bucket.)
            bucket: (!unique_inner).then_some(bucket),
            hash_tuples: costs::clamp_rows(inner_sel * op.rows * ip.rows),
            parallel: shared,
        };
        let (c, batches) = joins::hashjoin(
            ex.jt,
            &op.input(),
            &ip.input(),
            ex.inner_unique,
            ex.semi,
            &info,
            &self.g,
        );
        if part.is_none() && !self.would_add_join(ri, req, &c, prows, &[]) {
            return;
        }
        let enf = join_enforced(op, ip, req, &quals);
        let jp = JP {
            node: JNode::Join {
                method: JoinMethod::Hash,
                jt: ex.jt,
                outer: op.clone(),
                inner: ip.clone(),
                quals: quals.into_vec(),
                keys: keys.into_vec(),
                outer_sort: None,
                inner_sort: None,
                material: false,
                inner_unique: ex.inner_unique,
                semi: ex.semi,
                indexed: false,
                scansel: None,
                rows: prows,
                batches,
                bucket: carried.then_some(bucket),
                enforced: enf,
            },
            rows: prows,
            startup: c.startup,
            total: c.total,
            width: ex.width,
            disabled: c.disabled,
            keys: Vec::new(),
            req,
            set: ex.set,
        };
        if let Some((w, _)) = part {
            self.add_partial(ri, jp, w);
            return;
        }
        self.add_join_path(ri, jp);
    }

    /// A hash or merge join path of `op` and `ip` that is still parameterized
    /// (calc_non_nestloop_required_outer: by what either input is): allowed only by
    /// relations that may parameterize the join (param_source_rels: its residual LATERAL
    /// references, an outer join's left side), and then also checking the join clauses
    /// movable into it (get_joinrel_parampathinfo). The required relations and the rows.
    fn nonnest_param(
        &self,
        op: &JP,
        ip: &JP,
        ex: &Extra,
        quals: &mut Ids,
        keys: &[usize],
    ) -> Option<(u32, f64)> {
        let req = (op.req | ip.req) & !ex.set;
        if req == 0 {
            return Some((0, ex.rows));
        }
        if req & !self.param_source_rels(ex.set) != 0 {
            return None;
        }
        let mut enforced = Ids::from_slice(enforced_of(ip));
        enforced.extend_from_slice(enforced_of(op));
        quals.retain(|c| !enforced.contains(c));
        let mut all: Ids = quals.iter().chain(keys.iter()).copied().collect();
        self.param_clauses(ex.set, req, op, ip, false, &enforced, &mut all);
        for &c in &all {
            if !keys.contains(&c) && !quals.contains(&c) {
                quals.push(c);
            }
        }
        // (As a parameterized nested loop's: the inputs' rows times the clauses'
        // selectivity.)
        let sel: f64 = all.iter().map(|&q| self.clause_sel(&self.clauses[q], None)).product();
        Some((req, self.ppi_rows(ex.set, req, costs::clamp_rows(op.rows * ip.rows * sel).min(ex.rows))))
    }

    /// The rows of join relation `set`'s paths parameterized by `req`: those of its
    /// ParamPathInfo, made by the first path of that parameterization (`rows` its
    /// estimate, get_parameterized_joinrel_size, at most the relation's own rows).
    fn ppi_rows(&self, set: u32, req: u32, rows: f64) -> f64 {
        let mut ppi = self.ppi.borrow_mut();
        if let Some(&(_, _, r)) = ppi.iter().find(|p| p.0 == set && p.1 == req) {
            return r;
        }
        ppi.push((set, req, rows));
        rows
    }

    /// add_path: a parameterized path into the join relation's list of them (compared
    /// with those of its parameterization only), else into its paths.
    /// add_path_precheck of a join path without pathkeys, from its initial cost (a lower
    /// bound): false when a kept path of the same parameterization is already fuzzily
    /// cheaper in total (or has fewer disabled nodes) and, where startup cost counts
    /// (consider_startup: an unparameterized path under a tuple fraction), in startup too.
    fn precheck(&self, ri: usize, c: &joins::Cost, req: u32) -> bool {
        let consider_startup = req == 0 && self.startup;
        let list = if req != 0 { &self.rels[ri].param } else { &self.rels[ri].paths };
        !list.iter().any(|old| {
            old.req == req
                && if old.disabled != c.disabled { c.disabled > old.disabled } else { c.total > old.total * FUZZ }
                && (!consider_startup || c.startup > old.startup * FUZZ)
        })
    }

    /// add_partial_path_precheck of a partial join path without pathkeys, from its initial
    /// cost: against the relation's partial paths by total cost, then as add_path_precheck
    /// with its total cost for the startup cost.
    fn partial_precheck(&self, ri: usize, c: &joins::Cost) -> bool {
        for (old, _) in &self.rels[ri].partial {
            if c.total > old.total * FUZZ {
                return false;
            }
            if old.total > c.total * FUZZ && old.keys.is_empty() {
                return true;
            }
        }
        self.precheck(ri, &joins::Cost { startup: c.total, ..*c }, 0)
    }

    /// Whether `add_join_path` of a join path with these costs, rows and keys would change
    /// the relation's paths (`would_add`): else the path isn't made at all.
    fn would_add_join(&self, ri: usize, req: u32, c: &joins::Cost, rows: f64, keys: &[GKey]) -> bool {
        let cand = Cand {
            startup: c.startup,
            total: c.total,
            disabled: c.disabled,
            rows,
            keys,
        };
        if req != 0 {
            would_add(&self.rels[ri].param, &cand, req, self.startup, false)
        } else {
            would_add(&self.rels[ri].paths, &cand, 0, self.startup, true)
        }
    }

    fn add_join_path(&mut self, ri: usize, jp: JP) {
        let startup = self.startup;
        if jp.req != 0 {
            add_jpath_rows(&mut self.rels[ri].param, jp, startup, false);
            return;
        }
        add_jpath(&mut self.rels[ri].paths, jp, startup);
    }

    /// mergejoinscansel of a merge clause: (outer start, outer end, inner start, inner end),
    /// worked out once per clause and side.
    fn scansel(&self, c: usize, outer_is_a: bool) -> (f64, f64, f64, f64) {
        if let Some(&r) = self.scansels.borrow().get(&(c, outer_is_a)) {
            #[cfg(debug_assertions)]
            assert_eq!(
                format!("{r:?}"),
                format!("{:?}", self.scansel_of(c, outer_is_a)),
                "a merge clause's cached scan selectivities"
            );
            return r;
        }
        let r = self.scansel_of(c, outer_is_a);
        // (The other way round it is the same four, the sides swapped: mergejoinscansel's
        // one cache entry a clause, read either way.)
        let mut kept = self.scansels.borrow_mut();
        kept.insert((c, outer_is_a), r);
        kept.entry((c, !outer_is_a)).or_insert((r.2, r.3, r.0, r.1));
        r
    }

    fn scansel_of(&self, c: usize, outer_is_a: bool) -> (f64, f64, f64, f64) {
        let (a, b, _, _) = self.clauses[c].eq.as_ref().unwrap();
        let (oe, ie) = if outer_is_a { (a, b) } else { (b, a) };
        let (Some(og), Some(ig)) = (key_col(oe), key_col(ie)) else {
            return (0.0, 1.0, 0.0, 1.0);
        };
        let (Some(ov), Some(iv)) = (self.var_of(og).0, self.var_of(ig).0) else {
            return (0.0, 1.0, 0.0, 1.0);
        };
        let vars = |_: usize| None;
        let est = Est {
            cat: &self.pl.cat,
            fmt: self.pl.ctx.fmt(),
            vars: &vars,
            exprs: &[],
            endpoint: Some(&|v, min, c| self.pl.endpoint(v, min, c)),
            distinct: None,
            user: None,
            same_rel: false,
        };
        let (Some((omin, omax)), Some((imin, imax))) = (est.var_range(&ov), est.var_range(&iv))
        else {
            return (0.0, 1.0, 0.0, 1.0);
        };
        const DEF: f64 = 0.3333333333333333;
        let (mut os, mut oe_, mut is, mut ie_) = (0.0, 1.0, 0.0, 1.0);
        let s = est.scalar_ineq(&ov, Some(&imax), false, true, true);
        if s != DEF {
            oe_ = s;
        }
        let s = est.scalar_ineq(&iv, Some(&omax), false, true, true);
        if s != DEF {
            ie_ = s;
        }
        if oe_ > ie_ {
            oe_ = 1.0;
        } else if oe_ < ie_ {
            ie_ = 1.0;
        } else {
            oe_ = 1.0;
            ie_ = 1.0;
        }
        let s = est.scalar_ineq(&ov, Some(&imin), false, false, true);
        if s != DEF {
            os = s;
        }
        let s = est.scalar_ineq(&iv, Some(&omin), false, false, true);
        if s != DEF {
            is = s;
        }
        if os < is {
            os = 0.0;
        } else if os > is {
            is = 0.0;
        } else {
            os = 0.0;
            is = 0.0;
        }
        if os >= oe_ {
            os = 0.0;
            oe_ = 1.0;
        }
        if is >= ie_ {
            is = 0.0;
            ie_ = 1.0;
        }
        (os, oe_, is, ie_)
    }

    #[allow(clippy::too_many_arguments)]
    fn try_merge(
        &mut self,
        ri: usize,
        op: &Rc<JP>,
        ip: &Rc<JP>,
        keys: &[GKey],
        clauses: &[(usize, bool)],
        outer_sort: Option<&[GKey]>,
        inner_sort: Option<&[GKey]>,
        ex: &Extra,
    ) {
        if clauses.is_empty() {
            return;
        }
        // (A clause's inner side in no class: nothing says what order the input needs.)
        if clauses.iter().any(|&(c, oa)| self.clause_ecs(c, oa).1.is_none()) {
            return;
        }
        // Skip a sort the input's order already gives.
        let mut presorted = 0;
        let outer_sort = outer_sort.filter(|k| {
            presorted = k.iter().zip(&op.keys).take_while(|(a, b)| a == b).count();
            presorted < k.len()
        });
        let inner_sort = inner_sort.filter(|k| !ip.keys.starts_with(k));
        let ckeys: Ids = clauses.iter().map(|c| c.0).collect();
        let mut quals: Ids = ex
            .restrict
            .iter()
            .copied()
            .filter(|c| !ckeys.contains(c))
            .collect();
        let Some((req, prows)) = self.nonnest_param(op, ip, ex, &mut quals, &ckeys) else {
            return;
        };
        let mut msel = 1.0;
        for &c in &ckeys {
            msel *= self.clause_sel(&self.clauses[c], None);
        }
        let scansel = match clauses.first() {
            Some(&(c, oa)) => self.scansel(c, oa),
            None => (0.0, 1.0, 0.0, 1.0),
        };
        let groups = if presorted > 0 {
            // (the presorted keys' distinct count, as estimate_num_groups would)
            self.key_groups(&op.keys[..presorted], op.set, op.rows)
        } else {
            1.0
        };
        let info = joins::MergeInfo {
            merge_quals: QualCost {
                startup: 0.0,
                per_tuple: ckeys.iter().map(|&c| self.clauses[c].cost).sum(),
            },
            other_quals: QualCost {
                startup: 0.0,
                per_tuple: quals.iter().map(|&c| self.clauses[c].cost).sum::<f64>()
                    + if ex.set == (1u32 << self.leaves.len()) - 1 { self.post } else { 0.0 },
            },
            scansel,
            merge_tuples: costs::clamp_rows(msel * op.rows * ip.rows),
            all_merge: quals.is_empty(),
            outer_sort: outer_sort.as_ref().map(|_| joins::SortIn {
                presorted,
                groups,
            }),
            inner_sort: inner_sort.is_some(),
            outer_unique: matches!(op.node, JNode::Unique { .. }),
            material: None,
        };
        let (c, material, _, _) =
            joins::mergejoin(ex.jt, &op.input(), &ip.input(), ex.inner_unique, &info, &self.g);
        if !self.would_add_join(ri, req, &c, prows, keys) {
            return;
        }
        let enf = join_enforced(op, ip, req, &quals);
        let jp = JP {
            node: JNode::Join {
                method: JoinMethod::Merge,
                jt: ex.jt,
                outer: op.clone(),
                inner: ip.clone(),
                quals: quals.into_vec(),
                keys: ckeys.into_vec(),
                outer_sort: outer_sort.map(<[GKey]>::to_vec),
                inner_sort: inner_sort.map(<[GKey]>::to_vec),
                material,
                inner_unique: ex.inner_unique,
                semi: ex.semi,
                indexed: false,
                scansel: Some(scansel),
                rows: prows,
                batches: 1,
                bucket: None,
                enforced: enf,
            },
            rows: prows,
            startup: c.startup,
            total: c.total,
            width: ex.width,
            disabled: c.disabled,
            keys: keys.to_vec(),
            req,
            set: ex.set,
        };
        self.add_join_path(ri, jp);
    }
}

// ── the search ──

impl Search<'_, '_, '_> {
    /// The group's equivalence classes derive its join clauses (generate_join_implied_
    /// equalities): a group of inner joins (or of two items' outer join), or one whose
    /// outer joins are all semi joins (`semi_classes`).
    fn ec_mode(&self) -> bool {
        !self.general || self.semi_classes()
    }

    /// The class of a clause's side is one every member of is equal to: not an outer join's,
    /// each side of which is a class of its own (a group of two items' too).
    fn classes_hold(&self) -> bool {
        self.ec_mode() && matches!(self.kind, JoinKind::Inner | JoinKind::Semi)
    }

    /// standard_join_search's levels (join_search_one_level).
    fn run(&mut self) -> Option<(JP, bool)> {
        self.memo.set(true);
        let r = self.search();
        self.memo.set(false);
        r
    }

    fn search(&mut self) -> Option<(JP, bool)> {
        let n = self.leaves.len();
        for l in 0..n {
            self.base_rel(l);
        }
        // (No leaf scanned in parallel: no join relation has partial paths.)
        if self.rels.iter().all(|r| r.partial.is_empty()) {
            self.par = None;
        }
        self.const_ecs = self.find_const_ecs();
        let list = self.joinlist.take().unwrap_or_else(|| (0..n).map(JItem::Leaf).collect());
        let top = self.join_list(&list, true)?;
        self.partial_pass(top);
        self.final_path(top)
    }

    /// make_rel_from_joinlist: the join relation of a joinlist's items, a sub-list's
    /// relation made first and then one of the list's initial relations.
    fn join_list(&mut self, list: &[JItem], top: bool) -> Option<usize> {
        let mut initial = Vec::with_capacity(list.len());
        for it in list {
            initial.push(match it {
                JItem::Leaf(l) => self.rel_index(1u32 << l)?,
                JItem::List(sub) => self.join_list(sub, false)?,
            });
        }
        if initial.len() == 1 {
            return initial.pop();
        }
        // (make_rel_from_joinlist: a list of geqo_threshold relations or more is the
        // genetic optimizer's with geqo on. A partitionwise child join's relations are
        // made pair by pair, try_partitionwise_join: no search of its own.)
        let (geqo, threshold) = geqo_settings(self.pl.ctx);
        if geqo && initial.len() >= threshold && self.pw_rels.is_none() {
            return self.geqo(&initial, top);
        }
        self.join_search(initial, top)
    }

    /// have_relevant_joinclause || have_join_order_restriction of two relations of the
    /// search.
    fn has_join_clause(&self, a: u32, b: u32) -> bool {
        if self.general {
            self.relevant_clause(a, b) || self.order_restriction(a, b)
        } else {
            // have_relevant_joinclause: a clause over both, even one that needs more
            // items before it can be checked (a parameterized path's).
            // (`crossing` of a pair no clause reads both of is of the clauses of one item,
            // checked where the last two relations join: empty anywhere else.)
            self.clauses.iter().any(|c| c.leaves & a != 0 && c.leaves & b != 0)
                || ((a | b) == (1u32 << self.leaves.len()) - 1 && self.crosses(a, b))
                || self.const_ec_relevant(a, b)
        }
    }

    /// CHECK_FOR_INTERRUPTS in the join search, which can take minutes for a dozen relations: None
    /// ends it, and the statement's planning fails with the cancel or the timeout.
    fn go_on(&self) -> Option<()> {
        match self.pl.ctx.check_now() {
            Ok(()) => Some(()),
            Err(e) => {
                self.pl.ctx.fail_estimate(|| e);
                None
            }
        }
    }

    /// standard_join_search over a list's initial relations (base relations, or join
    /// relations of its sub-lists): the join relation of them all.
    fn join_search(&mut self, initial: Vec<usize>, top: bool) -> Option<usize> {
        let n = initial.len();
        let full = initial.iter().fold(0u32, |m, &r| m | self.rels[r].set);
        // Rels of each level, in creation order.
        let mut levels: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        levels[1] = initial;
        let has_clause = |s: &Search, a: u32, b: u32| s.has_join_clause(a, b);
        for level in 2..=n {
            let before = self.rels.len();
            let prev = levels[level - 1].clone();
            for (pi, &r) in prev.iter().enumerate() {
                self.go_on()?;
                let rs = self.rels[r].set;
                // (joininfo, has_eclass_joins, has_join_restriction.)
                let has_join = if self.general {
                    self.clauses.iter().any(|c| c.req & rs != 0 && c.req & !rs != 0)
                        || self.const_ec_joins(rs)
                        || self.has_join_restriction(rs)
                } else {
                    self.clauses.iter().any(|c| c.leaves & rs != 0 && c.leaves & !rs != 0)
                        || self.const_ec_joins(rs)
                };
                // (make_rels_by_clause_joins starts past the rel itself at level 2;
                // make_rels_by_clauseless_joins tries every base rel, where any order is
                // legal or make_join_rel checks it: an outer join of two items keeps its
                // sides' order.)
                let any_order = self.general || self.kind == JoinKind::Inner;
                let first = if level == 2 && (has_join || !any_order) { pi + 1 } else { 0 };
                for &b in levels[1].iter().skip(first) {
                    let bs = self.rels[b].set;
                    if rs & bs != 0 {
                        continue;
                    }
                    self.go_on()?;
                    if has_join {
                        if has_clause(self, rs, bs) {
                            self.make_join_rel(r, b);
                        }
                    } else {
                        self.make_join_rel(r, b);
                    }
                }
            }
            // Bushy joins.
            let mut k = 2;
            while k <= level - k {
                let other = level - k;
                let ks = levels[k].clone();
                for (ai, &a) in ks.iter().enumerate() {
                    self.go_on()?;
                    let as_ = self.rels[a].set;
                    let joinable = if self.general {
                        self.clauses.iter().any(|c| c.req & as_ != 0 && c.req & !as_ != 0)
                            || self.const_ec_joins(as_)
                            || self.has_join_restriction(as_)
                    } else {
                        self.clauses.iter().any(|c| c.leaves & as_ != 0 && c.leaves & !as_ != 0)
                            || self.const_ec_joins(as_)
                    };
                    if !joinable {
                        continue;
                    }
                    let first = if k == other { ai + 1 } else { 0 };
                    let os = levels[other].clone();
                    for &b in os.iter().skip(first) {
                        let bs = self.rels[b].set;
                        if as_ & bs == 0 && has_clause(self, as_, bs) {
                            self.go_on()?;
                            self.make_join_rel(a, b);
                        }
                    }
                }
                k += 1;
            }
            if self.rels.len() == before {
                // Cartesian products, as a last resort.
                for &r in &prev {
                    let rs = self.rels[r].set;
                    for &b in &levels[1] {
                        let bs = self.rels[b].set;
                        if rs & bs == 0 {
                            self.go_on()?;
                            self.make_join_rel(r, b);
                        }
                    }
                }
            }
            levels[level] = (before..self.rels.len()).collect();
            // (generate_partitionwise_join_paths for each of the level's join relations,
            // after their other paths; the topmost one's when the group is planned.)
            if level < n || !top {
                for ri in before..self.rels.len() {
                    self.go_on()?;
                    self.pw_rel_path(ri);
                }
            }
        }
        self.rel_index(full)
    }

    /// The items whose restrictions equate one of their columns with the same
    /// pseudo-constant (process_equivalence matches a constant member only within a join
    /// domain: one class), per such constant. A semi join starts no join domain; an outer
    /// join's (or anti join's) right side is one of its own, so only items in the same one
    /// share a class. (The binder turned a class's join clauses into such restrictions,
    /// `ec_constants`: `t1.a = t4.a` with `t4.a = 1`.)
    fn find_const_ecs(&self) -> Vec<u32> {
        // (Each item's join domain: the innermost non-semi outer join whose right side
        // has it.)
        let domain = |l: usize| {
            self.sjs
                .iter()
                .enumerate()
                .filter(|(_, j)| j.kind != JoinKind::Semi && j.syn_r >> l & 1 == 1)
                .min_by_key(|(_, j)| j.syn_r.count_ones())
                .map(|(i, _)| i)
        };
        let mut classes: Vec<(Expr, Option<usize>, u32)> = Vec::new();
        for (l, leaf) in self.leaves.iter().enumerate().take(32) {
            let parts = match (&leaf.scan, &leaf.plan) {
                (Some((sp, _)), _) => {
                    let mut parts = Vec::new();
                    if let Some(f) = &sp.filter {
                        conjuncts(f.clone(), &mut parts);
                    }
                    parts
                }
                (None, p) => crate::sql::binder::optimize::input_restrictions(p),
            };
            let dom = domain(l);
            for q in parts {
                let Expr::Call(d, args, _) = &q else { continue };
                if d.name != "=" || args.len() != 2 || d.coll.as_ref().is_some_and(|c| !c.deterministic) {
                    continue;
                }
                let k = match (&args[0], &args[1]) {
                    (Expr::Col(..), k) | (k, Expr::Col(..))
                        if k.columns().is_empty()
                            && !k.is_volatile()
                            && crate::sql::binder::optimize::pseudo_constant(k)
                            // (A LATERAL item's `Outer` values are other items' columns.)
                            && !(leaf.lateral.is_some() && k.has_outer_refs()) =>
                    {
                        k
                    }
                    _ => continue,
                };
                match classes.iter_mut().find(|(e, dm, _)| e.same_as(k) && e.ty() == k.ty() && *dm == dom) {
                    Some(c) => c.2 |= 1u32 << l,
                    None => classes.push((k.clone(), dom, 1u32 << l)),
                }
            }
        }
        classes.into_iter().map(|c| c.2).filter(|m| m.count_ones() > 1).collect()
    }

    /// have_relevant_eclass_joinclause for a class with a constant: `a` and `b` each have
    /// a member.
    fn const_ec_relevant(&self, a: u32, b: u32) -> bool {
        self.const_ecs.iter().any(|&m| m & a != 0 && m & b != 0)
    }

    /// has_eclass_joins through a class with a constant: a member outside `a`.
    fn const_ec_joins(&self, a: u32) -> bool {
        self.const_ecs.iter().any(|&m| m & a != 0 && m & !a != 0)
    }

    /// The query's order as group keys.
    fn query_keys(&self) -> Vec<GKey> {
        self.order
            .as_ref()
            .map(|o| {
                o.keys
                    .iter()
                    .map(|&(g, desc, nulls_first)| GKey {
                        // (An ORDER BY that comes here has no operator: `ordered_join`. A grouping's is under the columns' own.)
                        ec: if o.hint { self.order_ec(g) } else { self.value_ec(g) },
                        desc,
                        nulls_first,
                        op: None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// create_ordered_paths (and the LIMIT's fractional choice) over the top relation:
    /// the path, and whether it delivers the ORDER BY.
    fn final_path(&self, top: usize) -> Option<(JP, bool)> {
        let rel = &self.rels[top];
        let cheapest: JP = (**cheapest_of(&rel.paths, false)?).clone();
        let Some(o) = self.order.as_ref().filter(|o| !o.hint) else {
            return Some((cheapest, false));
        };
        let want = self.query_keys();
        let limit_tuples = match o.limit {
            Some((c, off)) if c > 0.0 && off >= 0.0 => Some(c + off),
            _ => None,
        };
        // (path, sorted already)
        let mut out: Vec<(JP, bool)> = Vec::new();
        for p in rel.paths.iter().filter(|p| p.req == 0) {
            let pre = want.iter().zip(&p.keys).take_while(|(a, b)| a == b).count();
            let sorted = o.complete && pre == want.len();
            let is_cheapest = p.total == cheapest.total && p.startup == cheapest.startup;
            let cand: JP = if sorted {
                (**p).clone()
            } else {
                if !is_cheapest && (pre == 0 || !self.g.incremental_sort) {
                    continue;
                }
                let (st, tot) = if pre == 0 || !self.g.incremental_sort {
                    costs::sort_cost(p.total, p.rows, o.width, limit_tuples)
                } else {
                    costs::incremental_sort_cost(
                        p.startup,
                        p.total,
                        p.rows,
                        o.width,
                        p.rows.clamp(1.0, costs::DEFAULT_NUM_DISTINCT),
                        limit_tuples,
                    )
                };
                let mut q: JP = (**p).clone();
                q.startup = st;
                q.total = tot;
                q.keys = want.clone();
                q
            };
            // add_path among the ordered candidates.
            let mut list: Vec<Rc<JP>> = out.iter().map(|x| Rc::new(x.0.clone())).collect();
            let before = list.len();
            add_jpath(&mut list, cand.clone(), self.startup);
            let kept: Vec<(JP, bool)> = list
                .into_iter()
                .map(|x| {
                    let s = out
                        .iter()
                        .find(|(y, _)| y.total == x.total && y.startup == x.startup)
                        .map_or(sorted, |(_, s)| *s);
                    (Rc::unwrap_or_clone(x), s)
                })
                .collect();
            let _ = before;
            out = kept;
        }
        let Some((count, offset)) = o.limit else {
            let mut best: Option<&(JP, bool)> = None;
            for x in &out {
                if best.is_none_or(|b| cheaper(&x.0, &b.0, false)) {
                    best = Some(x);
                }
            }
            return best.cloned().or(Some((cheapest, false)));
        };
        let fraction = super::lim_fraction(count, offset);
        let mut best: Option<((JP, bool), f64, f64)> = None;
        for x in &out {
            let p = Path {
                kind: PathKind::Seq,
                startup: x.0.startup,
                total: x.0.total,
                rows: x.0.rows,
                keys: Vec::new(),
                disabled: x.0.disabled,
            };
            let (st, tot) = limit_costs(&p, count, offset);
            let cost = st + fraction * (tot - st);
            let better = match &best {
                None => true,
                Some((b, bc, bst)) => {
                    if x.0.disabled != b.0.disabled {
                        x.0.disabled < b.0.disabled
                    } else if cost != *bc {
                        cost < *bc
                    } else {
                        st < *bst
                    }
                }
            };
            if better {
                best = Some((x.clone(), cost, st));
            }
        }
        best.map(|b| b.0).or(Some((cheapest, false)))
    }

    fn col_width(&self, g: usize) -> u32 {
        if let Some(p) = self.phv(g) {
            return costs::type_width(&p.expr.ty());
        }
        let l = self.leaf_of[g];
        let leaf = &self.leaves[l];
        // (A removed relation's column: no leaf's.)
        g.checked_sub(leaf.off).and_then(|i| leaf.cols.get(i)).map_or(0, |c| c.0)
    }
}

// ── building the plan ──

impl Search<'_, '_, '_> {
    /// The plan of a path, and where each group column is in its rows.
    /// The values from outside a parameterized path its scans read (over the group row).
    fn outer_params(&self, p: &JP) -> Vec<Expr> {
        fn walk(s: &Search, n: &JP, set: u32, out: &mut Vec<Expr>) {
            match &n.node {
                JNode::Scan { params, .. }
                | JNode::Append { params, .. }
                | JNode::Opaque { params, .. } => {
                    // (Their columns from outside: a parameter may mix them with ones
                    // inside. A PlaceHolderVar evaluated partly inside, partly outside, is
                    // computed inside, the values it reads from outside passed in.)
                    for e in params {
                        let e = &s.inline_phvs_by(e, &|ph| ph.eval_at & set == 0 || ph.eval_at & !set == 0);
                        e.walk(&mut |x| {
                            if let Expr::Col(g, _) = x
                                && s.leaf_of.get(*g).is_some() && s.leaves_of(x) & set == 0
                                && !out.iter().any(|y| y.same_as(x))
                            {
                                out.push(x.clone());
                            }
                        });
                    }
                }
                JNode::Memoize { input, .. } | JNode::Material(input) => walk(s, input, set, out),
                JNode::Join { outer, inner, quals, .. } => {
                    walk(s, outer, set, out);
                    walk(s, inner, set, out);
                    // (A parameterized join's clauses over relations outside it.)
                    if n.req != 0 {
                        for &q in quals {
                            s.clauses[q].expr.walk(&mut |x| {
                                if let Expr::Col(g, _) = x
                                    && s.leaf_of.get(*g).is_some() && s.leaves_of(x) & set == 0
                                    && !out.iter().any(|y| y.same_as(x))
                                {
                                    out.push(x.clone());
                                }
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(self, p, p.set, &mut out);
        // (And the ph_lateral Vars of the PlaceHolderVars evaluated inside.)
        for e in self.phv_outside(p.set) {
            if !out.iter().any(|y| y.same_as(&e)) {
                out.push(e);
            }
        }
        out
    }

    /// Group column `g` has no place where the plan being made reads it: planning fails with
    /// an error (`ExecCtx::take_plan_fault`), as nothing else would show that the column
    /// read in its stead is another one.
    fn misplaced(&self, g: usize) -> usize {
        self.pl.ctx.fail_estimate(|| crate::error::internal(format!("a join reads column {g}, which its input doesn't return")));
        g
    }

    /// `e` (over the group row) as a node over rows of `layout` evaluates it: its row's columns, and the others by name,
    /// values a nested loop further up passes in (`deepen::OWN`).
    fn param_ref(&self, e: &Expr, layout: &[usize]) -> Expr {
        let pos = |g: usize| layout.iter().position(|&x| x == g);
        if e.columns().iter().all(|&g| pos(g).is_some()) {
            return e.clone().remap_cols(&|g| pos(g).unwrap_or_else(|| self.misplaced(g)));
        }
        e.clone()
            .transform(&mut |x| {
                Ok(match x {
                    Expr::Col(g, t) => match pos(g) {
                        Some(p) => Expr::Col(p, t),
                        None => Expr::Outer(1, super::deepen::OWN + g, t),
                    },
                    x => x,
                })
            })
            .unwrap_or_else(|_| e.clone())
    }

    /// The select list `exprs` of a scan read with `params`, whose loop's row is between it and
    /// the queries around.
    fn computed_under(&self, exprs: &[Expr], params: &[Expr]) -> Vec<Expr> {
        let deeper = |e: &Expr| if params.is_empty() { e.clone() } else { super::deepen::expr(e.clone()) };
        exprs.iter().map(deeper).collect()
    }

    /// The columns (and expressions) of an equivalence class are equal in what the path chosen returns:
    /// its items' restrictions, scans, joins and constants compare each with the others, directly or
    /// through one another. (An equality taken for one checked elsewhere is a wrong result.)
    #[cfg(debug_assertions)]
    fn assert_classes_checked(&self, p: &JP) {
        let n = self.ec.len() + self.xm.len();
        // (Past the members: per member's class, a constant.)
        let mut to: Vec<usize> = (0..2 * n).collect();
        fn root(to: &[usize], mut x: usize) -> usize {
            while to[x] != x {
                x = to[x];
            }
            x
        }
        let members = self.ec_members();
        let konst = |g: usize| n + members.iter().position(|&m| self.m_ec(m) == self.m_ec(g)).unwrap_or(0);
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        self.class_pairs(p, &konst, &mut pairs);
        for (a, b) in pairs {
            let (a, b) = (root(&to, a), root(&to, b));
            to[a] = b;
        }
        for (i, &x) in members.iter().enumerate() {
            for &y in &members[i + 1..] {
                assert!(
                    self.m_ec(x) != self.m_ec(y)
                        || p.set >> self.m_leaf(x) & 1 == 0
                        || p.set >> self.m_leaf(y) & 1 == 0
                        || root(&to, x) == root(&to, y),
                    "columns {x} and {y} of one class are compared nowhere in the join's plan: {:?}",
                    self.clauses.iter().map(|c| &c.expr).collect::<Vec<_>>()
                );
            }
        }
    }

    /// The pairs of class members path `p` compares (`konst`: the place of its class's constant).
    #[cfg(debug_assertions)]
    fn class_pairs(&self, p: &JP, konst: &dyn Fn(usize) -> usize, out: &mut Vec<(usize, usize)>) {
        // (An equality over the group's row.)
        let equality = |e: &Expr, out: &mut Vec<(usize, usize)>| {
            if let Expr::Call(d, a, _) = e
                && d.name == "="
                && a.len() == 2
            {
                match (self.mem_id(&a[0]), self.mem_id(&a[1])) {
                    (Some(x), Some(y)) => out.push((x, y)),
                    (Some(x), None) if a[1].columns().is_empty() => out.push((x, konst(x))),
                    (None, Some(x)) if a[0].columns().is_empty() => out.push((x, konst(x))),
                    _ => {}
                }
            }
        };
        // (Items planned elsewhere, by plans this doesn't read: taken as comparing.)
        let all_of = |set: u32, out: &mut Vec<(usize, usize)>| {
            let m: Vec<usize> = self.ec_members().iter().copied().filter(|&g| set >> self.m_leaf(g) & 1 == 1).collect();
            for (i, &x) in m.iter().enumerate() {
                out.extend(m[i + 1..].iter().filter(|&&y| self.m_ec(x) == self.m_ec(y)).map(|&y| (x, y)));
            }
        };
        // (An item's restrictions, over its row; None: not to be read off its plan.)
        fn quals(p: &Plan) -> Option<Vec<Expr>> {
            let mut out = Vec::new();
            match p {
                Plan::Scan(sp) => sp.filter.iter().for_each(|f| conjuncts(f.clone(), &mut out)),
                Plan::Filter { input, pred } => {
                    out = quals(input)?;
                    conjuncts(pred.clone(), &mut out);
                }
                Plan::Append { inputs, inh: Some(_), .. } if !inputs.is_empty() => {
                    out = quals(&inputs[0])?;
                    for i in &inputs[1..] {
                        let q = quals(i)?;
                        out.retain(|e| q.iter().any(|x| x.same_as(e)));
                    }
                }
                _ => return None,
            }
            Some(out)
        }
        let ids = |cs: &[usize], out: &mut Vec<(usize, usize)>| cs.iter().for_each(|&c| equality(&self.clauses[c].expr, out));
        match &p.node {
            JNode::Scan { leaf, enforced, rel, .. } => {
                let off = self.leaves[*leaf].off as isize;
                rel.quals.iter().for_each(|q| equality(&q.clone().shift_cols(off), out));
                ids(enforced, out);
            }
            JNode::Opaque { leaf, .. } | JNode::Append { leaf, .. } => {
                let l = &self.leaves[*leaf];
                match quals(&l.plan) {
                    Some(qs) => qs.into_iter().for_each(|q| equality(&q.shift_cols(l.off as isize), out)),
                    None => all_of(p.set, out),
                }
                l.moved.iter().for_each(|m| equality(&m.2, out));
                if let JNode::Append { enforced, .. } = &p.node {
                    ids(enforced, out);
                }
            }
            JNode::Material(i) | JNode::Memoize { input: i, .. } | JNode::Unique { input: i, .. } => self.class_pairs(i, konst, out),
            JNode::Pre { .. } | JNode::Foreign { .. } => all_of(p.set, out),
            JNode::Join { outer, inner, quals, keys, enforced, .. } => {
                self.class_pairs(outer, konst, out);
                self.class_pairs(inner, konst, out);
                ids(quals, out);
                ids(keys, out);
                ids(enforced, out);
            }
        }
    }

    /// The plan of the whole group by path `p` (`build`): nothing is above it to pass a value in.
    fn build_whole(&self, p: &JP) -> (Plan, Vec<usize>) {
        let (plan, layout) = self.build(p);
        if let Some((g, _)) = super::deepen::names(&plan).first() {
            self.misplaced(*g);
        }
        (plan, layout)
    }

    fn build(&self, p: &JP) -> (Plan, Vec<usize>) {
        // (An item passed values by the nested loop right above it: its row is between the item and the queries around.)
        let passed = self.lateral_supplied.get()
            && matches!(&p.node, JNode::Scan { params, .. } | JNode::Append { params, .. } | JNode::Opaque { params, .. } if !params.is_empty());
        let (plan, layout) = self.build_node(p);
        self.with_phvs(plan, layout, p.set, passed)
    }

    /// A relation's plan computing the PlaceHolderVars evaluated at it (all the leaves
    /// they read are in it) that are needed above it: a projection adding them to its row
    /// (the join's target list).
    fn with_phvs(&self, plan: Plan, layout: Vec<usize>, set: u32, passed: bool) -> (Plan, Vec<usize>) {
        if self.phvs.is_empty() {
            return (plan, layout);
        }
        let mut added: Vec<(usize, Expr)> = Vec::new();
        let mut have = layout.clone();
        for ph in &self.phvs {
            if ph.eval_at & !set != 0 || have.contains(&ph.col) || !self.needed_above(ph.col, set) {
                continue;
            }
            let e = self.inline_phvs(&ph.expr, &have, set);
            // (Its ph_lateral Vars: values a nested loop above passes in.)
            let outside = |g: &usize| {
                ph.lateral != 0
                    && match self.phv(*g) {
                        Some(p) => p.eval_at & set == 0,
                        None => self.leaf_of.get(*g).is_some_and(|&l| set & (1u32 << l) == 0),
                    }
            };
            if !e.columns().iter().all(|g| have.contains(g) || outside(g)) {
                continue;
            }
            let e = self.param_ref(&e, &have);
            added.push((ph.col, if passed { super::deepen::expr(e) } else { e }));
            have.push(ph.col);
        }
        if added.is_empty() {
            return (plan, layout);
        }
        // (The relation's target list: the columns needed above it, then the
        // PlaceHolderVars it computes.)
        // (Its columns in the join relation's own order, build_joinrel_tlist over the
        // first pair it was made from.)
        let n = layout.len();
        let order = self.tlist_order(set, &layout);
        let order: Vec<usize> = if order.is_empty() { (0..n).collect() } else { order };
        let mut keep: Vec<usize> = order.into_iter().filter(|&i| self.needed_above(layout[i], set)).collect();
        if keep.is_empty() && n > 0 {
            keep.push(0);
        }
        // (A PlaceHolderVar reading another computed here reads it in place.)
        let mut exprs: Vec<Expr> = keep.iter().map(|&i| Expr::Col(i, self.col_type(layout[i]))).collect();
        let mut out_layout: Vec<usize> = keep.iter().map(|&i| layout[i]).collect();
        let mut computed: Vec<(usize, Expr)> = Vec::new();
        for (g, e) in added {
            let e = e
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Col(i, t) if i >= n => match computed.get(i - n) {
                            Some((_, ce)) => ce.clone(),
                            None => Expr::Col(i, t),
                        },
                        x => x,
                    })
                })
                .unwrap();
            computed.push((g, e.clone()));
            exprs.push(e);
            out_layout.push(g);
        }
        (
            Plan::Project {
                input: Arc::new(plan),
                exprs,
            },
            out_layout,
        )
    }

    fn build_node(&self, p: &JP) -> (Plan, Vec<usize>) {
        // (A Memoize or Material passes the nested loop's values on to what it reads.)
        if matches!(p.node, JNode::Memoize { .. } | JNode::Material(_)) {
            return self.build_path_node(p);
        }
        let supplied = self.lateral_supplied.replace(false);
        let (plan, layout) = self.build_path_node(p);
        // A parameterized scan or LATERAL item inside a parameterized join, not the inner
        // side of the nested loop passing its values (a hash or merge join's input, a
        // nested loop's outer side): the values come from the nested loop above that join,
        // through a one-row join passing them in as its parameters.
        match &p.node {
            JNode::Scan { params, .. } | JNode::Append { params, .. } | JNode::Opaque { params, .. }
                if !supplied && !params.is_empty() =>
            {
                let ps: Vec<Expr> = params.iter().map(|e| self.param_ref(e, &[])).collect();
                let n = crate::sql::binder::plan_width(&plan);
                let plan = Plan::Join {
                    kind: JoinKind::Inner,
                    left: Arc::new(Plan::One),
                    right: Arc::new(plan),
                    cond: None,
                    hash: None,
                    params: ps,
                    nleft: 0,
                    nright: n,
                    meta: Box::default(),
                };
                (plan, layout)
            }
            _ => (plan, layout),
        }
    }

    fn build_path_node(&self, p: &JP) -> (Plan, Vec<usize>) {
        match &p.node {
            JNode::Pre { plan, layout } => ((**plan).clone(), layout.clone()),
            JNode::Foreign { info, epq } => self.build_foreign(info, p, epq.as_deref()),
            JNode::Opaque { leaf, merged, sub, .. } => {
                let l = &self.leaves[*leaf];
                let mut plan = match sub {
                    Some(p) => (**p).clone(),
                    None => l.plan.clone(),
                };
                if let Some(m) = merged {
                    // The members each in the order, under the Sort EXPLAIN shows as their
                    // Merge Append.
                    let set = 1u32 << leaf;
                    let needed: Vec<bool> = (0..l.ncols).map(|k| self.given_by(l.off + k, set)).collect();
                    let mut input = plan;
                    self.pl.order_members(&mut input, &m.0, &needed, m.1, None);
                    plan = Plan::Sort {
                        input: Arc::new(input),
                        keys: m.0.clone(),
                    };
                }
                (plan, (l.off..l.off + l.ncols).collect())
            }
            JNode::Scan {
                leaf,
                path,
                params,
                rel,
                enforced,
            } => {
                let l = &self.leaves[*leaf];
                let (s, _) = l.scan.as_ref().expect("a scan leaf");
                let mut s = s.clone();
                if !params.is_empty() {
                    // The parameterized clauses (one per clause enforced) join the scan's
                    // own filter.
                    let extra: Vec<Expr> =
                        rel.quals[rel.quals.len() - enforced.len()..].to_vec();
                    // (One over a PlaceHolderVar is a clause of its own, whatever its
                    // expression: not split, nor simplified.)
                    for (q, &ci) in extra.iter().zip(enforced.iter()) {
                        if self.clauses[ci].expr.columns().iter().any(|&g| self.phv(g).is_some())
                            && matches!(q, Expr::And(_))
                        {
                            s.phv_quals.push(q.clone());
                        }
                    }
                    let mut all = Vec::new();
                    if let Some(f) = s.filter.take() {
                        conjuncts(f, &mut all);
                    }
                    for q in &mut all {
                        *q = deepen_outer(q).expect("checked by shallow_param");
                    }
                    let mut all = crate::sql::binder::optimize::order_scan_quals(all, extra, s.secured.is_some(), self.secured(), self.pl.ctx);
                    s.filter = Some(if all.len() == 1 {
                        all.pop().unwrap()
                    } else {
                        Expr::And(all)
                    });
                }
                apply(rel, &mut s, path);
                if let PathKind::Sort(_) = &path.kind
                    && s.table.foreign.is_some()
                {
                    self.fdw_presorted(&mut s, path);
                }
                // (Its partial paths are built for the same orderings.)
                if s.useful.0.is_none() {
                    let want = self.leaf_want(*leaf, rel);
                    s.useful = crate::sql::plan::ScanUseful(
                        (!want.keys.is_empty() || !want.merge.is_empty())
                            .then(|| Arc::new((want.keys, want.merge))),
                    );
                }
                // (A catalog's: its scan by the path chosen, the filter with the
                // parameterized clauses what the executor checks.)
                if let Some((t, alias)) = &l.sys {
                    let ordered = matches!(s.access, Access::Index { .. });
                    let plan = Plan::SysScan {
                        table: *t,
                        filter: s.filter.clone(),
                        path: Some(Arc::new(crate::sql::plan::SysPath { scan: s, ordered })),
                        alias: alias.clone(),
                        mark: None,
                    };
                    return (plan, (l.off..l.off + l.ncols).collect());
                }
                let scan = Plan::Scan(Box::new(s));
                let plan = match &l.proj {
                    Some(exprs) => Plan::Project {
                        input: Arc::new(scan),
                        exprs: self.computed_under(exprs, params),
                    },
                    None => scan,
                };
                (plan, (l.off..l.off + l.ncols).collect())
            }
            JNode::Append {
                leaf,
                scans,
                params,
                fromless,
                ..
            } => {
                let l = &self.leaves[*leaf];
                let (Plan::Append { inputs, inh, .. }, Some(members)) = (&l.plan, &l.members) else {
                    unreachable!("an Append leaf")
                };
                let mut inputs = inputs.clone();
                for (m, (path, rel)) in members.iter().zip(scans) {
                    let mut s = m.scan.clone();
                    if !params.is_empty() {
                        let extra: Vec<Expr> = rel.quals[rel.quals.len() - params.len()..].to_vec();
                        let mut all = Vec::new();
                        if let Some(f) = s.filter.take() {
                            conjuncts(f, &mut all);
                        }
                        for q in &mut all {
                            *q = deepen_outer(q).expect("checked by shallow_param");
                        }
                        let mut all = crate::sql::binder::optimize::order_scan_quals(all, extra, s.secured.is_some(), self.secured(), self.pl.ctx);
                        s.filter = Some(if all.len() == 1 {
                            all.pop().unwrap()
                        } else {
                            Expr::And(all)
                        });
                    }
                    s.access = Access::Unplanned;
                    apply(rel, &mut s, path);
                    let scan = Plan::Scan(Box::new(s));
                    inputs[m.input] = Arc::new(match &*inputs[m.input] {
                        Plan::Project { exprs, .. } => Plan::Project {
                            exprs: self.computed_under(exprs, params),
                            input: Arc::new(scan),
                        },
                        _ => scan,
                    });
                }
                // (A FROM-less arm: a Result gated on its clauses, create_resultscan_plan's
                // quals as the One-Time Filter.)
                for (i, quals) in fromless {
                    let Plan::Project { exprs, .. } = &*inputs[*i] else { continue };
                    let pred = if quals.len() == 1 { quals[0].clone() } else { Expr::And(quals.clone()) };
                    inputs[*i] = Arc::new(Plan::Project {
                        exprs: self.computed_under(exprs, params),
                        input: Arc::new(Plan::Filter { input: Arc::new(Plan::One), pred }),
                    });
                }
                (
                    Plan::Append {
                        inputs,
                        inh: inh.clone(),
                        alias: None,
                        pw: None,
                        tree: None,
                    },
                    (l.off..l.off + l.ncols).collect(),
                )
            }
            JNode::Material(inner) | JNode::Memoize { input: inner, .. } => self.build(inner),
            JNode::Unique {
                input,
                hashed,
                cols,
                exprs: keyx,
                nondet,
                ..
            } if !keyx.is_empty() => {
                // (Sorted on the expressions too, a Unique on them all, then the columns;
                // or a HashAggregate grouping on them over the columns, as
                // create_unique_plan's AGG_HASHED plan computes its keys.)
                let (p, layout) = self.build(input);
                let pos = |g: usize| layout.iter().position(|&x| x == g).unwrap_or_else(|| self.misplaced(g));
                if *hashed {
                    let proj = Plan::Project {
                        input: Arc::new(p),
                        exprs: cols.iter().map(|&g| Expr::Col(pos(g), self.col_type(g))).collect(),
                    };
                    let at = |g: usize| cols.iter().position(|&c| c == g).unwrap_or_else(|| self.misplaced(g));
                    let plan = Plan::Distinct {
                        input: Arc::new(proj),
                        on: Some(keyx.iter().enumerate().map(|(k, e)| under(nondet, k, e.clone().remap_cols(&at))).collect()),
                        order: 0,
                        hashed: true,
                        nondet: Vec::new(),
                    };
                    return (plan, cols.clone());
                }
                let mut exprs: Vec<Expr> = cols
                    .iter()
                    .map(|&g| Expr::Col(pos(g), self.col_type(g)))
                    .collect();
                let ncols = cols.len();
                exprs.extend(keyx.iter().map(|e| e.clone().remap_cols(&pos)));
                let proj = Plan::Project {
                    input: Arc::new(p),
                    exprs,
                };
                let key_pos: Vec<usize> = (ncols..ncols + keyx.len()).collect();
                let ty = |i: usize| -> DataType {
                    if i < ncols { self.col_type(cols[i]) } else { keyx[i - ncols].ty() }
                };
                let keys: Vec<SortKey> = key_pos
                    .iter()
                    .map(|&i| SortKey {
                        expr: under(nondet, i - ncols, Expr::Col(i, ty(i))),
                        desc: false,
                        nulls_first: false,
                        using: None,
                    })
                    .collect();
                let on = keys.iter().map(|k| k.expr.clone()).collect();
                let uniq = Plan::Distinct {
                    input: Arc::new(Plan::Sort {
                        input: Arc::new(proj),
                        keys,
                    }),
                    on: Some(on),
                    order: 0,
                    hashed: false,
                    nondet: Vec::new(),
                };
                let plan = Plan::Project {
                    input: Arc::new(uniq),
                    exprs: (0..ncols).map(|i| Expr::Col(i, self.col_type(cols[i]))).collect(),
                };
                (plan, cols.clone())
            }
            JNode::Unique {
                input,
                hashed,
                cols,
                nkeys,
                nondet,
                ..
            } => {
                let (p, layout) = self.build(input);
                let pos = |g: usize| layout.iter().position(|&x| x == g).unwrap_or_else(|| self.misplaced(g));
                let exprs: Vec<Expr> = cols
                    .iter()
                    .map(|&g| Expr::Col(pos(g), self.col_type(g)))
                    .collect();
                let proj = Plan::Project {
                    input: Arc::new(p),
                    exprs,
                };
                let plan = if *hashed && *nkeys == cols.len() {
                    Plan::Distinct {
                        input: Arc::new(proj),
                        on: None,
                        order: 0,
                        hashed: false,
                        nondet: nondet.clone(),
                    }
                } else if *hashed {
                    // (Grouped on the keys, the other columns passed through.)
                    Plan::Distinct {
                        input: Arc::new(proj),
                        on: Some((0..*nkeys).map(|i| under(nondet, i, Expr::Col(i, self.col_type(cols[i])))).collect()),
                        order: 0,
                        hashed: true,
                        nondet: Vec::new(),
                    }
                } else {
                    let keys: Vec<SortKey> = cols[..*nkeys]
                        .iter()
                        .enumerate()
                        .map(|(i, &g)| SortKey {
                            expr: under(nondet, i, Expr::Col(i, self.col_type(g))),
                            desc: false,
                            nulls_first: false,
                            using: None,
                        })
                        .collect();
                    let on = keys.iter().map(|k| k.expr.clone()).collect();
                    Plan::Distinct {
                        input: Arc::new(Plan::Sort {
                            input: Arc::new(proj),
                            keys,
                        }),
                        on: Some(on),
                        order: 0,
                        hashed: false,
                        nondet: Vec::new(),
                    }
                };
                (plan, cols.clone())
            }
            JNode::Join {
                method,
                jt,
                outer,
                inner,
                quals,
                keys,
                outer_sort,
                inner_sort,
                material,
                inner_unique,
                semi,
                indexed,
                scansel,
                rows,
                bucket,
                ..
            } => {
                // A right semi / anti join: the plan's left input (whose rows come out) is
                // the path's inner side.
                let swapped = matches!(jt, Jt::RightSemi | Jt::RightAnti);
                let (lnode, rnode) = if swapped { (inner, outer) } else { (outer, inner) };
                let (lsort, rsort) = if swapped {
                    (inner_sort, outer_sort)
                } else {
                    (outer_sort, inner_sort)
                };
                let (mut lp, mut ll) = self.build(lnode);
                // (create_nestloop_plan: a PlaceHolderVar the inner side reads as a parameter
                // that the outer row doesn't carry, evaluable over the outer side and the values
                // of its own parameterization (identify_current_nestloop_params: ph_eval_at
                // within them, overlapping the outer side), is added to the outer plan's
                // target list for the parameter only.)
                let mut phv_params: Vec<usize> = Vec::new();
                if *method == JoinMethod::NestLoop && !swapped && !self.phvs.is_empty() {
                    let ips: Vec<Expr> = match &inner.memoized().node {
                        JNode::Scan { params, .. } | JNode::Append { params, .. } | JNode::Opaque { params, .. } => {
                            params.clone()
                        }
                        JNode::Join { .. } if inner.req != 0 => self.outer_params(inner.memoized()),
                        _ => Vec::new(),
                    };
                    // (PATH_REQ_OUTER of the nested loop itself.)
                    let avail = outer.set | outer.req | p.req;
                    for e in &ips {
                        for g in e.columns() {
                            if let Some(ph) = self.phv(g)
                                && !ll.contains(&g)
                                && !phv_params.contains(&g)
                                && ph.eval_at & !avail == 0
                                && ph.eval_at & outer.set != 0
                            {
                                phv_params.push(g);
                            }
                        }
                    }
                    if !phv_params.is_empty() {
                        let mut exprs: Vec<Expr> =
                            ll.iter().enumerate().map(|(i, &g)| Expr::Col(i, self.col_type(g))).collect();
                        let mut local = true;
                        for &g in &phv_params {
                            let ph = self.phv(g).unwrap();
                            let e = self.inline_phvs(&ph.expr, &ll, p.set);
                            local &= e.columns().iter().all(|c| ll.contains(c));
                            exprs.push(self.param_ref(&e, &ll));
                        }
                        // (The outer side a parameterized item passed its values by a one-row
                        // join: the target list is the item's own, its scan's (a Subquery
                        // Scan's), when the PlaceHolderVars read nothing from outside.)
                        lp = match lp {
                            Plan::Join {
                                kind: JoinKind::Inner,
                                left,
                                right,
                                cond: None,
                                hash: None,
                                params,
                                nleft: 0,
                                nright: _,
                                meta,
                            } if local && matches!(&*left, Plan::One) => Plan::Join {
                                kind: JoinKind::Inner,
                                left,
                                nright: exprs.len(),
                                // (Inside that join: the values of the queries around are one row further out.)
                                right: Arc::new(Plan::Project {
                                    input: right,
                                    exprs: exprs.into_iter().map(super::deepen::expr).collect(),
                                }),
                                cond: None,
                                hash: None,
                                params,
                                nleft: 0,
                                meta,
                            },
                            lp => Plan::Project {
                                input: Arc::new(lp),
                                exprs,
                            },
                        };
                        ll.extend(phv_params.iter().copied());
                    }
                }
                // The values the inner side is passed: an item's own (its `Outer(1, k)`), then those it reads
                // by name from outside it, a parameterized join's and PlaceHolderVars' ph_lateral.
                let mut passed: Vec<Expr> = match &inner.memoized().node {
                    _ if *method != JoinMethod::NestLoop => Vec::new(),
                    JNode::Scan { params, .. } | JNode::Append { params, .. } | JNode::Opaque { params, .. } => params.clone(),
                    _ => Vec::new(),
                };
                let own = passed.len();
                self.lateral_supplied.set(*method == JoinMethod::NestLoop && !swapped && own > 0);
                let (mut rp, rl) = self.build(rnode);
                self.lateral_supplied.set(false);
                let mut places: Vec<(usize, usize)> = Vec::new();
                if *method == JoinMethod::NestLoop && !swapped {
                    let names = super::deepen::names(&rp);
                    for (g, t) in names {
                        let k = passed.iter().position(|e| matches!(e, Expr::Col(h, _) if *h == g)).unwrap_or_else(|| {
                            passed.push(Expr::Col(g, t.clone()));
                            passed.len() - 1
                        });
                        debug_assert!(Expr::stands_for(&passed[k], &t), "column {g} read as {t:?} is passed as {:?}", passed[k]);
                        places.push((g, k));
                    }
                    if !places.is_empty() {
                        let at = |g: usize| places.iter().find(|(h, _)| *h == g).map(|p| p.1);
                        super::deepen::numbered(&mut rp, &at, own == 0);
                    }
                }
                let (ol, il) = if swapped { (&rl, &ll) } else { (&ll, &rl) };
                let quals = &self.returned_members(quals, outer.set, inner.set, ol, il);
                let keys = &self.returned_members(keys, outer.set, inner.set, ol, il);
                let pos = |layout: &[usize], g: usize| layout.iter().position(|&x| x == g);
                // (A parameterized join's clauses read the values from outside it as the
                // enclosing nested loop's parameters.)
                // (A PlaceHolderVar this join computes: its expression in place.)
                let remap = |e: &Expr, layout: &[usize]| -> Expr { self.param_ref(&self.inline_phvs(e, layout, p.set), layout) };
                let sorted = |plan: Plan, layout: &[usize], ks: &Option<Vec<GKey>>| -> Plan {
                    let Some(ks) = ks else { return plan };
                    let keys = ks
                        .iter()
                        .filter_map(|k| {
                            // (prepare_sort_from_pathkeys: the first member of the class in
                            // the input's target list, whose reltarget lists what is needed
                            // above before what only the join clauses read.)
                            let member = |above: bool| {
                                (0..self.ec.len()).find(|&g| {
                                    self.ec[g] == k.ec
                                        && pos(layout, g).is_some()
                                        && (!above || self.needed.get(g).copied().unwrap_or(false))
                                })
                            };
                            let Some(g) = member(true).or_else(|| member(false)) else {
                                // (Sorted by an expression of the class: a merge clause's.)
                                let e = self.ec_expr_in(k.ec, layout)?;
                                let using = self.expr_order(&e);
                                // (Its COLLATE is what `using` says.)
                                let e = match e {
                                    Expr::Collate(x, ..) if using.is_some() => *x,
                                    e => e,
                                };
                                return Some(SortKey {
                                    using,
                                    expr: e.remap_cols(&|g| pos(layout, g).unwrap_or_else(|| self.misplaced(g))),
                                    desc: k.desc,
                                    nulls_first: k.nulls_first,
                                });
                            };
                            let ty = self.col_type(g);
                            // (A text member of a `name = text` class: sorted under the
                            // class's C collation, `Sort Key: tx.i COLLATE "C"`.)
                            let using = if self.ec_name_text(k.ec) && !self.c_ordered(g) {
                                order_under(&self.pl.cat, &ty, "C")
                            } else {
                                // (Under the class's collation by name, the database's default too, which the merge compares by. Its
                                // bytes' order needs no operator, but EXPLAIN shows a collation that isn't the member's own.)
                                let own = self.col_coll.get(g).cloned().flatten();
                                let own = own.unwrap_or_else(|| ty.default_collation().unwrap_or("default").to_string());
                                let class = self.class_coll(k.ec).filter(|_| !self.ec_name_text(k.ec) && ty.collatable());
                                class
                                    .and_then(|c| order_under(&self.pl.cat, &ty, c))
                                    .filter(|lt| Some(&own) != class || by_order(lt))
                                    .or_else(|| made_type_order(&self.pl.cat, &ty))
                            };
                            Some(SortKey {
                                using,
                                expr: Expr::Col(pos(layout, g)?, ty),
                                desc: k.desc,
                                nulls_first: k.nulls_first,
                            })
                        })
                        .collect();
                    Plan::Sort {
                        input: Arc::new(plan),
                        keys,
                    }
                };
                lp = sorted(lp, &ll, lsort);
                rp = sorted(rp, &rl, rsort);
                let mut both = ll.clone();
                both.extend(rl.iter().copied());
                let nleft = ll.len();
                let nright = rl.len();
                // At an outer (or semi / anti) join, the clauses pushed down to it are
                // checked on its result (Postgres's "other quals": the join's Filter).
                // (So is a clause moved into a parameterized join from above it: one needing
                // relations outside the join, RINFO_IS_PUSHED_DOWN.)
                // (A semi join's clauses are all join clauses: IS_OUTER_JOIN is false for it,
                // create_nestloop_plan. But a pseudoconstant one gates the join,
                // get_gating_quals.)
                let post_join = |c: usize| {
                    let cl = &self.clauses[c];
                    self.general
                        && *jt != Jt::Inner
                        && !(self.semi_classes()
                            && matches!(jt, Jt::Semi | Jt::RightSemi)
                            && !(cl.sj.is_none() && crate::sql::binder::optimize::pseudo_gate(&cl.expr)))
                        && (cl.sj.is_none() || self.others_semi(*jt, cl) || (cl.req | cl.leaves) & !p.set != 0)
                };
                // (What a clause checked here reads is a column its side returns, not one dropped
                // as read by nothing above it: a NULL in its place, or an index without it. A
                // PlaceHolderVar the side doesn't return is computed here.)
                #[cfg(debug_assertions)]
                for &c in quals.iter().chain(keys.iter()) {
                    for g in self.clauses[c].expr.columns() {
                        let Some(&l) = self.leaf_of.get(g).filter(|l| **l < 32 && self.phv(g).is_none()) else { continue };
                        for side in [outer.set, inner.set] {
                            assert!(side >> l & 1 == 0 || self.needed_above(g, side), "a join's clause reads column {g}, which its side {side:b} drops: {:?}", self.clauses[c].expr);
                        }
                    }
                }
                let post: Vec<usize> = quals.iter().copied().filter(|&c| post_join(c)).collect();
                let mut cond: Vec<Expr> = quals
                    .iter()
                    .filter(|&&c| !post_join(c))
                    .map(|&c| remap(&self.clauses[c].expr, &both))
                    .collect();
                let mut hash = None;
                let mut merge_dirs = Vec::new();
                let mut key_flipped = Vec::new();
                // A LATERAL inner side reads the outer row anyway: the join clauses it can
                // check itself go into it (its parameterized path's clauses), as a filter
                // over it.
                let mut lateral_params: Option<Vec<Expr>> = None;
                let mut moved_clauses: Vec<usize> = Vec::new();
                if *method == JoinMethod::NestLoop
                    && !swapped
                    && passed.len() == own
                    && let JNode::Opaque {
                        leaf,
                        params: lparams,
                        ..
                    } = &inner.node
                    && !lparams.is_empty()
                {
                    let lf = &self.leaves[*leaf];
                    let src = lf.lateral.as_ref().map_or(0, |l| l.1);
                    let movable: Vec<usize> = quals
                        .iter()
                        .chain(keys.iter())
                        .copied()
                        .filter(|&c| {
                            !post_join(c)
                                && self.clauses[c].leaves & inner.set != 0
                                && self.clauses[c].leaves & !(inner.set | src) == 0
                                && self.clauses[c].expr.columns().iter().all(|&g| {
                                    self.phv(g).is_none_or(|p| p.eval_at & !inner.set == 0 || p.eval_at & inner.set == 0)
                                })
                        })
                        .collect();
                    if !movable.is_empty() {
                        let mut ps = lparams.clone();
                        let mut moved = Vec::new();
                        for &c in &movable {
                            // (Over the item's row as it comes, `rl`: narrowed to what is read above it where a
                            // PlaceHolderVar is computed over it, which is a column of it then.)
                            let e = self.inline_phvs(&self.clauses[c].expr, &rl, inner.set);
                            if e.columns().iter().any(|&g| g >= lf.off && g < lf.off + lf.ncols && !rl.contains(&g)) {
                                continue;
                            }
                            let e = crate::sql::binder::optimize::enclosed(e).transform(&mut |x| {
                                Ok(match x {
                                    Expr::Col(g, t) if let Some(i) = rl.iter().position(|&x| x == g) => Expr::Col(i, t),
                                    Expr::Col(g, t) => {
                                        let k = match ps.iter().position(
                                            |p| matches!(p, Expr::Col(h, _) if *h == g),
                                        ) {
                                            Some(k) => k,
                                            None => {
                                                ps.push(Expr::Col(g, t.clone()));
                                                ps.len() - 1
                                            }
                                        };
                                        Expr::Outer(1, k, t)
                                    }
                                    x => x,
                                })
                            });
                            if let Ok(e) = e {
                                moved.push(e);
                            }
                        }
                        if moved.len() == movable.len() {
                            let mut drop = Vec::new();
                            for &c in &movable {
                                drop.push(remap(&self.clauses[c].expr, &both));
                            }
                            cond.retain(|e| !drop.iter().any(|d| d.same_as(e)));
                            let r = std::mem::replace(&mut rp, Plan::One);
                            rp = crate::sql::binder::optimize::add_filter(
                                &self.pl.cat,
                                r,
                                Expr::And(moved),
                            );
                            lateral_params = Some(ps);
                            moved_clauses = movable;
                        }
                    }
                }
                if *method == JoinMethod::NestLoop {
                    let ks: Vec<Expr> = keys
                        .iter()
                        .filter(|&&c| !moved_clauses.contains(&c))
                        .map(|&c| remap(&self.clauses[c].expr, &both))
                        .collect();
                    // (build_joinrel_restrictlist: an inner join's equivalence class clauses
                    // come first.)
                    if *jt == Jt::Inner {
                        let rest = std::mem::take(&mut cond);
                        cond = ks;
                        cond.extend(rest);
                    } else {
                        cond.extend(ks);
                    }
                } else {
                    let (mut lk, mut rk) = (Vec::new(), Vec::new());
                    for &c in keys {
                        let (a, b, al, _) = self.clauses[c].eq.as_ref().unwrap();
                        let a_outer = *al & outer.set != 0 && *al & !outer.set == 0;
                        let (oe, ie) = if a_outer { (a, b) } else { (b, a) };
                        // (The clause as the join's restriction list has it, its first
                        // operand on the right: a nested loop planned over this join
                        // again shows it so.)
                        key_flipped.push(a_outer == swapped);
                        if *method == JoinMethod::Merge {
                            let ok = self.side_ec(oe).and_then(|ec| {
                                outer_sort
                                    .as_deref()
                                    .unwrap_or(&outer.keys)
                                    .iter()
                                    .find(|k| k.ec == ec)
                            });
                            // (A nondeterministic collation's keys are its sort keys, `hash_key`, whose order is their bytes'.)
                            let under = self.clause_coll(&self.clauses[c]).and_then(|n| order_under(&self.pl.cat, &oe.ty(), &n));
                            let under = under.filter(|d| by_order(d) && d.coll.as_ref().is_some_and(|c| c.deterministic));
                            merge_dirs.push(ok.map_or((false, false, under.clone()), |k| (k.desc, k.nulls_first, under)));
                        }
                        let (le, re) = if swapped { (ie, oe) } else { (oe, ie) };
                        // Keys without a collation fail as they're hashed.
                        let eq = &self.clauses[c].expr;
                        lk.push(crate::sql::binder::hash_key(eq, remap(le, &ll)));
                        rk.push(crate::sql::binder::hash_key(eq, remap(re, &rl)));
                    }
                    if !lk.is_empty() {
                        hash = Some((lk, rk));
                    }
                }
                // (Every join method's create function orders them.)
                let gates = !matches!(jt, Jt::Left | Jt::Right | Jt::Full | Jt::Anti | Jt::RightAnti);
                cond = crate::sql::binder::optimize::order_qual_clauses(cond, Some(self.secured()), gates, self.pl.ctx);
                // The columns of the clauses a parameterized inner scan enforces stay in
                // the join's row (their attr_needed).
                let mut kept = Vec::new();
                // So do an equivalence class's columns from a side that hasn't all its
                // FROM items yet: they are needed up to the join of them all (its
                // ec_relids).
                // (A PlaceHolderVar an inner join's equality equates with a class's column is
                // a member of that class to Postgres: the class's ec_relids take its
                // ph_eval_at, and every member's columns are needed up to them,
                // generate_base_implied_equalities_no_const.)
                let phv_eqs: Vec<(usize, u32)> = if self.phvs.is_empty() {
                    Vec::new()
                } else {
                    self.clauses
                        .iter()
                        .filter(|c| !c.on && c.sj.is_none())
                        .filter_map(|c| {
                            let (a, b, _, _) = c.eq.as_ref()?;
                            let (x, y) = (key_col(a)?, key_col(b)?);
                            match (self.phv(x), self.phv(y)) {
                                (None, Some(p)) if x < self.ec.len() => Some((self.ec[x], p.eval_at)),
                                (Some(p), None) if y < self.ec.len() => Some((self.ec[y], p.eval_at)),
                                _ => None,
                            }
                        })
                        .collect()
                };
                if self.clauses.iter().any(|c| c.derived) || !phv_eqs.is_empty() {
                    let members = self.ec_members();
                    let ec_leaves = |e: usize| {
                        members
                            .iter()
                            .filter(|&&g| self.m_ec(g) == e)
                            .fold(0u32, |m, &g| m | (1u32 << self.m_leaf(g)))
                            | phv_eqs.iter().filter(|(c, _)| *c == e).fold(0u32, |m, (_, at)| m | at)
                    };
                    for &g in members.iter() {
                        for side in [outer.set, inner.set] {
                            let lg = 1u32 << self.m_leaf(g);
                            if lg & side != 0 && ec_leaves(self.m_ec(g)) & !side != 0 {
                                // (An expression member: the columns it reads.)
                                for c in self.m_columns(g) {
                                    if let Some(i) = pos(&both, c)
                                        && !kept.contains(&i)
                                    {
                                        kept.push(i);
                                    }
                                }
                            }
                        }
                    }
                }
                for cols in &self.kept_at {
                    let at = cols.iter().fold(0u32, |m, &g| m | self.leaves_of(&Expr::Col(g, DataType::Unknown)));
                    if at & !p.set == 0 && at & outer.set != 0 && at & inner.set != 0 {
                        for &g in cols {
                            if let Some(i) = pos(&both, g)
                                && !kept.contains(&i)
                            {
                                kept.push(i);
                            }
                        }
                    }
                }
                // (And those a parameterized inner join enforces below it that join it to
                // the outer side: their Vars are needed at the clause's own relids, which
                // the inner relation's don't cover, so its target list has them,
                // build_joinrel_tlist over attr_needed.)
                let inner_enforced: Vec<usize> = match &inner.memoized().node {
                    JNode::Scan { enforced, .. } | JNode::Append { enforced, .. } => enforced.clone(),
                    JNode::Join { .. } if inner.req & outer.set != 0 => enforced_of(inner.memoized()).to_vec()
                        .into_iter()
                        .filter(|&ci| self.clauses[ci].leaves & outer.set != 0)
                        .collect(),
                    _ => Vec::new(),
                };
                {
                    for &ci in &inner_enforced {
                        for g in self.clauses[ci].expr.columns() {
                            if let Some(i) = pos(&both, g)
                                && !kept.contains(&i)
                            {
                                kept.push(i);
                            }
                        }
                    }
                }
                // A parameterized inner scan: the outer values it reads. (A hash or merge
                // join passes none: its inputs' values come from a nested loop above.)
                let params: Vec<Expr> = match &lateral_params {
                    Some(ps) => ps.iter().map(|e| remap(e, &ll)).collect(),
                    None => passed.iter().map(|e| self.param_ref(e, &ll)).collect(),
                };
                // (A Memoize has every value the inner side reads by name as a key: rows cached under fewer would
                // be another value's. A key that is an expression of it stands for it only where the clause with
                // that expression is all that reads it: `o.x / 3` doesn't tell apart what a PlaceHolderVar makes
                // of o.x.)
                // (And its keys are told apart by their bytes then: what the inner side makes of such a value isn't
                // known, extract_lateral_vars_from_PHVs. `1` and `1.0` handed on are two values.)
                let (more_keys, by_bytes): (Vec<Expr>, bool) = match &inner.node {
                    JNode::Memoize { keys, .. } => {
                        let phv = self.phv_outside(inner.memoized().set);
                        let handed = |e: &Expr| phv.iter().any(|x| x.same_as(e));
                        let covered = |e: &Expr| {
                            keys.iter().any(|k| k.same_as(e) || !handed(e) && e.columns().iter().all(|g| k.columns().contains(g)))
                        };
                        let read: Vec<Expr> = places.iter().map(|&(_, k)| passed[k].clone()).collect();
                        let by_bytes = read.iter().any(handed);
                        (read.into_iter().filter(|e| !covered(e)).collect(), by_bytes)
                    }
                    _ => (Vec::new(), false),
                };
                let kind = match jt {
                    Jt::Inner => JoinKind::Inner,
                    Jt::Left => JoinKind::Left,
                    Jt::Right => JoinKind::Right,
                    Jt::Full => JoinKind::Full,
                    Jt::Semi | Jt::RightSemi => JoinKind::Semi,
                    Jt::Anti | Jt::RightAnti => JoinKind::Anti,
                };
                let plan = Plan::Join {
                    kind,
                    left: Arc::new(lp),
                    right: Arc::new(rp),
                    cond: match cond.len() {
                        0 => None,
                        1 => cond.pop(),
                        _ => Some(Expr::And(cond)),
                    },
                    hash,
                    params,
                    nleft,
                    nright,
                    meta: Box::new(JoinMeta {
                        pushed: Vec::new(),
                        merge_dirs,
                        kept,
                        method: Some(*method),
                        material: *material,
                        inner_unique: *inner_unique,
                        rows: Some(*rows),
                        semi: semi.map(|s| (s.outer_match_frac, s.match_count)),
                        indexed: *indexed,
                        scansel: *scansel,
                        swapped,
                        unique_outer: matches!(outer.node, JNode::Unique { .. }),
                        unique_inner: matches!(inner.node, JNode::Unique { .. }),
                        hash_buckets: (*method == JoinMethod::Hash)
                            .then(|| joins::hash_table_size(inner.rows, inner.width, &self.g).0),
                        hash_inner: (*method == JoinMethod::Hash).then_some((inner.rows, inner.width)),
                        hash_bucket: *bucket,
                        hash_carried: if *method == JoinMethod::Hash && !swapped {
                            (0..rl.len()).filter(|&i| self.needed_above(rl[i], inner.set)).collect()
                        } else {
                            Vec::new()
                        },
                        outer_first: *method == JoinMethod::Hash && outer.startup < inner.total,
                        memoize: match &inner.node {
                            JNode::Memoize {
                                keys,
                                binary,
                                singlerow,
                                rescan,
                                ..
                            } => Some(crate::sql::plan::Memo {
                                keys: keys.iter().chain(&more_keys).map(|e| remap(e, &ll)).collect(),
                                binary: *binary || by_bytes || !more_keys.is_empty(),
                                singlerow: *singlerow,
                                rescan: *rescan,
                                tlist: Some((0..rl.len()).filter(|&i| self.needed_above(rl[i], inner.set)).collect()),
                            }),
                            _ => None,
                        },
                        from_call: None,
                        hash_swapped: Vec::new(),
                        ec_written: Vec::new(),
                        on_written: Vec::new(),
                        lateral_quals: Vec::new(),
                        fdw_alt: Default::default(),
                        par_alt: Default::default(),
                        par_alt_cost: Default::default(),
                        ord_alt: Default::default(),
                        ord_alt_start: Default::default(),
                        semi_carried: if kind == JoinKind::Semi {
                            let mut w = 0;
                            for (l, leaf) in self.leaves.iter().enumerate() {
                                if rnode.set >> l & 1 == 0 {
                                    continue;
                                }
                                for k in 0..leaf.ncols {
                                    if self.needed_above(leaf.off + k, p.set) {
                                        w += leaf.cols[k].0;
                                    }
                                }
                            }
                            w
                        } else {
                            0
                        },
                        key_flipped: if kind == JoinKind::Inner { key_flipped } else { Vec::new() },
                        written_kind: None,
                        phv_eval: false,
                        presorted: false,
                        phv_join: false,
                        lifted_by: 0,
                        alias_cols: 0,
                        tlist: self.tlist_order(p.set, &both),
                        explicit: false,
                        from_top: false,
                        bound: Default::default(),
                        bound_pushed: Vec::new(),
                        phv_outer_width: (!phv_params.is_empty()).then_some(outer.width),
                        lateral_sub: false,
                        lateral_flat: false,
                        lateral_held: false,
                        sort_left_out: Vec::new(),
                    }),
                };
                let layout = if matches!(kind, JoinKind::Semi | JoinKind::Anti) {
                    ll
                } else {
                    both
                };
                let plan = if post.is_empty() {
                    plan
                } else {
                    let f: Vec<Expr> = post
                        .iter()
                        .map(|&c| remap(&self.clauses[c].expr, &layout))
                        .collect();
                    let mut f = crate::sql::binder::optimize::order_qual_clauses(f, Some(self.secured()), true, self.pl.ctx);
                    Plan::Filter {
                        input: Arc::new(plan),
                        pred: if f.len() == 1 { f.pop().unwrap() } else { Expr::And(f) },
                    }
                };
                // (The PlaceHolderVars added to the outer side for the parameters only go no
                // further: the join's target list doesn't have them.)
                if !phv_params.is_empty() {
                    let nl0 = nleft - phv_params.len();
                    let mut keep: Vec<usize> = (0..layout.len()).filter(|&i| i < nl0 || i >= nleft).collect();
                    // (In the join relation's target list order, as the join's own would be.)
                    let kept: Vec<usize> = keep.iter().map(|&i| layout[i]).collect();
                    let order = self.tlist_order(p.set, &kept);
                    if !order.is_empty() {
                        keep = order.into_iter().map(|j| keep[j]).collect();
                    }
                    let exprs = keep.iter().map(|&i| Expr::Col(i, self.col_type(layout[i]))).collect();
                    let layout = keep.iter().map(|&i| layout[i]).collect();
                    return (
                        Plan::Project {
                            input: Arc::new(plan),
                            exprs,
                        },
                        layout,
                    );
                }
                (plan, layout)
            }
        }
    }

    /// Whether a relation of the level has row-level security quals (its qual_security_level).
    fn secured(&self) -> bool {
        self.leaves.iter().any(|l| {
            let own = l.scan.as_ref().and_then(|(s, _)| s.filter.as_ref()).is_some_and(crate::sql::binder::optimize::holds_security_quals);
            own || l.scan.is_none() && crate::sql::binder::optimize::level_secured(&l.plan)
        })
    }

    fn col_type(&self, g: usize) -> DataType {
        if let Some(p) = self.phv(g) {
            return p.expr.ty();
        }
        let l = self.leaf_of[g];
        let leaf = &self.leaves[l];
        match &leaf.scan {
            Some((s, _)) if g - leaf.off < s.table.columns.len() => {
                s.table.columns[g - leaf.off].ty.clone()
            }
            // (A leaf planned already: the column's type as the clauses read it.)
            _ => {
                let mut found = None;
                for c in &self.clauses {
                    c.expr.walk(&mut |x| {
                        if let Expr::Col(i, t) = x
                            && *i == g
                            && found.is_none()
                        {
                            found = Some(t.clone());
                        }
                    });
                    if found.is_some() {
                        break;
                    }
                }
                found.unwrap_or(DataType::Unknown)
            }
        }
    }
}

/// Whether `=` on the type is hash-joinable in Postgres (oprcanhash; arrays and composites
/// by their elements', `catalog::userobj::type_hashable`).
fn pg_hashjoinable(t: &DataType) -> bool {
    memo_hashable(t)
}

/// Whether a Memoize can hash a cache key of this type (the type cache has a hash function
/// and an equality operator for it: check_memoizable, paraminfo_get_equal_hashops).
pub(super) fn memo_hashable(t: &DataType) -> bool {
    crate::catalog::userobj::type_hashable(t, &|_| false)
}

// ── entry ──

/// The leaves and clauses of the join group at `p`: inner joins (no LATERAL) gathered
/// into one, or an outer / semi / anti join's two sides.
fn gather(
    p: &Plan,
    off: usize,
    leaves: &mut Vec<(Plan, usize)>,
    clauses: &mut Vec<(Expr, bool)>,
    top: bool,
    phvs: &mut Vec<(usize, Expr, u32, u32)>,
    lim: Limits,
    // The subtree's joinlist (deconstruct_recurse's), appended; None: a side of JOIN
    // syntax kept apart by join_collapse_limit is one leaf, planned as a group of its
    // own (a tree of more items than a group holds).
    mut jl: Option<&mut Vec<JItem>>,
) {
    // A pulled-up subquery's inner join computing PlaceHolderVars (an outer join above
    // nulled it as written): its relations are the group's.
    if !top
        && let Some((input, exprs, n)) = crate::sql::plan::phv_projection(p)
        && match &**input {
            Plan::Join { kind, params, .. } => *kind == JoinKind::Inner && params.is_empty(),
            Plan::Filter { .. } | Plan::Scan(_) => true,
            _ => false,
        }
        && leaves.len() < 31
    {
        let first = leaves.len();
        match &**input {
            Plan::Filter { input: j, pred } if matches!(&**j, Plan::Join { kind: JoinKind::Inner, params, .. } if params.is_empty()) => {
                gather(j, off, leaves, clauses, false, phvs, lim, jl.as_deref_mut());
                let mut parts = Vec::new();
                conjuncts(pred.clone(), &mut parts);
                for e in parts {
                    clauses.push((e.shift_cols(off as isize), false));
                }
            }
            Plan::Filter { .. } => {
                if let Some(jl) = jl {
                    jl.push(JItem::Leaf(leaves.len()));
                }
                leaves.push((p.clone(), off));
                return;
            }
            j => gather(j, off, leaves, clauses, false, phvs, lim, jl.as_deref_mut()),
        }
        let scope = (first..leaves.len()).fold(0u32, |m, i| m | (1u32 << i));
        for (i, e) in exprs.iter().enumerate() {
            phvs.push((off + n + i, e.clone().shift_cols(off as isize), scope, 0));
        }
        return;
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
        && params.is_empty()
        && (*kind == JoinKind::Inner || top)
        // (A function called in FROM: one relation, its Function Scan.)
        && meta.from_call.is_none()
    {
        let inner_only = *kind == JoinKind::Inner;
        // deconstruct_recurse: JOIN syntax whose sides together are more items than
        // join_collapse_limit isn't folded into one join problem; a side of several items
        // is a problem of its own (a leaf planned as its group).
        let sizes = (inner_only && jl.is_none() && join_expr(meta))
            .then(|| (joinlist_len(left, lim.join), joinlist_len(right, lim.join)))
            .filter(|(l, r)| l + r > lim.join);
        if let Some((nl, nr)) = sizes {
            for (side, o, n) in [(left, off, nl), (right, off + nleft, nr)] {
                if n > 1 {
                    leaves.push(((**side).clone(), o));
                } else {
                    gather(side, o, leaves, clauses, false, phvs, lim, None);
                }
            }
        } else if inner_only {
            match jl.as_deref_mut() {
                Some(jl) => {
                    let (mut ll, mut rl) = (Vec::new(), Vec::new());
                    let jx = join_expr(meta);
                    let llim = if jx { lim.item() } else { lim.left_of_comma(left) };
                    gather(left, off, leaves, clauses, false, phvs, llim, Some(&mut ll));
                    gather(right, off + nleft, leaves, clauses, false, phvs, lim.item(), Some(&mut rl));
                    if jx {
                        jl.extend(join_expr_list(ll, rl, lim.join));
                    } else {
                        jl.extend(comma_list(left, ll, rl, lim));
                    }
                }
                None => {
                    gather(left, off, leaves, clauses, false, phvs, lim, None);
                    gather(right, off + nleft, leaves, clauses, false, phvs, lim, None);
                }
            }
        } else {
            if let Some(jl) = jl.as_deref_mut() {
                jl.push(JItem::Leaf(leaves.len()));
                jl.push(JItem::Leaf(leaves.len() + 1));
            }
            leaves.push(((**left).clone(), off));
            leaves.push(((**right).clone(), off + nleft));
        }
        if let Some(c) = cond {
            let mut parts = Vec::new();
            conjuncts(c.clone(), &mut parts);
            for e in parts {
                clauses.push((e.shift_cols(off as isize), !inner_only));
            }
        }
        if let Some((lk, rk)) = hash {
            // reconsider_outer_join_clauses: an outer join's clauses with the outer side's
            // value on the left come back first, those with it on the right after them.
            let mut order: Vec<usize> = (0..lk.len()).collect();
            let swapped = |i: usize| meta.hash_swapped.get(i) == Some(&true);
            match kind {
                JoinKind::Left => order.sort_by_key(|&i| swapped(i)),
                JoinKind::Right => order.sort_by_key(|&i| !swapped(i)),
                _ => {}
            }
            for i in order {
                let (a, b) = (&lk[i], &rk[i]);
                // A key wrapped to fail hashing (no collation) is an `=` that fails comparing;
                // one hashing a nondeterministic collation's sort keys, an `=` under it.
                let (a, bad, coll) = crate::sql::binder::hash_key_operand(a);
                let (b, _, _) = crate::sql::binder::hash_key_operand(b);
                let a = a.shift_cols(off as isize);
                let b = b.shift_cols((off + nleft) as isize);
                // (An outer join's clause as written; an inner or semi join's comes from
                // its equivalence class, outer side first: as a planned one had it.)
                let (a, b) = if !inner_only
                    && matches!(kind, JoinKind::Left | JoinKind::Right | JoinKind::Full | JoinKind::Anti)
                    && meta.hash_swapped.get(i) == Some(&true)
                    || inner_only && meta.key_flipped.get(i) == Some(&true)
                {
                    (b, a)
                } else {
                    (a, b)
                };
                let ty = a.ty();
                // Rebuild `a = b` with the `=` the binder found for it.
                let eq = if ty.without_typmod() != b.ty().without_typmod() {
                    crate::sql::func::planner_op("=", &ty, &b.ty()).ok().map(|r| r.def)
                } else {
                    equality_for(&ty).or_else(|| crate::sql::func::family_op("=", &ty).ok().map(|r| r.def))
                };
                if eq.is_none() {
                    GATHER_FAILED.with(|f| f.set(true));
                }
                if let Some(eq) = eq {
                    let e = crate::sql::binder::eq_under(Expr::Call(eq, vec![a, b], DataType::Bool), coll);
                    let e = if bad {
                        crate::sql::binder::indeterminate_eq(e)
                    } else {
                        e
                    };
                    clauses.push((e, !inner_only));
                }
            }
        }
        return;
    }
    // A pulled-up subquery's WHERE over its inner joins (`lift`): its clauses are the
    // tree's. (Or a clause pushed down onto one computing PlaceHolderVars.)
    if !top
        && let Plan::Filter { input, pred } = p
        && (matches!(&**input, Plan::Join { kind: JoinKind::Inner, params, meta, .. } if params.is_empty() && meta.from_call.is_none())
            || crate::sql::plan::phv_projection(input).is_some())
        && outerjoins::absorbable(pred)
    {
        gather(input, off, leaves, clauses, false, phvs, lim, jl);
        let mut parts = Vec::new();
        conjuncts(pred.clone(), &mut parts);
        for e in parts {
            clauses.push((e.shift_cols(off as isize), false));
        }
        return;
    }
    if let Some(jl) = jl {
        jl.push(JItem::Leaf(leaves.len()));
    }
    leaves.push((p.clone(), off));
}

/// An inner join that is JOIN syntax (a JoinExpr, which join_collapse_limit asks about):
/// written so, or an outer join reduce_outer_joins made an inner one.
pub(super) fn join_expr(meta: &JoinMeta) -> bool {
    meta.explicit || meta.written_kind.is_some_and(|k| k != JoinKind::Inner)
}

/// The equalities as written its joins distribute (`JoinMeta::ec_written`), over the
/// group's row, in deconstruct_jointree's order: a join's sides' before its own; a semi
/// join's (pull_up_sublinks') own equalities at its place, its right side at the virtual
/// columns `outerjoins::walk` gives it (`virt`, past the tree's row).
fn written_eqs(p: &Plan, off: usize, virt: &mut usize, semis: bool, out: &mut Vec<Expr>) {
    match p {
        Plan::Join { kind, left, right, nleft, cond, hash, meta, .. } => {
            written_eqs(left, off, virt, semis, out);
            let semi = matches!(kind, JoinKind::Semi | JoinKind::Anti);
            let roff = if semi {
                let r = *virt;
                *virt += crate::sql::binder::plan_width(right);
                r
            } else {
                off + nleft
            };
            written_eqs(right, roff, virt, semis, out);
            let nl = *nleft;
            let map = |e: &Expr| {
                e.clone()
                    .transform(&mut |x| {
                        Ok(match x {
                            Expr::Col(c, t) if c < nl => Expr::Col(off + c, t),
                            Expr::Col(c, t) => Expr::Col(roff + (c - nl), t),
                            x => x,
                        })
                    })
                    .expect("a join's clause over the group's row")
            };
            // (A semi join's: the sub-select's WHERE as written, `sublink::exists_join`, in a
            // group of semi joins.)
            if !semi || semis {
                out.extend(meta.ec_written.iter().map(map));
            }
            if *kind == JoinKind::Semi && semis {
                if let Some(c) = cond {
                    let mut parts = Vec::new();
                    conjuncts(c.clone(), &mut parts);
                    out.extend(crate::sql::binder::optimize::written_equalities(&parts).iter().map(map));
                }
                if let Some((lk, rk)) = hash {
                    for (i, (a, b)) in lk.iter().zip(rk).enumerate() {
                        let (a, _, _) = crate::sql::binder::hash_key_operand(a);
                        let (b, _, _) = crate::sql::binder::hash_key_operand(b);
                        let (a, b) = (a.shift_cols(off as isize), b.shift_cols(roff as isize));
                        let (a, b) = if meta.hash_swapped.get(i) == Some(&true) { (b, a) } else { (a, b) };
                        // (Only the operands matter here: `ec_members` reads them.)
                        if let Some(eq) = equality_for(&a.ty()) {
                            out.push(Expr::Call(eq, vec![a, b], DataType::Bool));
                        }
                    }
                }
            }
        }
        Plan::Filter { input, .. } => written_eqs(input, off, virt, semis, out),
        _ => {}
    }
}

/// The items of `p`'s joinlist as deconstruct_recurse makes it (`gather`'s leaves): an
/// explicit inner join's sides folded within `limit` (join_collapse_limit), else its two
/// parts; anything else one item.
fn joinlist_len(p: &Plan, limit: usize) -> usize {
    match p {
        Plan::Join {
            kind: JoinKind::Inner,
            left,
            right,
            params,
            meta,
            ..
        } if params.is_empty() && meta.from_call.is_none() => {
            let n = joinlist_len(left, limit) + joinlist_len(right, limit);
            if join_expr(meta) && n > limit { 2 } else { n }
        }
        Plan::Filter { input, pred }
            if matches!(&**input, Plan::Join { kind: JoinKind::Inner, params, meta, .. } if params.is_empty() && meta.from_call.is_none())
                && outerjoins::absorbable(pred) =>
        {
            joinlist_len(input, limit)
        }
        _ => 1,
    }
}

/// What the binder's `=` for a type depends on: the catalog and the search path. (A `Weak`
/// keeps the catalog's allocation, so no later catalog can take its address.)
type EqScope = (std::sync::Weak<crate::catalog::Catalog>, crate::catalog::names::SearchPath);

thread_local! {
    /// A join tree's hash key couldn't be rebuilt as a clause while gathering its group
    /// (`gather`, `outerjoins::gather_group`): the tree isn't taken as one.
    static GATHER_FAILED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

thread_local! {
    /// `=` operators met in join clauses, by type (to rebuild hash keys as clauses), as the
    /// binder resolved them in their scope: another catalog (after DDL, a rollback, in
    /// another database) or search path may resolve another one. Every planning that
    /// rebuilds hash keys (`gather_group`, `gather`) calls `remember_equalities` first,
    /// which starts the list over for a new scope.
    static EQ_OPS: std::cell::RefCell<(Option<EqScope>, Vec<(DataType, Arc<FuncDef>)>)> =
        const { std::cell::RefCell::new((None, Vec::new())) };
}

fn equality_for(t: &DataType) -> Option<Arc<FuncDef>> {
    EQ_OPS.with(|m| {
        m.borrow()
            .1
            .iter()
            .find(|(x, _)| x.without_typmod() == t.without_typmod())
            .map(|(_, d)| d.clone())
    })
}

fn remember_equalities(p: &Plan, ctx: &ExecCtx) {
    // (What was resolved for another catalog or search path goes.)
    EQ_OPS.with(|m| {
        let mut m = m.borrow_mut();
        let cat = ctx.catalog();
        if !m.0.as_ref().is_some_and(|(c, path)| std::ptr::eq(c.as_ptr(), Arc::as_ptr(&cat)) && *path == ctx.search_path) {
            *m = (Some((Arc::downgrade(&cat), ctx.search_path.clone())), Vec::new());
        }
    });
    // The hash keys' types: an `=` for each, as the binder would resolve it.
    let mut types = Vec::new();
    // (Through every node: a filter or projection between two joins too, whose lower
    // join's keys are rebuilt as clauses all the same.)
    fn walk_types(p: &Plan, out: &mut Vec<DataType>) {
        if let Plan::Join { hash: Some((lk, _)), .. } = p {
            out.extend(lk.iter().map(|e| e.ty()));
        }
        for c in crate::sql::explain::plan_inputs(p) {
            walk_types(c, out);
        }
    }
    walk_types(p, &mut types);
    for t in types {
        if equality_for(&t).is_some() {
            continue;
        }
        let mut b = crate::sql::binder::Binder::new(ctx, Vec::new());
        let (x, y) = (Expr::Col(0, t.clone()), Expr::Col(1, t.clone()));
        if let Ok(Expr::Call(d, ..)) = b.builtin_binop("=", x, y) {
            // (Of the type alone. The binder knows no column here and takes the database's collation: whose it is, the keys say,
            // `clause_ident`, and one that isn't deterministic goes with the key, `eq_under`. An array's leaves out bpchar's blanks.)
            let d = match d.coll.is_some() && !matches!(t, DataType::Array(_)) {
                true => Arc::new(FuncDef { coll: None, ..(*d).clone() }),
                false => d,
            };
            EQ_OPS.with(|m| m.borrow_mut().1.push((t, d)));
        }
    }
}

impl Planner<'_, '_> {
    /// Plan the join group at `p` (whose consumers need `needed`): its order, methods and
    /// the leaves' paths. False when it isn't one the search takes on.
    pub(super) fn plan_joins(&self, p: &mut Plan, needed: &[bool]) -> bool {
        self.plan_joins_ordered(p, needed, None).is_some()
    }

    /// `plan_joins` under a LIMIT (no order): the cheapest path for the rows it reads.
    pub(super) fn plan_joins_limited(&self, p: &mut Plan, needed: &[bool], lim: Option<(f64, f64)>) -> bool {
        match limit_order(lim) {
            Some(order) => self.plan_joins_ordered(p, needed, Some(&order)).is_some(),
            None => self.plan_joins(p, needed),
        }
    }

    /// A WHERE filter over a join tree with outer joins inside: its clauses join the
    /// group, checked as low as the outer joins allow. False (nothing done) otherwise.
    pub(super) fn plan_filtered_join(&self, p: &mut Plan, needed: &[bool], lim: Option<(f64, f64)>) -> bool {
        let Plan::Filter { input, pred } = p else {
            return false;
        };
        if !matches!(&**input, Plan::Join { params, kind, .. } if params.is_empty() && *kind != JoinKind::Full) {
            return false;
        }
        let mut parts = Vec::new();
        conjuncts(pred.clone(), &mut parts);
        let (absorb, keep): (Vec<Expr>, Vec<Expr>) = parts.into_iter().partition(|e| {
            !e.is_volatile()
                && !e.columns().is_empty()
                && !crate::sql::explain::plan_volatile(&Plan::Filter {
                    input: Arc::new(Plan::One),
                    pred: e.clone(),
                })
                && {
                    let mut sub = false;
                    e.walk(&mut |x| sub |= matches!(x, Expr::Subquery(_)));
                    !sub
                }
        });
        if absorb.is_empty() {
            return false;
        }
        remember_equalities(input, self.ctx);
        let Some(g) = outerjoins::gather_group(input, &[], Limits::read(self.ctx)) else {
            return false;
        };
        if g.sjs.is_empty() {
            return false;
        }
        let w = crate::sql::binder::plan_width(input);
        let mut need = needed.to_vec();
        need.resize(w, false);
        for e in &keep {
            mark(&mut need, e);
        }
        let mut join = (**input).clone();
        self.absorbed.replace(absorb);
        let order = limit_order(lim).filter(|o| o.limit.is_some_and(|l| super::cursor_fraction(l.0).is_some()));
        let done = self.plan_joins_with(&mut join, &need, order.as_ref(), &[]).is_some();
        self.absorbed.take();
        if !done {
            return false;
        }
        *p = match keep.len() {
            0 => join,
            1 => Plan::Filter {
                input: Arc::new(join),
                pred: keep.into_iter().next().unwrap(),
            },
            _ => Plan::Filter {
                input: Arc::new(join),
                pred: Expr::And(keep),
            },
        };
        true
    }

    /// A Sort over a join group (through projections): plan the group for that order.
    /// Whether the group was planned here (the Sort removed when its rows come in order).
    pub(super) fn ordered_join(
        &self,
        p: &mut Plan,
        needed: &[bool],
        lim: Option<(f64, f64)>,
    ) -> bool {
        let Plan::Sort { input, keys } = p else {
            return false;
        };
        if keys.iter().any(|k| k.using.is_some()) {
            return false;
        }
        // Down the projections to the join, the keys and the needed columns mapped along.
        let mut key_exprs: Vec<Expr> = keys.iter().map(|k| k.expr.clone()).collect();
        let dirs: Vec<(bool, bool)> = keys.iter().map(|k| (k.desc, k.nulls_first)).collect();
        let mut need = needed.to_vec();
        let mut proj_width: Option<Vec<Expr>> = None;
        let mut cur = take(input);
        loop {
            match cur {
                Plan::Project { input, exprs } => {
                    key_exprs = key_exprs
                        .into_iter()
                        .map(|k| {
                            k.transform(&mut |e| {
                                Ok(match e {
                                    Expr::Col(i, t) => {
                                        exprs.get(i).cloned().unwrap_or(Expr::Col(i, t))
                                    }
                                    e => e,
                                })
                            })
                            .unwrap()
                        })
                        .collect();
                    if proj_width.is_none() {
                        proj_width = Some(exprs.clone());
                    }
                    let iw = crate::sql::binder::plan_width(input);
                    let mut n = vec![false; iw];
                    for (i, e) in exprs.iter().enumerate() {
                        if need.get(i).copied().unwrap_or(true) {
                            mark(&mut n, e);
                        }
                    }
                    need = n;
                    cur = take(input);
                }
                Plan::Join { .. } => break,
                _ => return false,
            }
        }
        let mut okeys = Vec::new();
        let mut complete = true;
        for (e, (desc, nf)) in key_exprs.iter().zip(&dirs) {
            match e {
                Expr::Col(g, _) => okeys.push((*g, *desc, *nf)),
                _ => {
                    complete = false;
                    break;
                }
            }
        }
        // The sort input's width: its projection's (column widths are the leaves').
        let order = Order {
            keys: okeys,
            complete,
            limit: lim,
            width: 0,
            hint: false,
        };
        let w_exprs = proj_width.unwrap_or_default();
        let Some(sorted) = self.plan_joins_with(cur, &need, Some(&order), &w_exprs) else {
            return false;
        };
        if sorted {
            let Plan::Sort { input, keys } = std::mem::replace(p, Plan::One) else {
                unreachable!()
            };
            *p = Arc::try_unwrap(input).unwrap_or_else(|a| (*a).clone());
            super::note_left_out(p, keys);
        }
        true
    }

    /// A grouping over a join group (through projections): the group planned with the
    /// GROUP BY keys as its query order (standard_qp_callback's group_pathkeys), the
    /// ORDER BY's directions on the keys it starts with (`dirs`: per group key).
    pub(super) fn grouped_join(&self, p: &mut Plan, needed: &[bool], dirs: &super::GroupDirs) -> bool {
        let (dirs, named) = (&dirs.0, &dirs.1);
        let mut need = super::child_needs(p, needed).pop().unwrap_or_default();
        // (A DISTINCT's keys are its columns: standard_qp_callback's distinct_pathkeys.)
        let (input, groups): (&mut Arc<Plan>, Vec<Expr>) = match p {
            Plan::Agg {
                input,
                groups,
                sets: None,
                ..
            } => {
                let g = groups.clone();
                (input, g)
            }
            Plan::Distinct { input, on: None, .. } => {
                let w = crate::sql::binder::plan_width(input);
                (input, (0..w).map(|i| Expr::Col(i, DataType::Unknown)).collect())
            }
            _ => return false,
        };
        if groups.is_empty() {
            return false;
        }
        // The GROUP BY's order: the ORDER BY's keys first (preprocess_groupclause).
        let mut order: Vec<(usize, bool, bool)> = Vec::new();
        for &(i, d, nf) in dirs {
            if i < groups.len() && !order.iter().any(|o| o.0 == i) {
                order.push((i, d, nf));
            }
        }
        for i in 0..groups.len() {
            if !order.iter().any(|o| o.0 == i) {
                order.push(named.iter().find(|n| n.0 == i).copied().unwrap_or((i, false, false)));
            }
        }
        let mut key_exprs: Vec<Expr> = order.iter().map(|o| groups[o.0].clone()).collect();
        let mut proj_width: Option<Vec<Expr>> = None;
        let mut cur = take(input);
        loop {
            match cur {
                Plan::Project { input, exprs } => {
                    key_exprs = key_exprs
                        .into_iter()
                        .map(|k| {
                            k.transform(&mut |e| {
                                Ok(match e {
                                    Expr::Col(i, t) => {
                                        exprs.get(i).cloned().unwrap_or(Expr::Col(i, t))
                                    }
                                    e => e,
                                })
                            })
                            .unwrap()
                        })
                        .collect();
                    if proj_width.is_none() {
                        proj_width = Some(exprs.clone());
                    }
                    let iw = crate::sql::binder::plan_width(input);
                    let mut n = vec![false; iw];
                    for (i, e) in exprs.iter().enumerate() {
                        if need.get(i).copied().unwrap_or(true) {
                            mark(&mut n, e);
                        }
                    }
                    need = n;
                    cur = take(input);
                }
                Plan::Join { .. } => break,
                _ => return false,
            }
        }
        // (group_pathkeys after remove_useless_groupby_columns: no key a table's unique key
        // among them determines.)
        let redundant = crate::sql::explain::unique_key_redundant(&self.cat, key_exprs.len(), &|k| match super::key_operand(&key_exprs[k]) {
            Expr::Col(g, _) => group_col_table(cur, *g).and_then(|(t, c)| Some((t, c, crate::sql::explain::relation_of(cur, *g)?))),
            _ => None,
        });
        let mut okeys = Vec::new();
        let mut complete = true;
        for ((e, o), _) in key_exprs.iter().zip(&order).zip(&redundant).filter(|(_, r)| !**r) {
            match key_operand(e) {
                Expr::Col(g, _) => okeys.push((*g, o.1, o.2)),
                _ => {
                    complete = false;
                    break;
                }
            }
        }
        if okeys.is_empty() {
            return false;
        }
        let order = Order {
            keys: okeys,
            complete,
            limit: None,
            width: 0,
            hint: true,
        };
        let w_exprs = proj_width.unwrap_or_default();
        self.plan_joins_with(cur, &need, Some(&order), &w_exprs).is_some()
    }

    /// The member scans of an inheritance Append (each a table scan, maybe under the
    /// projection to the parent's columns); None when one is something else.
    fn members(&self, inputs: &[Arc<Plan>], lneed: &[bool]) -> Option<Vec<Member>> {
        let mut out = Vec::new();
        for (i, inp) in inputs.iter().enumerate() {
            let (sp, proj) = match &**inp {
                Plan::Empty { .. } => continue,
                // (A FROM-less arm: `Leaf::fromless`.)
                p if fromless_arm(p).is_some() => continue,
                Plan::Scan(sp) => (sp, None),
                Plan::Project { input, exprs } => match &**input {
                    Plan::Scan(sp) => (sp, Some(exprs)),
                    _ => return None,
                },
                _ => return None,
            };
            if sp.sample.is_some() || sp.current_of.is_some() || sp.table.partkey.is_some() {
                return None;
            }
            let map: Vec<Option<usize>> = (0..lneed.len())
                .map(|k| match proj {
                    None => Some(k),
                    Some(ex) => match ex.get(k) {
                        Some(Expr::Col(j, _)) => Some(*j),
                        _ => None,
                    },
                })
                .collect();
            let exprs: Vec<Option<Expr>> = (0..lneed.len())
                .map(|k| match proj {
                    None => sp.table.columns.get(k).map(|c| Expr::Col(k, c.ty.clone())),
                    Some(ex) => ex.get(k).filter(|e| {
                        let mut plain = !e.is_volatile() && !e.has_outer_refs();
                        e.walk(&mut |x| {
                            plain &= !matches!(x, Expr::Subquery(_) | Expr::Param(..))
                        });
                        plain
                    }).cloned(),
                })
                .collect();
            let mut scan = (**sp).clone();
            scan.access = Access::Unplanned;
            let sw = crate::sql::binder::plan_width(&Plan::Scan(Box::new(scan.clone())));
            let mut cneed = vec![false; sw];
            match proj {
                None => {
                    for (k, n) in lneed.iter().enumerate() {
                        if *n && k < sw {
                            cneed[k] = true;
                        }
                    }
                }
                Some(ex) => {
                    for (k, e) in ex.iter().enumerate() {
                        if lneed.get(k).copied().unwrap_or(true) {
                            mark(&mut cneed, e);
                        }
                    }
                }
            }
            let rel = self.rel(&scan, &cneed)?;
            out.push(Member {
                input: i,
                scan,
                rel,
                map,
                exprs,
            });
        }
        (!out.is_empty()).then_some(out)
    }

    /// `plan_joins_with` over the lifted group, its columns put back by the lifted map.
    fn plan_lifted(
        &self,
        p: &mut Plan,
        l: lift::Lifted,
        needed: &[bool],
        order: Option<&Order>,
        sort_exprs: &[Expr],
    ) -> Option<bool> {
        let lift::Lifted { plan: mut lp, map, results } = l;
        // (Clauses the lifting put over a scan or an inheritance tree: its quals, each
        // member's, to be pruned with.)
        fn sink(cat: &crate::catalog::Catalog, p: &mut Plan) {
            match p {
                Plan::Join { left, right, .. } => {
                    sink(cat, Arc::make_mut(left));
                    sink(cat, Arc::make_mut(right));
                }
                Plan::Filter { input, .. }
                    if matches!(&**input, Plan::Scan(_) | Plan::Append { inh: Some(_), .. }) =>
                {
                    let Plan::Filter { input, pred } = std::mem::replace(p, Plan::One) else {
                        unreachable!()
                    };
                    let i = Arc::try_unwrap(input).unwrap_or_else(|a| (*a).clone());
                    *p = crate::sql::binder::optimize::add_filter(cat, i, pred);
                }
                _ => {}
            }
        }
        sink(&self.cat, &mut lp);
        self.fold_lifted(&mut lp);
        let lw = crate::sql::binder::plan_width(&lp);
        let mut need = vec![false; lw];
        for (i, e) in map.iter().enumerate() {
            if needed.get(i).copied().unwrap_or(true) {
                mark(&mut need, e);
            }
        }
        // The order's keys while they stay columns.
        let order2 = order.map(|o| {
            let mut keys = Vec::new();
            let mut complete = o.complete;
            for &(g, d, nf) in &o.keys {
                match map.get(g) {
                    Some(Expr::Col(j, _)) => keys.push((*j, d, nf)),
                    _ => {
                        complete = false;
                        break;
                    }
                }
            }
            Order {
                keys,
                complete,
                limit: o.limit,
                width: o.width,
                hint: o.hint,
            }
        });
        let order2 = order2.filter(|o| !o.keys.is_empty() || o.complete);
        let sort2: Vec<Expr> = sort_exprs.iter().map(|e| lift::subst(e, &map)).collect();
        // (WHERE clauses the group takes in: over the lifted row too.)
        let extra = self.absorbed.take();
        self.absorbed
            .replace(extra.iter().map(|e| lift::subst(e, &map)).collect());
        // (An empty relation removed, one leaf left: planned as it is.)
        if !matches!(lp, Plan::Join { .. }) {
            self.absorbed.take();
            if !extra.is_empty() {
                lp = Plan::Filter {
                    input: Arc::new(lp),
                    pred: Expr::And(extra.iter().map(|e| lift::subst(e, &map)).collect()),
                };
            }
            self.walk(&mut lp, &need, None);
            *p = Plan::Project {
                input: Arc::new(lp),
                exprs: map,
            };
            self.note_lifted(p);
            return Some(false);
        }
        let orig_lp = matches!(&*p, Plan::Join { params, .. } if !params.is_empty()).then(|| lp.clone());
        let saved = self.lifting.replace(&lp as *const Plan as usize);
        let r = self.plan_joins_with(&mut lp, &need, order2.as_ref(), &sort2);
        self.lifting.set(saved);
        let Some(sorted) = r else {
            // (Empty relations gone, a LATERAL join of what remains: the tree as it
            // became, its sides planned.)
            if results && matches!(&lp, Plan::Join { params, .. } if !params.is_empty()) {
                self.absorbed.take();
                // (What the join itself reads too, its condition and hash keys.)
                let mut needs = super::child_needs(&lp, &need).into_iter();
                let Plan::Join { left, right, .. } = &mut lp else { unreachable!() };
                self.walk(take(left), &needs.next().expect("a join's left side"), None);
                self.walk(take(right), &needs.next().expect("a join's right side"), None);
                self.mark_lifted_join(&mut lp);
                let input = Arc::new(lp);
                *p = Plan::Project { input, exprs: map };
                return Some(false);
            }
            self.absorbed.replace(extra);
            let r = self.plan_joins_with_unlifted(p, needed, order, sort_exprs);
            // A LATERAL join the search doesn't take on: its lifted form all the same
            // (its scan returns the relation's columns, then its PlaceHolderVars).
            if r.is_none()
                && matches!(&*p, Plan::Join { params, .. } if !params.is_empty())
                && let Some(mut orig) = orig_lp
            {
                // (Not lifted again when the walk comes to it.)
                self.mark_lifted_join(&mut orig);
                let input = Arc::new(orig);
                *p = Plan::Project { input, exprs: map };
            }
            return r;
        };
        let sorted = sorted && order2.as_ref().is_some_and(|o| o.complete) == order.is_some_and(|o| o.complete);
        let computed = map.iter().any(|e| !matches!(e, Expr::Col(..)));
        *p = match lp {
            Plan::Project { input, exprs } => Plan::Project {
                input,
                exprs: map.iter().map(|e| lift::subst(e, &exprs)).collect(),
            },
            lp => Plan::Project {
                input: Arc::new(lp),
                exprs: map,
            },
        };
        if computed {
            self.note_lifted(p);
        }
        Some(sorted)
    }

    /// A join planned as a lifted group's tree: this planning doesn't lift it again.
    fn mark_lifted_join(&self, p: &mut Plan) {
        if let Plan::Join { meta, .. } = p {
            meta.lifted_by = self.id;
        }
    }

    /// The projection `p` (over a planned lifted group) computes lifted subquery outputs
    /// (`lifted_into_aggs`).
    fn note_lifted(&self, p: &Plan) {
        if let Plan::Project { input, .. } = p {
            self.lifted.borrow_mut().push(Arc::downgrade(input));
        }
    }

    /// `input` is a projection `note_lifted` noted.
    fn is_lifted(&self, input: &Arc<Plan>) -> bool {
        match &**input {
            Plan::Project { input: inner, .. } => {
                self.lifted.borrow().iter().any(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(inner)))
            }
            _ => false,
        }
    }

    /// eval_const_expressions over the clauses and PlaceHolderVars a pulled-up subquery's
    /// values were put into (`1 = 1`, `5 + 0` folded; a clause folded to true gone).
    fn fold_lifted(&self, p: &mut Plan) {
        let fold = |e: &Expr| -> Expr {
            e.clone()
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Call(def, args, ty)
                            if def.volatility == 'i'
                                && !def.is_srf()
                                && !args.is_empty()
                                && args.iter().all(|a| matches!(a, Expr::Const(..))) =>
                        {
                            let call = Expr::Call(def, args, ty.clone());
                            match crate::sql::expr::eval_now(&call, &[], self.ctx) {
                                Ok(v) => Expr::Const(v, ty),
                                Err(_) => call,
                            }
                        }
                        // (A numeric coercion of a constant: its immutable cast function,
                        // `'123'::bigint` of `int48(123)`.)
                        Expr::Cast(x, from, to, b)
                            if matches!(&*x, Expr::Const(..)) && numeric_type(&from) && numeric_type(&to) =>
                        {
                            let cast = Expr::Cast(x, from, to.clone(), b);
                            match crate::sql::expr::eval_now(&cast, &[], self.ctx) {
                                Ok(v) => Expr::Const(v, to),
                                Err(_) => cast,
                            }
                        }
                        x => x,
                    })
                })
                .unwrap_or_else(|_| e.clone())
        };
        let fold_qual = |e: &Expr| -> Option<Expr> {
            let mut parts = Vec::new();
            conjuncts(fold(e), &mut parts);
            parts.retain(|q| !matches!(q, Expr::Const(Value::Bool(true), _)));
            match parts.len() {
                0 => None,
                1 => parts.pop(),
                _ => Some(Expr::And(parts)),
            }
        };
        match p {
            Plan::Join { left, right, cond, params, .. } if params.is_empty() => {
                *cond = cond.as_ref().and_then(fold_qual);
                self.fold_lifted(Arc::make_mut(left));
                self.fold_lifted(Arc::make_mut(right));
            }
            Plan::Filter { input, pred } => {
                self.fold_lifted(Arc::make_mut(input));
                match fold_qual(pred) {
                    Some(f) => *pred = f,
                    None => *p = Arc::unwrap_or_clone(std::mem::replace(input, Arc::new(Plan::One))),
                }
            }
            Plan::Project { input, exprs } => {
                let n = crate::sql::binder::plan_width(input);
                let is_phv = exprs.len() > n
                    && exprs[..n].iter().enumerate().all(|(i, e)| matches!(e, Expr::Col(j, _) if *j == i))
                    && match &**input {
                        Plan::Join { meta, .. } => meta.phv_join,
                        Plan::Filter { input: j, .. } => matches!(&**j, Plan::Join { meta, .. } if meta.phv_join),
                        Plan::Scan(sp) => sp.phv_proj,
                        _ => false,
                    };
                if is_phv {
                    for e in exprs[n..].iter_mut() {
                        *e = fold(e);
                    }
                    self.fold_lifted(Arc::make_mut(input));
                }
            }
            _ => {}
        }
    }

    /// make_group_input_target: below a grouping, the joins return the columns its
    /// aggregates' arguments read (the arguments are the Agg's to compute); a lifted
    /// expression it groups by stays computed below.
    pub(super) fn lifted_into_aggs(&self, p: &mut Plan) {
        // (Asked before the inputs are made mutable, which can move them.)
        let hit = matches!(p, Plan::Agg { input, .. } if self.is_lifted(input));
        for c in crate::sql::explain::plan_inputs_mut(p) {
            self.lifted_into_aggs(Arc::make_mut(c));
        }
        let Plan::Agg { input, groups, aggs, .. } = p else {
            return;
        };
        if !hit {
            return;
        }
        let Plan::Project { input: inner, exprs } = &**input else {
            return;
        };
        let mut grouped: Vec<usize> = Vec::new();
        for g in groups.iter() {
            grouped.extend(g.columns());
        }
        let mut exprs2 = exprs.clone();
        let mut repl: Vec<Option<Expr>> = vec![None; exprs.len()];
        for (i, e) in exprs.iter().enumerate() {
            if matches!(e, Expr::Col(..)) || grouped.contains(&i) {
                continue;
            }
            // The expression over the projection's row: its input columns, added when
            // the projection doesn't return them.
            let over = e
                .clone()
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Col(k, t) => {
                            let at = match exprs2.iter().position(|y| matches!(y, Expr::Col(j, _) if *j == k)) {
                                Some(at) => at,
                                None => {
                                    exprs2.push(Expr::Col(k, t.clone()));
                                    exprs2.len() - 1
                                }
                            };
                            Expr::Col(at, t)
                        }
                        x => x,
                    })
                })
                .unwrap();
            repl[i] = Some(over);
        }
        if repl.iter().all(Option::is_none) {
            return;
        }
        let sub = |e: &Expr| -> Expr {
            e.clone()
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Col(i, t) => match repl.get(i).cloned().flatten() {
                            Some(r) => r,
                            None => Expr::Col(i, t),
                        },
                        x => x,
                    })
                })
                .unwrap()
        };
        for a in aggs.iter_mut() {
            a.args = a.args.iter().map(&sub).collect();
            a.filter = a.filter.as_ref().map(sub);
            a.direct = a.direct.iter().map(&sub).collect();
            for o in a.order_by.iter_mut() {
                o.expr = sub(&o.expr);
            }
        }
        // (What only the aggregates read isn't computed below any more.)
        let mut read = vec![false; exprs2.len()];
        for g in groups.iter() {
            mark(&mut read, g);
        }
        for a in aggs.iter() {
            for e in a.args.iter().chain(&a.direct).chain(&a.filter).chain(a.order_by.iter().map(|o| &o.expr)) {
                mark(&mut read, e);
            }
        }
        for (i, r) in repl.iter().enumerate() {
            if r.is_some() && !read[i] {
                exprs2[i] = Expr::Const(Value::Null, exprs2[i].ty());
            }
        }
        *input = Arc::new(Plan::Project {
            input: inner.clone(),
            exprs: exprs2,
        });
    }

    /// A LATERAL subquery the binder left for the join group above to pull up
    /// (`JoinMeta::lateral_sub`) that the group didn't take in: its level planned apart and
    /// the join's clauses pushed into it then, as the binder plans and joins any other
    /// (`optimize::join`). Through the join tree at `p` (not into other levels).
    pub(in crate::sql::paths) fn settle_laterals(&self, p: &mut Plan) -> bool {
        match p {
            Plan::Join { params, meta, .. } if !params.is_empty() && meta.lateral_held => {
                let Plan::Join { kind, left, right, cond, hash, params, nleft, nright, meta } = std::mem::replace(p, Plan::One)
                else {
                    unreachable!()
                };
                let mut r = Arc::unwrap_or_clone(right);
                crate::sql::plan::undefer_lateral(&mut r);
                self.settle_laterals(&mut r);
                // (As the binder plans a FROM subquery's level: no lock of its own.)
                let _pushed = crate::scoped::set(&super::PUSHED_LEVEL, false, "rowmarks::PUSHED_LEVEL");
                let _own = crate::scoped::set(&super::OWN_LOCK, false, "rowmarks::OWN_LOCK");
                let removed = super::plan_query(self.ctx, &mut r);
                self.removed.set(self.removed.get() + removed);
                let mut l = Arc::unwrap_or_clone(left);
                self.settle_laterals(&mut l);
                let mut j = crate::sql::binder::optimize::join_lateral(&self.cat, kind, l, r, cond, params, nleft, nright, false);
                if let Plan::Join { meta: jm, hash: h, .. } = &mut j {
                    let mut m = meta;
                    m.pushed = std::mem::take(&mut jm.pushed);
                    m.lateral_held = false;
                    *jm = m;
                    if h.is_none() {
                        *h = hash;
                    }
                }
                *p = j;
                true
            }
            Plan::Join { left, right, .. } => {
                let a = self.settle_laterals(Arc::make_mut(left));
                self.settle_laterals(Arc::make_mut(right)) || a
            }
            Plan::Filter { input, .. } | Plan::Project { input, .. } => self.settle_laterals(Arc::make_mut(input)),
            _ => false,
        }
    }

    /// `plan_joins_with` without lifting.
    fn plan_joins_with_unlifted(
        &self,
        p: &mut Plan,
        needed: &[bool],
        order: Option<&Order>,
        sort_exprs: &[Expr],
    ) -> Option<bool> {
        let saved = self.lifting.replace(p as *const Plan as usize);
        let r = self.plan_joins_with(p, needed, order, sort_exprs);
        self.lifting.set(saved);
        r
    }

    fn plan_joins_ordered(&self, p: &mut Plan, needed: &[bool], order: Option<&Order>) -> Option<bool> {
        self.plan_joins_with(p, needed, order, &[])
    }

    /// The clauses over one item of a join group, moved into the item (`plan_joins_with`).
    fn restrict_items(
        &self,
        raw_leaves: &mut [(Plan, usize)],
        raw_clauses: &mut Vec<(Expr, bool)>,
        clause_meta: &mut Vec<(Option<usize>, u32, u32)>,
        group_phvs: &[(usize, Expr, u32, u32)],
        laterals: &[(usize, Vec<Expr>)],
        general: bool,
    ) {
        // (A PlaceHolderVar evaluated at one item: its expression in place.)
        let lw = raw_leaves
            .iter()
            .map(|(lp, off)| off + crate::sql::binder::plan_width(lp))
            .chain(group_phvs.iter().map(|(c, _, _, _)| c + 1))
            .max()
            .unwrap_or(0);
        let mut lo = vec![usize::MAX; lw];
        for (i, (lp, off)) in raw_leaves.iter().enumerate() {
            let n = crate::sql::binder::plan_width(lp);
            for x in lo.iter_mut().take(off + n).skip(*off) {
                *x = i;
            }
        }
        let at = outerjoins::phv_eval_at(group_phvs, &lo);
        let inline_one = |e: &Expr| -> Expr {
            let mut cur = e.clone();
            for _ in 0..=group_phvs.len() {
                let mut changed = false;
                cur = cur
                    .transform(&mut |x| {
                        Ok(match x {
                            Expr::Col(g, t) => match group_phvs.iter().position(|(c, _, _, _)| *c == g) {
                                Some(k) if at[k].1.count_ones() == 1 => {
                                    changed = true;
                                    group_phvs[k].1.clone()
                                }
                                _ => Expr::Col(g, t),
                            },
                            x => x,
                        })
                    })
                    .unwrap();
                if !changed {
                    break;
                }
            }
            cur
        };
        // (The items a clause needs: its columns', its PlaceHolderVars' eval_at.)
        let mask_of = |e: &Expr| -> u32 {
            e.columns().iter().fold(0u32, |m, &g| {
                m | match lo.get(g) {
                    Some(&l) if l != usize::MAX => 1u32 << l.min(31),
                    _ => at.iter().find(|(c, _)| *c == g).map_or(u32::MAX, |x| x.1),
                }
            })
        };
        let mut i = 0;
        while i < raw_clauses.len() {
            // (A clause without items is of the join it was written in, `gather_group`'s scope. When
            // self-join elimination left one item of that join there is none to check it at but those above,
            // an outer join's result: it is the item's.)
            let mask = match mask_of(&raw_clauses[i].0) {
                0 if general => clause_meta.get(i).map_or(0, |m| m.1),
                m => m,
            };
            if mask.count_ones() != 1 {
                i += 1;
                continue;
            }
            let e = inline_one(&raw_clauses[i].0);
            let on = &raw_clauses[i].1;
            let e = &e;
            let (sj, req, nullable) = clause_meta.get(i).copied().unwrap_or((None, 0, 0));
            let cols = e.columns();
            // (The item its columns and PlaceHolderVars are evaluated at, when it reads nothing but that
            // item's columns: not the item a PlaceHolderVar's value comes from (`l.i IS NULL` of
            // `(SELECT o.id i FROM t) l` is no restriction of o), and the item too when the values are all
            // of the queries around, or constants.)
            let own = Some(mask.trailing_zeros() as usize).filter(|&l| {
                raw_leaves.get(l).is_some_and(|(lp, off)| cols.iter().all(|&c| c >= *off && c < off + crate::sql::binder::plan_width(lp)))
            });
            let movable = !*on
                && sj.is_none()
                && nullable == 0
                && (!general || req.count_ones() <= 1)
                && outerjoins::item_clause(e);
            match own {
                Some(l) if movable => {
                    let off = raw_leaves[l].1;
                    let mut q = e.clone().shift_cols(-(off as isize));
                    // (Into a LATERAL item, which its join's values enclose.)
                    if laterals.iter().any(|(li, _)| *li == l) {
                        q = crate::sql::binder::optimize::enclosed(q);
                    }
                    let lp = std::mem::replace(&mut raw_leaves[l].0, Plan::One);
                    raw_leaves[l].0 = crate::sql::binder::optimize::add_filter(&self.cat, lp, q);
                    raw_clauses.remove(i);
                    if i < clause_meta.len() {
                        clause_meta.remove(i);
                    }
                }
                _ => i += 1,
            }
        }
    }

    /// Plan the join group at `p`; with an ORDER BY over it, whether the rows come out in
    /// that order (None: not a group the search takes on).
    fn plan_joins_with(
        &self,
        p: &mut Plan,
        needed: &[bool],
        order: Option<&Order>,
        sort_exprs: &[Expr],
    ) -> Option<bool> {
        if !matches!(&*p, Plan::Join { .. }) {
            return None;
        }
        // A subquery's computed outputs that need no PlaceHolderVar are evaluated above
        // the joins: the group planned over its tables (`lift`).
        let done = matches!(&*p, Plan::Join { meta, .. } if meta.lifted_by == self.id);
        // (The bound trees' borrow ends before the group is planned: planning a level inside
        // it records trees of its own, `note_bound_join_tree`.)
        let lifted = if self.lifting.get() != p as *const Plan as usize && !done {
            let bound = self.ctx.bound_trees.borrow();
            lift::lift_group(p, &bound, Limits::read(self.ctx).lowered())
        } else {
            None
        };
        if let Some(mut l) = lifted {
            // (A subquery's tree is back as its level had it, before the clauses over it were
            // seen: `s6.s = r5.s` makes `r7 LEFT JOIN r8` in it an inner join.)
            self.reduce_outer_joins(&mut l.plan);
            return self.plan_lifted(p, l, needed, order, sort_exprs);
        }
        // (A LATERAL subquery left to be pulled up that wasn't: planned apart, the group
        // lifted again over it as over any FROM subquery's plan.)
        if self.settle_laterals(p)
            && !done
            && self.lifting.get() != p as *const Plan as usize
            && let Some(mut l) = lift::lift_group(p, &self.ctx.bound_trees.borrow(), Limits::read(self.ctx).lowered())
        {
            self.reduce_outer_joins(&mut l.plan);
            return self.plan_lifted(p, l, needed, order, sort_exprs);
        }
        let Plan::Join { params, .. } = &*p else {
            return None;
        };
        // The query level's topmost scan/join relation (all_query_rels), when the group
        // isn't inside another one; what it plans (its items, child joins) isn't.
        let scanjoin_top = !self.join_nested.get();
        let _nested = super::FlagScope::set(&self.join_nested, true);
        // (A LATERAL join at the top: only as part of a group with outer joins.)
        let lateral_top = !params.is_empty();
        let mut kind = match &*p {
            Plan::Join { kind, .. } => *kind,
            _ => unreachable!(),
        };
        remember_equalities(p, self.ctx);
        let mut raw_leaves = Vec::new();
        let mut raw_clauses = Vec::new();
        // A tree with outer joins inside is one group with the joins' constraints
        // (`outerjoins`); one outer join of two items, or inner joins alone, the plain way.
        let extra = self.absorbed.take();
        // (What the topmost scan/join relation is planned with: again, with its items' joins
        // made partitionwise, when it can't be joined partitionwise as they come.)
        let as_given = (scanjoin_top && !self.pw_agg_join.get()).then(|| (needed.to_vec(), extra.clone()));
        let mut laterals: Vec<(usize, Vec<Expr>)> = Vec::new();
        let mut group_phvs: Vec<(usize, Expr, u32, u32)> = Vec::new();
        let mut group_kept: Vec<Vec<usize>> = Vec::new();
        // (join_collapse_limit, from_collapse_limit: JOIN syntax or a subquery's FROM list
        // that would make a longer list keeps its tree.)
        let limit = Limits::read(self.ctx);
        let mut joinlist: Vec<JItem> = Vec::new();
        let (mut sjs, mut clause_meta, general) = match outerjoins::gather_group(p, &extra, limit) {
            // (Or LATERAL items among more than two inner-joined ones: the join order
            // the references allow.)
            // (Or PlaceHolderVars to evaluate at its joins.)
            Some(g)
                if !g.sjs.is_empty() && (!(g.sjs.len() == 1 && g.leaves.len() == 2) || !g.phvs.is_empty())
                    || g.sjs.is_empty() && !g.laterals.is_empty() && g.leaves.len() > 2
                    // (Or a LATERAL subquery pulled up with PlaceHolderVars or LATERAL
                    // items of its own.)
                    || g.flat && (!g.phvs.is_empty() || !g.laterals.is_empty()) =>
            {
                raw_leaves = g.leaves;
                raw_clauses = g.clauses;
                joinlist = g.joinlist;
                laterals = g.laterals;
                group_phvs = g.phvs;
                group_kept = g.kept;
                kind = JoinKind::Inner;
                (g.sjs, g.meta, true)
            }
            g => {
                // (WHERE clauses over a tree whose outer joins were all reduced to inner
                // ones, a pulled-up subquery's: the group's clauses as any.)
                let all_inner = kind == JoinKind::Inner
                    && g.as_ref().is_some_and(|g| g.sjs.is_empty() && g.laterals.is_empty());
                // (A LATERAL subquery pulled up into inner joins: a group of inner joins,
                // its items and clauses as gather_group found them.)
                let flat = g.as_ref().filter(|g| g.flat && g.sjs.is_empty() && g.phvs.is_empty() && g.laterals.is_empty());
                if !extra.is_empty() && !all_inner || lateral_top && flat.is_none() {
                    return None;
                }
                GATHER_FAILED.with(|f| f.set(false));
                if let Some(g) = flat {
                    raw_leaves = g.leaves.clone();
                    raw_clauses = g.clauses.clone();
                    joinlist = g.joinlist.clone();
                } else {
                    gather(p, 0, &mut raw_leaves, &mut raw_clauses, true, &mut group_phvs, limit, Some(&mut joinlist));
                    // (More items than a group holds: JOIN syntax's sides join_collapse_limit
                    // keeps apart are leaves, each planned as its own group.)
                    if raw_leaves.len() > MAX_ITEMS {
                        (raw_leaves, raw_clauses, group_phvs) = Default::default();
                        gather(p, 0, &mut raw_leaves, &mut raw_clauses, true, &mut group_phvs, limit, None);
                        joinlist = (0..raw_leaves.len()).map(JItem::Leaf).collect();
                    }
                }
                if GATHER_FAILED.with(|f| f.replace(false)) {
                    return None;
                }
                // (One item's: its restriction; several items': a join clause.)
                for e in &extra {
                    let cols = e.columns();
                    let own = raw_leaves.iter().position(|(lp, off)| {
                        let w = crate::sql::binder::plan_width(lp);
                        !cols.is_empty() && cols.iter().all(|&c| c >= *off && c < off + w)
                    });
                    match own {
                        Some(i) => {
                            let off = raw_leaves[i].1;
                            let lp = std::mem::replace(&mut raw_leaves[i].0, Plan::One);
                            raw_leaves[i].0 = crate::sql::binder::optimize::add_filter(
                                &self.cat,
                                lp,
                                e.clone().shift_cols(-(off as isize)),
                            );
                        }
                        None => raw_clauses.push((e.clone(), false)),
                    }
                }
                // (MERGE: the target is the first relation, the source the second; equal
                // inner or full join paths keep the target outside.)
                // (Its RIGHT JOIN is the LEFT JOIN the other way round: the preserved
                // target first.)
                if matches!(kind, JoinKind::Inner | JoinKind::Full | JoinKind::Right)
                    && let Some(t) = self.merge_target.take()
                    && let [_, (Plan::Scan(ts), _)] = &raw_leaves[..]
                    && ts.table.oid == t
                {
                    raw_leaves.swap(0, 1);
                    joinlist = vec![JItem::Leaf(0), JItem::Leaf(1)];
                    if kind == JoinKind::Right {
                        kind = JoinKind::Left;
                    }
                    // (An inner join's equalities come from equivalence classes, built
                    // for the relations in that order: the target's operand first.)
                    if kind == JoinKind::Inner {
                        let (toff, tw) = (raw_leaves[0].1, crate::sql::binder::plan_width(&raw_leaves[0].0));
                        let on_target = |e: &Expr| {
                            let c = e.columns();
                            !c.is_empty() && c.iter().all(|&i| i >= toff && i < toff + tw)
                        };
                        for (c, _) in raw_clauses.iter_mut() {
                            if let Expr::Call(d, args, ty) = c
                                && d.name == "="
                                && args.len() == 2
                                && args[0].ty().without_typmod() == args[1].ty().without_typmod()
                                && !on_target(&args[0])
                                && on_target(&args[1])
                                && !args[0].columns().is_empty()
                            {
                                *c = Expr::Call(d.clone(), vec![args[1].clone(), args[0].clone()], ty.clone());
                            }
                        }
                    }
                }
                (Vec::new(), Vec::new(), false)
            }
        };
        // (An item whose values are all of the queries around is no LATERAL one.)
        laterals.retain(|(li, ps)| {
            let around = |e: &Expr| {
                let mut fine = !crate::sql::explain::expr_volatile_deep(e);
                e.walk(&mut |x| fine &= !matches!(x, Expr::Col(..) | Expr::Subquery(_)));
                fine
            };
            let lateral = ps.is_empty() || !ps.iter().all(around);
            if !lateral {
                super::deepen::without(&mut raw_leaves[*li].0, ps);
            }
            lateral
        });
        if raw_leaves.len() < 2 || raw_leaves.len() > MAX_ITEMS {
            return None;
        }
        // distribute_qual_to_rels: a clause of an inner join over one item's columns (a
        // pulled-up subquery's value put into an ON clause) restricts that item, whatever else it
        // reads: a sub-select, a volatile call, the row outside. (One left here is checked at the
        // group's last join only: above an outer join the clause was written inside of.)
        self.restrict_items(&mut raw_leaves, &mut raw_clauses, &mut clause_meta, &group_phvs, &laterals, general);
        // The group's output width, and its row's (a semi / anti join's right side
        // included).
        let width = crate::sql::binder::plan_width(p);
        let gw = raw_leaves
            .iter()
            .map(|(plan, off)| off + crate::sql::binder::plan_width(plan))
            .chain(group_phvs.iter().map(|(c, _, _, _)| c + 1))
            .max()
            .unwrap_or(width)
            .max(width);
        // Self-join elimination: a leaf merged into another reads its columns
        // (`alias`).
        let mut alias: Vec<usize> = (0..gw).collect();
        // ("PHVs should not impose any constraints on removing self-joins": a
        // PlaceHolderVar of the removed relation is the kept one's.)
        {
            let mut sides: Vec<(u32, u32)> = sjs.iter().map(|s| (s.syn_l, s.syn_r)).collect();
            let merges = self.self_joins(
                &mut kind,
                &mut raw_leaves,
                &mut raw_clauses,
                &mut alias,
                &mut sides,
                &mut clause_meta,
                if group_phvs.is_empty() { 1 } else { 2 },
                &laterals,
            );
            // (remove_self_join_rel: LATERAL items' references to the removed relation read
            // the kept one, ChangeVarNodes over lateral_vars.)
            for (li, ps) in laterals.iter_mut() {
                for &(r, _) in &merges {
                    if *li > r {
                        *li -= 1;
                    }
                }
                for e in ps.iter_mut() {
                    *e = std::mem::replace(e, Expr::Const(Value::Null, DataType::Unknown))
                        .transform(&mut |x| {
                            Ok(match x {
                                Expr::Col(g, t) if g < alias.len() => Expr::Col(alias[g], t),
                                x => x,
                            })
                        })
                        .expect("remapping a LATERAL reference");
                }
            }
            for &(r, _) in &merges {
                joinlist = joinlist_without(std::mem::take(&mut joinlist), r);
            }
            for &(r, k) in &merges {
                let remap = |m: u32| {
                    let m = if m >> r & 1 == 1 { (m | 1 << k) & !(1 << r) } else { m };
                    (m & ((1u32 << r) - 1)) | ((m >> (r + 1)) << r)
                };
                for sj in sjs.iter_mut() {
                    sj.syn_l = remap(sj.syn_l);
                    sj.syn_r = remap(sj.syn_r);
                    sj.min_l = remap(sj.min_l);
                    sj.min_r = remap(sj.min_r);
                }
                for (_, _, scope, force) in group_phvs.iter_mut() {
                    *scope = remap(*scope);
                    *force = remap(*force);
                }
            }
            if !merges.is_empty() {
                for (_, e, _, _) in group_phvs.iter_mut() {
                    *e = std::mem::replace(e, Expr::Const(Value::Null, DataType::Unknown))
                        .transform(&mut |x| {
                            Ok(match x {
                                Expr::Col(g, t) if g < alias.len() => Expr::Col(alias[g], t),
                                x => x,
                            })
                        })
                        .expect("remapping a PlaceHolderVar");
                }
                if general {
                    let mut leaf_of = vec![usize::MAX; gw];
                    for (i, (lp, off)) in raw_leaves.iter().enumerate() {
                        leaf_of[*off..off + crate::sql::binder::plan_width(lp)].fill(i);
                    }
                    outerjoins::place_merged_clauses(&mut raw_clauses, &mut clause_meta, &mut sjs, &group_phvs, &leaf_of);
                }
                // (remove_self_join_rel: a clause that is over the kept relation alone now, a PlaceHolderVar evaluated there among
                // what it reads, restricts it. Left a join's, nothing would say that the scan has to give its columns.)
                self.restrict_items(&mut raw_leaves, &mut raw_clauses, &mut clause_meta, &group_phvs, &laterals, general);
            }
        }
        let mut needed: Vec<bool> = needed.to_vec();
        needed.resize(gw, false);
        // (The values LATERAL items read stay in the rows up to their joins.)
        for (_, ps) in &laterals {
            for e in ps {
                for g in e.columns() {
                    if g < gw {
                        needed[g] = true;
                    }
                }
            }
        }
        if let Plan::Join { meta, .. } = &*p {
            for &c in &meta.kept {
                if c < width {
                    needed[c] = true;
                }
            }
        }
        for g in 0..gw {
            if alias[g] != g && needed[g] {
                needed[g] = false;
                needed[alias[g]] = true;
            }
        }
        // (pullup_replace_vars makes a PlaceHolderVar only where an output is read: one
        // nothing reads, the group's consumers nor its clauses nor other PlaceHolderVars, is
        // none.)
        if !group_phvs.is_empty() {
            let reads = |c: usize, phvs: &[(usize, Expr, u32, u32)]| {
                needed.get(c).copied().unwrap_or(false)
                    || raw_clauses.iter().any(|(e, _)| e.columns().contains(&c))
                    || phvs.iter().any(|(k, e, _, _)| *k != c && e.columns().contains(&c))
            };
            loop {
                let n = group_phvs.len();
                let all = group_phvs.clone();
                group_phvs.retain(|(c, _, _, _)| reads(*c, &all));
                if group_phvs.len() == n {
                    break;
                }
            }
        }
        if raw_leaves.len() == 1 {
            return self.single_leaf(p, raw_leaves, raw_clauses, &needed, &alias, width);
        }
        let needed = &needed[..];
        let mut leaf_of = vec![0usize; gw];
        let mut leaves = Vec::new();
        for (i, (plan, off)) in raw_leaves.iter().enumerate() {
            let n = crate::sql::binder::plan_width(plan);
            for x in leaf_of.iter_mut().take((*off + n).min(gw)).skip(*off) {
                *x = i;
            }
            leaves.push((plan.clone(), *off, n));
        }
        for g in 0..gw {
            if alias[g] != g {
                leaf_of[g] = leaf_of[alias[g]];
            }
        }
        // PlaceHolderVars evaluated at joins: their columns stand for the leaves they are
        // evaluated at (the first of them where one leaf is wanted).
        let phvs: Vec<Phv> = {
            let mut lo = vec![usize::MAX; gw];
            for (i, (plan, off)) in raw_leaves.iter().enumerate() {
                let n = crate::sql::binder::plan_width(plan);
                for x in lo.iter_mut().take((*off + n).min(gw)).skip(*off) {
                    *x = i;
                }
            }
            outerjoins::phv_eval_at(&group_phvs, &lo)
                .into_iter()
                .zip(&group_phvs)
                .zip(outerjoins::phv_lateral(&group_phvs, &lo))
                .map(|(((col, eval_at), (_, expr, _, _)), lateral)| Phv {
                    col,
                    expr: expr.clone(),
                    eval_at,
                    lateral,
                })
                .collect()
        };
        for p in &phvs {
            if p.col < gw && p.eval_at != 0 {
                leaf_of[p.col] = p.eval_at.trailing_zeros() as usize;
            }
        }
        let mut s = Search {
            pl: self,
            g: JoinGucs::read(self.ctx),
            leaves: Vec::new(),
            clauses: Vec::new(),
            leaf_of,
            needed: needed.to_vec(),
            ec: (0..gw).collect(),
            ec_coll: vec![None; gw],
            col_coll: {
                let mut v = vec![None; gw];
                for (lp, off) in &raw_leaves {
                    for c in 0..crate::sql::binder::plan_width(lp) {
                        if let Some(x) = v.get_mut(off + c) {
                            *x = super::colls::plan_col_collation(lp, c);
                        }
                    }
                }
                v
            },
            kind,
            rels: Vec::new(),
            startup: order.is_some_and(|o| matches!(o.limit, Some((c, _)) if c != 0.0) || (o.hint && self.group_limit.get())),
            order: order.map(|o| Order {
                keys: o.keys.clone(),
                complete: o.complete,
                limit: o.limit,
                width: o.width,
                hint: o.hint,
            }),
            sjs,
            general,
            extra: if general { extra } else { Vec::new() },
            post: self.post_cost.take(),
            cur_sj: None,
            reduced_semi_classes: false,
            memo: SearchMemo::default(),
            rel_map: Default::default(),
            in_geqo: false,
            lateral_supplied: Default::default(),
            loop_rows: self.pw_loop_rows.take(),
            pw_rels: self.pw_rels.take(),
            top_level: scanjoin_top,
            phvs,
            derives: Default::default(),
            ppi: Default::default(),
            scansels: Default::default(),
            buckets: Default::default(),
            joinlist: joinlist_nested(&joinlist).then_some(joinlist),
            const_ecs: Vec::new(),
            xm: Vec::new(),
            kept_at: group_kept,
            phv_lat: Vec::new(),
            ec_written: Vec::new(),
            fdw_rels: Vec::new(),
            fdw_tried: Vec::new(),
            fdw_list: Default::default(),
            par: None,
            partial_jobs: Vec::new(),
        };
        s.phv_lat = vec![(0, 0); raw_leaves.len()];
        for p in &s.phvs {
            let lat = p.lateral & !p.eval_at;
            if lat == 0 {
                continue;
            }
            for l in 0..raw_leaves.len() {
                if p.eval_at & (1u32 << l) != 0 {
                    if p.eval_at.count_ones() == 1 {
                        s.phv_lat[l].0 |= lat;
                    } else {
                        s.phv_lat[l].1 |= lat;
                    }
                }
            }
        }
        s.needed.resize(gw, false);
        for (ci, (e, on)) in raw_clauses.into_iter().enumerate() {
            // (An operator's operand that is a PlaceHolderVar of a value coerced to a domain
            // with constraints: the operator takes the base type, a RelabelType over it
            // (make_op's coercion of a domain argument), `((x)::d)::integer`, as add_filter
            // has it for a scan's quals.)
            let e = if s.phvs.is_empty() {
                e
            } else {
                e.transform(&mut |x| {
                    Ok(match x {
                        Expr::Call(d, args, ty)
                            if !d.name.is_empty() && !d.name.chars().any(|c| c.is_alphanumeric() || c == '_') =>
                        {
                            let args = args
                                .into_iter()
                                .map(|a| match a {
                                    Expr::Col(g, t)
                                        if s.phv(g).is_some_and(|p| matches!(&p.expr, Expr::CoerceToDomain(_, dc)
                                            if !dc.tag && !dc.array && (dc.not_null || !dc.checks.is_empty() || dc.base.is_some()))) =>
                                    {
                                        Expr::Relabel(Box::new(Expr::Col(g, t.clone())), t)
                                    }
                                    a => a,
                                })
                                .collect();
                            Expr::Call(d, args, ty)
                        }
                        x => x,
                    })
                })
                .unwrap()
            };
            let leaves_mask = s.leaves_of(&e);
            let eq = match &e {
                // (Under a nondeterministic collation equal strings needn't hash or sort
                // alike: a hash key of their sort keys, no merge key.)
                // (A SubPlan in it is no volatile function: a hash key it can be.)
                Expr::Call(d, args, _)
                    if d.name == "="
                        && args.len() == 2
                        && !crate::sql::explain::expr_volatile_deep(&e) =>
                {
                    let (al, bl) = (s.leaves_of(&args[0]), s.leaves_of(&args[1]));
                    (al != 0 && bl != 0 && al & bl == 0)
                        .then(|| (args[0].clone(), args[1].clone(), al, bl))
                }
                _ => None,
            };
            // (Under a nondeterministic collation equal strings needn't be equal bytes.)
            let nondet = matches!(&e, Expr::Call(d, ..)
                if d.coll.as_ref().is_some_and(|c| !c.deterministic));
            // (An equality of a btree family under a nondeterministic collation still
            // makes an equivalence class, of that collation: the engine merges no rows by
            // it.)
            let mut ecable = None;
            let mut commutes = true;
            let (hashable, mergeable_) = match &eq {
                Some((a, b, _, _)) if nondet => {
                    let (ta, tb) = (a.ty(), b.ty());
                    let same = ta.without_typmod() == tb.without_typmod();
                    ecable = Some(same && mergeable(&ta) && key_col(a).is_some() && key_col(b).is_some());
                    (same && crate::sql::binder::optimize::hashable_type(&ta), false)
                }
                Some((a, b, _, _)) => {
                    let (ta, tb) = (a.ty(), b.ty());
                    // (integer_ops: int2, int4 and int8 hash and sort alike.)
                    let int = |t: &DataType| matches!(t, DataType::Int2 | DataType::Int4 | DataType::Int8);
                    let same = ta.without_typmod() == tb.without_typmod() || (int(&ta) && int(&tb));
                    // (A made operator across types: MERGES / HASHES and in a family.)
                    let user = match (&e, same) {
                        (Expr::Call(d, ..), false) => user_eq_props(&self.cat, d),
                        _ => None,
                    };
                    // (Merging needs the sides' orders: plain columns here, or a column and
                    // an expression of the other side's columns, sorted by it: a pathkey of
                    // the column's class.)
                    // (Or two expressions, each of one FROM item's columns: a class of
                    // them, each side sorted by its own, `t1::text = t2::text`.)
                    let one_leaf = |x: &Expr| s.leaves_of(x).count_ones() == 1;
                    let cols = (key_col(a).is_some() && key_col(b).is_some())
                        || (key_col(a).is_some() && merge_expr(b))
                        || (key_col(b).is_some() && merge_expr(a))
                        || (merge_expr(a) && merge_expr(b) && one_leaf(a) && one_leaf(b));
                    match user {
                        Some((merges, hashes, comm)) => {
                            commutes = comm;
                            (hashes, merges && cols)
                        }
                        // (`name = text`: in the btree text_ops family too, a merge key
                        // whose class sorts under the name side's C collation.)
                        None => (
                            (same && self.cat.type_hashable(&ta))
                                || crate::sql::binder::optimize::name_text_pair(&ta, &tb),
                            (same && mergeable(&ta) && cols)
                                || (crate::sql::binder::optimize::name_text_pair(&ta, &tb)
                                    && key_col(a).is_some()
                                    && key_col(b).is_some()),
                        ),
                    }
                }
                None => (false, false),
            };
            // (A PlaceHolderVar is no member of an equivalence class here: no merge key.)
            let mergeable_ = mergeable_ && !e.columns().iter().any(|&g| s.phv(g).is_some());
            // (A correlated SubPlan in it costs a run of its plan each time: cost_qual_eval.)
            let mut sub = false;
            e.walk(&mut |x| sub |= matches!(x, Expr::Subquery(q) if !q.params.is_empty()));
            let cost = costs::qual_cost(&e)
                + if sub { crate::sql::explain::subplan_costs(std::slice::from_ref(&e), &|_| false, self.ctx).1 } else { 0.0 };
            s.clauses.push(Clause {
                expr: e,
                leaves: leaves_mask,
                name_text: mergeable_name_text(mergeable_, &eq),
                eq,
                hashable,
                mergeable: mergeable_,
                ecable: ecable.unwrap_or(mergeable_),
                commutes,
                cost,
                on,
                derived: false,
                sj: None,
                req: leaves_mask,
                nullable: 0,
                sel_div: Vec::new(),
            });
            if let Some(&(sj, req, nullable)) = clause_meta.get(ci) {
                let c = s.clauses.last_mut().unwrap();
                c.sj = sj;
                c.req = req;
                c.nullable = nullable;
            }
        }
        // Equivalence classes of equated columns (with outer joins inside, of the inner
        // joins' clauses only; an outer join's own clause equates nothing: each side is
        // a class of its own).
        let outer_join = !matches!(s.kind, JoinKind::Inner | JoinKind::Semi);
        // (Each class's collation, when nondeterministic: its clauses' (process_equivalence
        // keeps classes of other collations apart; deterministic ones all compare bytes).)
        let mut ec_coll: std::collections::HashMap<usize, Option<String>> = Default::default();
        // (An inner join's equality without a commutator goes into its class, which joins
        // the two relations by an `=` of the first one's member's type and the second's: the
        // operator written the other way round doesn't exist, the class is broken and the
        // clause comes back as it was, never checked as hashable (only clauses
        // distribute_restrictinfo_to_rels places are).)
        let semi_classes = s.semi_classes();
        let semi_sjs: Vec<bool> = s.sjs.iter().map(|j| j.kind == JoinKind::Semi).collect();
        let classed = |c: &Clause| c.sj.is_none_or(|t| semi_classes && semi_sjs.get(t) == Some(&true));
        for c in s.clauses.iter_mut() {
            if c.ecable
                && !c.commutes
                && !(s.general && (!classed(c) || c.req != c.leaves))
                && !(!s.general && outer_join && c.on)
                && let Some((_, _, al, bl)) = &c.eq
                && al.trailing_zeros() > bl.trailing_zeros()
            {
                c.hashable = false;
            }
        }
        for c in &s.clauses {
            if !c.ecable
                || (s.general && (!classed(c) || c.req != c.leaves))
                || (!s.general && outer_join && c.on)
            {
                continue;
            }
            let Some((a, b, _, _)) = &c.eq else { continue };
            if let (Some(x), Some(y)) = (key_col(a), key_col(b)) {
                let (ex, ey) = (s.ec[x], s.ec[y]);
                let coll = match &c.expr {
                    Expr::Call(d, ..) => d.coll.as_ref().filter(|k| !k.deterministic).map(|k| k.name.clone()),
                    _ => None,
                };
                if [ex, ey].iter().any(|e| ec_coll.get(e).is_some_and(|k| *k != coll)) {
                    continue;
                }
                // (By identity: `a.t = b.t` and `a.t COLLATE "C" = b.t COLLATE "C"` are
                // classes of their own, though both compare bytes in a C database.)
                let ident = clause_ident(&s.pl.cat, &s.col_coll, c);
                if ident.is_some() && [ex, ey].iter().any(|&e| s.ec_coll[e].is_some() && s.ec_coll[e] != ident) {
                    continue;
                }
                ec_coll.insert(ex, coll.clone());
                ec_coll.insert(ey, coll);
                s.ec_coll[ex] = ident.clone();
                s.ec_coll[ey] = ident;
                if ex != ey {
                    for e in s.ec.iter_mut() {
                        if *e == ey {
                            *e = ex;
                        }
                    }
                    for m in s.xm.iter_mut() {
                        if m.ec == ey {
                            m.ec = ex;
                        }
                    }
                }
                continue;
            }
            // A column equated with an expression of another FROM item's columns: the
            // expression is a member of the column's class (process_equivalence /
            // add_eq_member: em_expr any expression, em_relids its relations), the same
            // expression in another clause the same member (merging their classes).
            // (Not over an outer join: an expression of a nullable side's columns isn't
            // computed below the join that nulls them (its nullingrels); a column there is
            // a member as before.)
            if outer_join || s.sjs.iter().any(|j| j.kind != JoinKind::Semi) {
                continue;
            }
            // (Classes of a nondeterministic collation stay apart.)
            if matches!(&c.expr, Expr::Call(d, ..) if d.coll.as_ref().is_some_and(|k| !k.deterministic)) {
                continue;
            }
            let ident = clause_ident(&s.pl.cat, &s.col_coll, c);
            // Two expressions, each of one FROM item's columns: members of one class
            // (process_equivalence with neither side a Var), each sorting its side.
            let usable = |s: &Search, x: &Expr| {
                let x = key_operand(x);
                key_col(x).is_none()
                    && s.leaves_of(x).count_ones() == 1
                    && merge_expr(x)
                    && !crate::sql::explain::expr_volatile_deep(x)
                    && !x.columns().iter().any(|&h| s.phv(h).is_some() || h >= s.ec.len())
            };
            if c.mergeable && usable(&s, a) && usable(&s, b) {
                let (x, y) = (key_operand(a).clone(), key_operand(b).clone());
                let find = |s: &Search, e: &Expr| s.xm.iter().position(|m| m.expr.same_as(e));
                let fresh = usize::MAX / 2 + s.xm.len();
                let ec = find(&s, &x).or_else(|| find(&s, &y)).map_or(fresh, |k| s.xm[k].ec);
                if [&x, &y].iter().any(|e| find(&s, e).is_some_and(|k| s.other_collation(c, s.xm[k].ec))) {
                    continue;
                }
                for e in [&x, &y] {
                    match find(&s, e) {
                        Some(k) if s.xm[k].ec != ec => {
                            let old = s.xm[k].ec;
                            for g in s.ec.iter_mut() {
                                if *g == old {
                                    *g = ec;
                                }
                            }
                            for m in s.xm.iter_mut() {
                                if m.ec == old {
                                    m.ec = ec;
                                }
                            }
                        }
                        Some(_) => {}
                        None => {
                            let leaf = s.leaves_of(e).trailing_zeros() as usize;
                            s.xm.push(XMember { expr: e.clone(), leaf, ec, coll: ident.clone() });
                        }
                    }
                }
                continue;
            }
            for (col, x) in [(a, b), (b, a)] {
                let Some(g) = key_col(col) else { continue };
                if key_col(x).is_some() {
                    continue;
                }
                let x = key_operand(x);
                let xl = s.leaves_of(x);
                if xl.count_ones() != 1
                    || !merge_expr(x)
                    || crate::sql::explain::expr_volatile_deep(x)
                    || x.columns().iter().any(|&h| s.phv(h).is_some() || h >= s.ec.len())
                {
                    continue;
                }
                let eg = s.ec[g];
                // (Classes of a nondeterministic collation stay apart.)
                if ec_coll.get(&eg).is_some_and(|k| k.is_some()) || s.other_collation(c, eg) {
                    continue;
                }
                let k = s.xm.iter().position(|m| m.expr.same_as(x));
                if k.is_some_and(|k| s.other_collation(c, s.xm[k].ec)) {
                    continue;
                }
                if let Some(of_class @ None) = s.ec_coll.get_mut(eg) {
                    *of_class = ident.clone();
                }
                match k {
                    Some(k) => {
                        let ek = s.xm[k].ec;
                        if ek != eg && !ec_coll.get(&ek).is_some_and(|k| k.is_some()) {
                            for e in s.ec.iter_mut() {
                                if *e == ek {
                                    *e = eg;
                                }
                            }
                            for m in s.xm.iter_mut() {
                                if m.ec == ek {
                                    m.ec = eg;
                                }
                            }
                        }
                    }
                    None => s.xm.push(XMember {
                        expr: x.clone(),
                        leaf: xl.trailing_zeros() as usize,
                        ec: eg,
                        coll: ident.clone(),
                    }),
                }
            }
        }
        // (Each side of an outer join's clause is sorted under the clause's collation, initialize_mergeclause_eclasses.)
        for i in 0..s.clauses.len() {
            let c = &s.clauses[i];
            let Some((a, b, _, _)) = c.eq.as_ref().filter(|_| c.mergeable && !c.name_text) else { continue };
            let ident = clause_ident(&s.pl.cat, &s.col_coll, c);
            for ec in [a, b].map(|x| key_col(x).map(|g| s.ec[g])).into_iter().flatten() {
                if let Some(of_class @ None) = s.ec_coll.get_mut(ec) {
                    *of_class = ident.clone();
                }
            }
        }
        // (A class number stands for an order under its collation: a clause of another one isn't merged by it.)
        let apart: Vec<usize> = (0..s.clauses.len())
            .filter(|&i| match &s.clauses[i].eq {
                Some((a, b, _, _)) => [a, b].iter().any(|x| s.mem_id(x).is_some_and(|m| s.other_collation(&s.clauses[i], s.m_ec(m)))),
                None => false,
            })
            .collect();
        for i in apart {
            s.clauses[i].mergeable = false;
        }
        // (Nor is an expression's order the one of two such clauses: the first one's.)
        let mut sides: Vec<(Expr, Option<String>)> = Vec::new();
        for i in 0..s.clauses.len() {
            let c = &s.clauses[i];
            let Some((a, b, _, _)) = c.eq.as_ref().filter(|_| c.mergeable) else { continue };
            let ident = clause_ident(&s.pl.cat, &s.col_coll, c);
            let exprs: Vec<Expr> = [a, b].into_iter().filter(|x| key_col(x).is_none()).map(|x| key_operand(x).clone()).collect();
            if exprs.iter().any(|x| sides.iter().any(|(y, k)| *k != ident && y.same_as(x))) {
                s.clauses[i].mergeable = false;
            } else {
                sides.extend(exprs.into_iter().map(|x| (x, ident.clone())));
            }
        }
        // A FROM item listing one of its values twice (a sub-select's `x, x`): one member
        // of the class those columns are in (one Var in Postgres).
        let mut same_value: Vec<(usize, usize)> = Vec::new();
        for (plan, off, _) in &leaves {
            if let Plan::Project { exprs, .. } = plan {
                for i in 0..exprs.len() {
                    for j in i + 1..exprs.len() {
                        if matches!(exprs[i], Expr::Col(..))
                            && exprs[i].same_as(&exprs[j])
                            && off + j < s.ec.len()
                            && s.ec[off + i] != s.ec[off + j]
                            && (s.ec.iter().filter(|&&e| e == s.ec[off + i]).count() > 1
                                || s.ec.iter().filter(|&&e| e == s.ec[off + j]).count() > 1)
                        {
                            let (ex, ey) = (s.ec[off + i], s.ec[off + j]);
                            for e in s.ec.iter_mut() {
                                if *e == ey {
                                    *e = ex;
                                }
                            }
                            same_value.push((off + i, off + j));
                        }
                    }
                }
            }
        }
        // generate_base_implied_equalities: members of a class within one FROM item are
        // equal there, a restriction of it (each to the one before); the joins need just
        // one equality per class (`crossing`). In a group with outer joins too: an index
        // on any member gives the class's order (a pathkey), which is the others' only
        // where the item checks them equal.
        let mut leaves = leaves;
        if matches!(s.kind, JoinKind::Inner | JoinKind::Semi) || s.general {
            let col_ty = |g: usize| {
                if let Some(k) = g.checked_sub(s.ec.len()) {
                    return Some(s.xm[k].expr.ty());
                }
                s.clauses.iter().find_map(|c| {
                    let (a, b, _, _) = c.eq.as_ref()?;
                    [a, b].into_iter().find(|x| key_col(x) == Some(g)).map(|x| x.ty())
                })
            };
            let mut prev: Vec<(usize, usize, usize)> = Vec::new();
            let mut drop_xm: Vec<usize> = Vec::new();
            let mut broken: Vec<usize> = Vec::new();
            // (The members in process_equivalence's order: the equalities as written first,
            // in deconstruct_jointree's order, a JOIN's ON before the WHERE.)
            let (pairs, _) = s.written_pairs(p, &alias);
            let saved = std::mem::replace(&mut s.ec_written, pairs);
            let members = s.ec_members();
            s.ec_written = saved;
            for &g in members.iter() {
                let (l, e) = (s.m_leaf(g), s.m_ec(g));
                let Some(slot) = prev.iter().position(|(pe, pl, _)| *pe == e && *pl == l) else {
                    prev.push((e, l, g));
                    continue;
                };
                let pg = prev[slot].2;
                prev[slot].2 = g;
                if same_value.contains(&(pg, g)) || same_value.contains(&(g, pg)) {
                    continue;
                }
                let (Some(tp), Some(tg)) = (col_ty(pg), col_ty(g)) else { continue };
                let template = s.clauses.iter().find(|c| {
                    s.clause_ec(c) == Some(e)
                        && c.eq.as_ref().is_some_and(|(a, b, _, _)| {
                            a.ty().without_typmod() == tp.without_typmod()
                                && b.ty().without_typmod() == tg.without_typmod()
                        })
                });
                // (The class's operator family's `=` for the two types, as
                // generate_base_implied_equalities_no_const finds it, when no clause has
                // those types. The join keeps one clause per class, so the item must check
                // it.)
                let xm_op = template
                    .is_none()
                    .then(|| crate::sql::func::planner_op("=", &tp, &tg).ok())
                    .flatten()
                    .filter(|r| r.arg_types.len() == 2 && r.arg_types[0].same_base(&tp) && r.arg_types[1].same_base(&tg));
                let (def, rt) = match (template, &xm_op) {
                    (Some(Clause { expr: Expr::Call(def, _, rt), .. }), _) => (def.clone(), rt.clone()),
                    (_, Some(r)) => (r.def.clone(), DataType::Bool),
                    _ => {
                        // (None to be had: the class keeps no expression members, its
                        // clauses with them checked as written; one with two such columns
                        // is no class.)
                        if pg >= s.ec.len() || g >= s.ec.len() {
                            drop_xm.push(e);
                        } else {
                            broken.push(e);
                        }
                        continue;
                    }
                };
                let off = leaves[l].1;
                let q = Expr::Call(
                    def.clone(),
                    vec![
                        s.m_expr(pg, tp).shift_cols(-(off as isize)),
                        s.m_expr(g, tg).shift_cols(-(off as isize)),
                    ],
                    rt.clone(),
                );
                // (Into a LATERAL item, which its join's values enclose. Not met with a value of the queries
                // around in it so far: checked builds tell of one.)
                let q = match laterals.iter().any(|(li, _)| *li == l) {
                    true => {
                        debug_assert!(!q.has_outer_refs(), "a LATERAL item's equal members read a value of the queries around: {q:?}");
                        crate::sql::binder::optimize::enclosed(q)
                    }
                    false => q,
                };
                // (Unless the item has it already: a partition join's partitions, their
                // members too.)
                let has = has_qual(&leaves[l].0, &q);
                if !has {
                    let plan = std::mem::replace(&mut leaves[l].0, Plan::One);
                    leaves[l].0 = crate::sql::binder::optimize::add_filter(&self.cat, plan, q);
                }
            }
            for (k, m) in s.xm.iter_mut().enumerate() {
                if drop_xm.contains(&m.ec) {
                    m.ec = usize::MAX - k;
                }
            }
            s.dissolve(&broken);
        }
        // Each leaf: planned for itself, then sized.
        // (The columns the clauses read, listed once for all the leaves' columns: the loop
        // changes no clause's expression.)
        let leaf_reads = s.reads_now();
        for (i, (mut plan, off, n)) in leaves.into_iter().enumerate() {
            let set = 1u32 << i;
            let mut lneed = vec![false; n];
            for (k, x) in lneed.iter_mut().enumerate() {
                *x = s.needed_above_in(off + k, set, Some(&leaf_reads));
            }
            // (What it reads itself: also the columns of a PlaceHolderVar computed at it, which
            // its target list has in their place.)
            let lread: Vec<bool> = (off..off + n).map(|g| s.given_by_in(g, set, &leaf_reads)).collect();
            // A pulled-up subquery's scan, planned for itself before: the join's paths are
            // chosen again (parameterized ones too), as for any base relation.
            if let Plan::Scan(sp) = &mut plan
                && matches!(sp.access, Access::Seq | Access::Bitmap(..) | Access::Index { ordered: false, .. })
                && sp.sample.is_none()
                && sp.current_of.is_none()
                && sp.table.partkey.is_none()
            {
                sp.access = Access::Unplanned;
                sp.index = None;
                sp.reverse = false;
            }
            // extract_restriction_or_clauses: a join OR clause whose every arm says
            // something about this item alone restricts it too, when that rejects enough
            // of its rows (consider_new_or_clause); the clause's selectivity makes up for
            // it. (A pulled-up subquery's scan may have the restriction from its own
            // level's planning already: the join clause is still compensated, once per
            // query level as Postgres does it.)
            if (s.general || s.kind == JoinKind::Inner)
                && matches!(&plan, Plan::Scan(sp) if plannable(sp))
            {
                for (ci, q) in s.or_restrictions(i) {
                    let local = q.shift_cols(-(off as isize));
                    let Plan::Scan(sp) = &plan else { break };
                    let Some(r) = self.rel(sp, &lread) else { break };
                    let or_sel = self.sel(&r, std::slice::from_ref(&local));
                    if or_sel > 0.9 {
                        continue;
                    }
                    let local = match laterals.iter().any(|(li, _)| *li == i) {
                        true => crate::sql::binder::optimize::enclosed(local),
                        false => local,
                    };
                    if !has_qual(&plan, &local) {
                        plan = crate::sql::binder::optimize::add_filter(&self.cat, plan, local);
                    }
                    if or_sel > 0.0 {
                        s.clauses[ci].sel_div.push(or_sel);
                    }
                }
            }
            let mut proj = None;
            let mut sys = None;
            // (A LATERAL item's scan, or an append relation, with clauses of its own over the values it is passed, which
            // `lift` couldn't make the join's: an item planned apart, in their scope. The
            // group's paths of a scan pass it what the clauses moved into them read, only.)
            let own_lateral = laterals.iter().any(|(li, _)| *li == i) && lift::reads_outer(&plan);
            let scan = match &plan {
                _ if own_lateral => None,
                Plan::Scan(sp) if plannable(sp) => {
                    let sp = (**sp).clone();
                    self.rel(&sp, &lread).map(|r| (sp, r))
                }
                // (A catalog with indexes: its stand-in table's paths, parameterized ones
                // too.)
                Plan::SysScan { table, filter, path: None, alias, mark: None }
                    if !laterals.iter().any(|(li, _)| *li == i) =>
                {
                    match super::syscat::sys_leaf_scan(*table, filter.as_ref()) {
                        Some(sp) => {
                            let r = self.rel(&sp, &lread).map(|r| (sp, r));
                            if r.is_some() {
                                sys = Some((*table, alias.clone()));
                            }
                            r
                        }
                        None => None,
                    }
                }
                p => match virtual_proj(p) {
                    Some((sp, exprs)) if plannable(sp) => {
                        let sp = sp.clone();
                        let r = self.rel(&sp, &lread).map(|r| (sp, r));
                        if r.is_some() {
                            proj = Some(exprs.clone());
                        }
                        r
                    }
                    _ => None,
                },
            };
            if scan.is_none() {
                // (A LATERAL item: planned inside its values' scope.)
                let lat = laterals.iter().find(|(li, _)| *li == i).map(|(_, ps)| ps.clone());
                if let Some(ps) = &lat {
                    crate::sql::binder::optimize::lateral_push(ps);
                }
                self.walk(&mut plan, &lread, None);
                if lat.is_some() {
                    crate::sql::binder::optimize::lateral_pop();
                }
            }
            let members = match (&scan, &plan) {
                (None, Plan::Append { inputs, .. }) if !own_lateral => self.members(inputs, &lread),
                _ => None,
            };
            let est = match &scan {
                Some(_) => crate::sql::explain::PlanEstimate {
                    rows: 0.0,
                    startup: 0.0,
                    total: 0.0,
                    width: 0,
                    input_width: 0,
                    input_type: "",
                    group_sort: None,
                    node_type: "Seq Scan",
                    presorted: 0,
                    input_presorted: 0,
                    disabled: 0,
                    has_alt: false,
                    unique_keys: None,
                    cols: Vec::new(),
                },
                _ => crate::sql::explain::estimate(&Arc::new(plan.clone()), self.ctx),
            };
            let (rows, cols) = match &scan {
                Some((sp, r)) => {
                    let cols = (0..n)
                        .map(|k| {
                            if k < sp.table.columns.len() {
                                (
                                    if sp.table.columns[k].dropped {
                                        0
                                    } else {
                                        costs::col_width(&self.cat, &sp.table, k)
                                    },
                                    Some(VarRef {
                                        table: sp.table.clone(),
                                        col: k,
                                        tuples: r.size.tuples,
                                        expr: None,
                                        rows: r.rows,
                                        inh: false,
                                        sub: false,
                                    }),
                                    None,
                                )
                            } else {
                                // The row's ctid (the storage key, or the first system
                                // column) is unique: as many values as tuples.
                                let ncols = sp.table.columns.len();
                                let ctid = (sp.with_key && k == ncols) || (sp.sys && k == ncols + sp.with_key as usize);
                                // (tableoid: one value per table, get_variable_numdistinct.)
                                let tableoid = sp.sys && k == ncols + sp.with_key as usize + 5;
                                let d = if ctid {
                                    Some(r.size.tuples.max(1.0))
                                } else {
                                    tableoid.then_some(1.0)
                                };
                                // (A foreign row mark's copy: its width is the leaf's
                                // whole row, `fdw_whole_row_width`.)
                                let copy = sp.with_key && k == ncols && sp.fdw.as_ref().is_some_and(|f| f.copy_mark);
                                (if copy { 0 } else { 6 }, None, d)
                            }
                        })
                        .collect();
                    (r.rows, cols)
                }
                // (A subquery that groups: its outputs have no statistics, the one GROUP BY
                // or DISTINCT key as many values as rows, examine_simple_variable.)
                _ => {
                    let mut cols = est.cols.clone();
                    if let Some(unique) = crate::sql::explain::subquery_grouped_outputs(&plan, cols.len()) {
                        for (c, u) in cols.iter_mut().zip(unique) {
                            c.1 = None;
                            c.2 = u.then(|| costs::clamp_rows(est.rows));
                        }
                    }
                    (est.rows, cols)
                }
            };
            // A partitioned table's Append: its columns are the parent's (whose unique
            // indexes the planner knows), over the members' tuples.
            let mut cols = cols;
            // (A system catalog's columns: its stand-in table's, whose unique indexes are
            // the catalog's.)
            if let Plan::SysScan { table, .. } = &plan {
                let t = super::sys_table(*table);
                let tuples = crate::sql::explain::sys_tuples(*table, self.ctx);
                for (k, c) in cols.iter_mut().enumerate() {
                    if c.1.is_none() && k < t.columns.len() {
                        c.1 = Some(VarRef {
                            table: t.clone(),
                            col: k,
                            tuples,
                            expr: None,
                            rows,
                            inh: false,
                            sub: false,
                        });
                    }
                }
            }
            // (An inheritance tree's tableoid: one value per table all the same.)
            if let Some(ms) = &members {
                let sp = &ms[0].scan;
                let mk = sp.table.columns.len() + sp.with_key as usize + 5;
                if sp.sys
                    && let Some(k) = ms[0].map.iter().position(|m| *m == Some(mk))
                    && let Some(c) = cols.get_mut(k)
                    && c.1.is_none()
                {
                    c.2 = Some(1.0);
                }
            }
            if let Some(ms) = &members
                && let Some(parent) = ms[0].scan.part.as_ref().and_then(|p| p.last())
            {
                let parent = &parent.parent;
                let tuples: f64 = ms.iter().map(|m| m.rel.size.tuples).sum();
                for (k, c) in cols.iter_mut().enumerate() {
                    if k < parent.columns.len() && !parent.columns[k].dropped {
                        c.1 = Some(VarRef {
                            table: parent.clone(),
                            col: k,
                            tuples,
                            expr: None,
                            rows,
                            inh: true,
                            sub: false,
                        });
                    }
                }
            }
            // A whole-row-marked source (`Planner::copy_marks`): its reltarget has its whole
            // row too, 24 bytes of tuple header plus the widths it knows of its columns (a
            // subquery's plain column outputs, else those read: set_rel_width), and a
            // subquery's scan returning it is no trivial one (cost_subqueryscan's per-row
            // cpu_tuple_cost).
            let mut est = est;
            let whole = match &plan {
                Plan::Barrier { rti, .. }
                | Plan::FunctionScan { rti, .. }
                | Plan::Values { rti, .. }
                | Plan::CteScan { rti, .. }
                    if rti.0 != 0 && self.copy_marks.borrow().contains(&rti.0) =>
                {
                    let sub = matches!(plan, Plan::Barrier { .. });
                    if sub && est.node_type != "Subquery Scan" {
                        est.total += CPU_TUPLE_COST * rows;
                    }
                    24 + cols
                        .iter()
                        .enumerate()
                        .filter(|(k, c)| (sub && c.1.is_some()) || lneed.get(*k).copied().unwrap_or(true))
                        .map(|(_, c)| c.0)
                        .sum::<u32>()
                }
                _ => 0,
            };
            // (A foreign table's whole row under a ROW_MARK_COPY mark or as an UPDATE's
            // wholerow.)
            let whole = whole + scan.as_ref().map_or(0, |(sp, _)| self.fdw_whole_row_width(sp));
            // (cost_subqueryscan: a subquery's scan whose reltarget isn't the subquery's
            // whole select list, an output nothing above reads, is no trivial one either
            // (set_subquery_pathlist's trivial_pathtarget), though setrefs.c may still remove
            // the node once it is given the physical target list.)
            if whole == 0
                && matches!(plan, Plan::Barrier { secure: false, ref alias, .. } if !alias.is_empty())
                && est.node_type != "Subquery Scan"
                && lneed.iter().any(|x| !x)
            {
                est.total += CPU_TUPLE_COST * rows;
            }
            // (A function called in FROM is a Function Scan, which keeps its rows for a rescan
            // (ExecMaterializesOutput) whatever node its estimate came from: no Materialize
            // above it, its rescans at its run cost.)
            fn function_scan(p: &Plan) -> bool {
                match p {
                    Plan::Join { meta, .. } => meta.from_call.is_some(),
                    Plan::PlCall { .. } | Plan::FunctionScan { .. } => true,
                    Plan::Filter { input, .. } | Plan::Project { input, .. } => function_scan(input),
                    _ => false,
                }
            }
            let kind = match est.node_type {
                _ if function_scan(&plan) => InKind::FunctionScan,
                "Function Scan" => InKind::FunctionScan,
                "CTE Scan" => InKind::CteScan,
                "WorkTable Scan" => InKind::WorkTableScan,
                "Materialize" => InKind::Material,
                "Sort" => InKind::Sort,
                // (A subquery's scan, VALUES, an Append of several: no mark/restore.)
                _ => InKind::NoMark,
            };
            let fromless = match (&members, &plan) {
                (Some(_), Plan::Append { inputs, inh: None, .. }) => inputs
                    .iter()
                    .enumerate()
                    .filter_map(|(i, a)| fromless_arm(a).map(|e| (i, e.clone())))
                    .collect(),
                _ => Vec::new(),
            };
            let lateral = laterals
                .iter()
                .find(|(li, _)| *li == i)
                .map(|(_, ps)| (ps.clone(), ps.iter().fold(0u32, |m, e| m | s.leaves_of(e))));
            // A LATERAL item's join clauses moved into it (its Filter's clauses reading the
            // values it is passed): the relation's own rows are its input's, and each clause
            // sizes the join relation that brings its sides together. A subquery's
            // (cost_subqueryscan) are estimated as restrictions over Vars of two relations,
            // DEFAULT_EQ_SEL for `=`, and that estimate is the RestrictInfo's cached
            // norm_selec the join relation's size takes too; another item's parameterized
            // path is sized with the clauses' other side a constant
            // (get_parameterized_baserel_size), which caches nothing: the join relation
            // takes their join selectivity (`moved_sels`).
            let mut rows = rows;
            let mut rel_rows = rows;
            let mut moved: Vec<(u32, f64, Expr)> = Vec::new();
            if let Some((ps, _)) = &lateral
                && scan.is_none()
                && let Plan::Filter { input, pred } = &plan
            {
                let mut parts = Vec::new();
                conjuncts(pred.clone(), &mut parts);
                let reads = |e: &Expr| {
                    let mut f = false;
                    e.walk(&mut |x| f |= matches!(x, Expr::Outer(1, ..)));
                    f
                };
                if !parts.is_empty() && parts.iter().all(reads) {
                    let inner = crate::sql::explain::estimate(input, self.ctx);
                    rel_rows = inner.rows;
                    let to_group = |e: &Expr| -> Expr {
                        e.clone()
                            .transform(&mut |x| {
                                Ok(match x {
                                    Expr::Outer(1, k, t) => Expr::passed(ps, k, &t).unwrap_or(Expr::Outer(1, k, t)),
                                    Expr::Col(c, t) => Expr::Col(c + off, t),
                                    x => x,
                                })
                            })
                            .expect("a moved clause over the group row")
                    };
                    let subquery = est.node_type == "Subquery Scan";
                    let cat = self.ctx.catalog();
                    let icols = inner.cols.clone();
                    let vars = |k: usize| icols.get(k).and_then(|c| c.1.clone());
                    let e = costs::Est {
                        cat: &cat,
                        fmt: self.ctx.fmt(),
                        vars: &vars,
                        exprs: &[],
                        endpoint: None,
                        distinct: None,
                        user: None,
                        same_rel: true,
                    };
                    let mut sel = 1.0;
                    for p in &parts {
                        let gp = to_group(p);
                        let src = s.leaves_of(&gp) & !(1u32 << i);
                        // (NaN: the join selectivity, once every item is known.)
                        let ps = if subquery {
                            e.clause(&costs::level_vars_hidden(p, &|d| d == 1))
                        } else {
                            f64::NAN
                        };
                        if subquery {
                            sel *= ps;
                        }
                        moved.push((src, ps, gp));
                    }
                    if subquery {
                        rows = costs::clamp_rows(rel_rows * sel);
                    }
                }
            }
            // (A LATERAL subquery reading PlaceHolderVars of this level that hold sub-selects:
            // extract_lateral_references runs preprocess_phv_expression on each reference it
            // pulls out of the subquery, a SubPlan copy of this level per reference that the
            // plan never uses, the nested loop parameter being the PlaceHolderVar's own
            // ph_var, identify_current_nestloop_params.)
            if let Plan::Barrier { input, copies, .. } = &mut plan
                && let Some((_, ps)) = laterals.iter().find(|(li, _)| *li == i)
            {
                copies.clear();
                for (k, e) in ps.iter().enumerate() {
                    let Expr::Col(g, _) = e else { continue };
                    let Some(ph) = s.phv(*g) else { continue };
                    let mut holds = false;
                    ph.expr.walk(&mut |x| holds |= matches!(x, Expr::Subquery(q) if q.call.is_none()));
                    if !holds {
                        continue;
                    }
                    for _ in 0..lateral_refs(input, k) {
                        let copy = ph.expr.clone().transform(&mut |x| {
                            Ok(match x {
                                Expr::Subquery(mut q) if q.call.is_none() => {
                                    super::sublinkcopy::make_copy(&mut q);
                                    q.tlist = false;
                                    q.qual = false;
                                    Expr::Subquery(q)
                                }
                                x => x,
                            })
                        });
                        if let Ok(c) = copy {
                            copies.push(c);
                        }
                    }
                }
            }
            s.leaves.push(Leaf {
                plan,
                off,
                ncols: n,
                scan,
                rows,
                startup: est.startup,
                total: est.total,
                disabled: est.disabled as u32,
                has_alt: est.has_alt,
                kind,
                cols,
                fromless,
                members,
                lateral,
                proj,
                sys,
                whole,
                rel_rows,
                moved,
            });
        }
        s.moved_sels();
        // generate_join_implied_equalities: in a group of inner joins, each pair of an
        // equivalence class's columns from different FROM items can be joined on.
        // (The equalities as written, process_equivalence's order of the classes' members:
        // over the group's row, a removed self-join relation's columns the kept one's.)
        // (Kept for the planned join too: a level planned apart and read again by the level
        // above as items of its group, a FROM subquery's join, passes them on.)
        let (pairs, planned_written) = s.written_pairs(p, &alias);
        s.ec_written.extend(pairs);
        // (In a group with outer joins the inner joins' own: a join checks one equality a class,
        // so whatever is joined has the class's members equal, and an order of one is an order
        // of the class. Without them `r4 x r2` of `r4.k = r1.u AND r2.u = r1.u` had r4.k's order
        // taken for r2.u's.)
        let classes = s.kind == JoinKind::Inner;
        if classes && s.leaves.len() >= 3 {
            s.derive_equalities();
        }
        if classes {
            s.orient_ec_clauses();
        }
        // reduce_unique_semijoins: a semi join whose right side has at most one match
        // per row is an inner join.
        if s.kind == JoinKind::Semi && s.leaves.len() == 2 {
            let all: Vec<usize> = (0..s.clauses.len()).collect();
            if s.inner_unique(2, &all) || one_row_any(&s.leaves[1].plan) {
                s.kind = JoinKind::Inner;
            }
        }
        // (In a group: each semi join to one item, by its own clauses (TPC-H q18's IN over
        // a sub-select grouped by the compared column); its clauses join as an inner
        // join's.)
        if s.general {
            s.reduce_unique_semijoins();
        }
        if s.order.is_some() {
            // The width the sort sees: its projection's, else the whole row's.
            // (A column of a relation self-join elimination removed is the kept one's.)
            let kept = |g: usize| alias.get(g).copied().unwrap_or(g);
            let w: u32 = if sort_exprs.is_empty() {
                (0..width).map(|g| s.col_width(kept(g))).sum()
            } else {
                sort_exprs
                    .iter()
                    .map(|e| match e {
                        Expr::Col(g, _) if *g < width => s.col_width(kept(*g)),
                        e => costs::type_width(&e.ty()),
                    })
                    .sum()
            };
            if let Some(o) = &mut s.order {
                o.width = w;
            }
        }
        s.par = s.parallel_settings();
        let (best, sorted) = s.run()?;
        s.orient_derived();
        // Partitionwise join, when it is cheaper. (Under a LIMIT without an order: its
        // child joins planned for the rows it reads, the two compared for them.)
        let lim = s.order.as_ref().filter(|o| o.keys.is_empty() && o.complete && !o.hint).and_then(|o| match o.limit {
            Some((c, off)) if c > 0.0 && off >= 0.0 => Some((c, off)),
            _ => None,
        });
        let saved_lim = self.pw_limit.replace(lim);
        let ord = s.order.as_ref().filter(|o| !o.keys.is_empty() && o.complete && !o.hint).cloned();
        let saved_ord = self.pw_order.replace(ord.clone());
        // (PlaceHolderVars: a general group's tree computes them in each child join.)
        let pwj = if alias.iter().enumerate().all(|(i, &g)| i == g) && (s.phvs.is_empty() || s.general) {
            self.partitionwise(p, &s, &needed[..width.min(needed.len())])
        } else {
            None
        };
        self.pw_limit.set(saved_lim);
        self.pw_order.replace(saved_ord);
        // (A Merge Append of child joins in the ORDER BY's order, when it reads the rows
        // the query wants cheaper than the group's best path: generate_orderedappend_paths.)
        if let Some((_, _, _, pw_join, Some(ordered))) = &pwj
            && let Some(o) = &ord
            && ordered.len() > 1
        {
            let ests: Vec<_> = ordered.iter().map(|c| crate::sql::explain::estimate(&Arc::new(c.clone()), self.ctx)).collect();
            let n = ests.len() as f64;
            let cmp = 2.0 * CPU_OPERATOR_COST;
            let logn = n.log2();
            let rows: f64 = ests.iter().map(|e| e.rows).sum();
            let st = ests.iter().map(|e| e.startup).sum::<f64>() + cmp * n * logn;
            let tot = st + ests.iter().map(|e| e.total - e.startup).sum::<f64>() + rows * cmp * logn + CPU_TUPLE_COST * 0.5 * rows;
            let frac = |st: f64, tot: f64, rows: f64| match o.limit {
                Some((c, off)) if c > 0.0 && off >= 0.0 => {
                    let k = (c + off).min(rows.max(1.0));
                    st + (tot - st) * k / rows.max(1.0)
                }
                _ => tot,
            };
            // (At the query level's topmost scan/join relation the partitioned join has only
            // Append paths, apply_scanjoin_target_to_paths: the Merge Append competes with
            // the Append sorted.)
            let (bst, btot, brows) = match &pwj {
                Some((_, pw_total, pw_rows, _, _)) if scanjoin_top => {
                    let limit = match o.limit {
                        Some((c, off)) if c > 0.0 && off >= 0.0 => Some(c + off),
                        _ => None,
                    };
                    let (sst, stot) = costs::sort_cost(*pw_total, *pw_rows, o.width, limit);
                    (sst, stot, *pw_rows)
                }
                _ => (best.startup, best.total, best.rows),
            };
            // (add_path: a total fuzzily as cheap and a sooner start dominate too.)
            let (mt, bt) = (frac(st, tot, rows), frac(bst, btot, brows));
            if mt < bt || (mt <= bt * FUZZ && bst > st * FUZZ) {
                let mut inputs = Vec::new();
                for c in ordered.iter() {
                    let mut c = c.clone();
                    let mut x = &mut c;
                    loop {
                        match x {
                            Plan::Project { input, .. } | Plan::Filter { input, .. } => x = Arc::make_mut(input),
                            Plan::Join { meta, .. } => {
                                meta.presorted = true;
                                break;
                            }
                            _ => break,
                        }
                    }
                    inputs.push(Arc::new(c));
                }
                let keys = o
                    .keys
                    .iter()
                    .map(|&(g, desc, nulls_first)| SortKey {
                        expr: Expr::Col(g, s.col_type(g)),
                        desc,
                        nulls_first,
                        using: None,
                    })
                    .collect();
                let id = super::next_pw_id();
                self.pw_joins.borrow_mut().push((id, pw_join.clone()));
                *p = Plan::Sort {
                    input: Arc::new(Plan::Append { inputs, inh: None, alias: None, pw: Some(id), tree: None }),
                    keys,
                };
                return Some(true);
            }
        }
        let pwj = pwj.map(|(a, b, c, d, _)| (a, b, c, d));
        let pw_none = pwj.is_none();
        // The topmost scan/join relation keeps only partitionwise paths when it has any
        // (apply_scanjoin_target_to_paths), and its items' joins have partitionwise paths
        // whatever their cheapest is: an item that is a join of partitioned tables planned
        // plainly, as cheaper on its own, is planned again partitionwise (the forcing
        // `pw_agg_join` gives), and the group with it, which may then be joined partition by
        // partition (partition_join 553).
        // (Bounded: inside a retry a nested level's grouping resets the forcing, and the same
        // group was retried on a clone the `lifting` guard misses, until the stack ran out.)
        if pw_none
            && self.pw_retry.get() < 4
            && let Some((need_in, extra_in)) = as_given
            && s.leaves.iter().any(|l| join_item(&l.plan))
            && s.leaves.iter().enumerate().all(|(i, l)| join_item(&l.plan) || s.parted(i).is_some())
        {
            let mut q = p.clone();
            let saved_agg = self.pw_agg_join.replace(true);
            let saved_retry = self.pw_retry.get();
            self.pw_retry.set(saved_retry + 1);
            let saved_nested = self.join_nested.replace(false);
            self.absorbed.replace(extra_in);
            let r = self.plan_joins_with(&mut q, &need_in, order, sort_exprs);
            self.absorbed.take();
            self.join_nested.set(saved_nested);
            self.pw_agg_join.set(saved_agg);
            self.pw_retry.set(saved_retry);
            let mut top = &q;
            while let Plan::Project { input, .. } | Plan::Sort { input, .. } | Plan::Filter { input, .. } = top {
                top = input;
            }
            if r.is_some() && matches!(top, Plan::Append { pw: Some(_), .. }) {
                *p = q;
                return r;
            }
        }
        if let Some((children, pw_total, pw_rows, pw_join)) = pwj {
            let pw = match &s.order {
                Some(o) if sorted => {
                    let limit = match o.limit {
                        Some((c, off)) if c > 0.0 && off >= 0.0 => Some(c + off),
                        _ => None,
                    };
                    costs::sort_cost(pw_total, pw_rows, o.width, limit).1
                }
                _ => pw_total,
            };
            let frac = |st: f64, tot: f64, rows: f64, (c, off): (f64, f64)| {
                let k = (c + off).min(rows.max(1.0));
                st + (tot - st) * k / rows.max(1.0)
            };
            let cheaper = match lim {
                Some(l) => {
                    let st = children
                        .first()
                        .map_or(0.0, |c| crate::sql::explain::estimate(&Arc::new(c.clone()), self.ctx).startup);
                    frac(st, pw_total, pw_rows, l) < frac(best.startup, best.total, best.rows, l)
                }
                None => pw < best.total,
            };
            // (The topmost scan/join relation, partitioned, keeps only the partitionwise
            // paths: apply_scanjoin_target_to_paths drops the others.)
            if cheaper || self.pw_agg_join.get() || scanjoin_top {
                // (One child join needs no Append: Postgres removes it.)
                *p = if children.len() == 1 {
                    children.into_iter().next().unwrap()
                } else {
                    let inputs: Vec<Arc<Plan>> = children.into_iter().map(Arc::new).collect();
                    // (A join above may join this one partitionwise in turn.)
                    let id = super::next_pw_id();
                    self.pw_joins.borrow_mut().push((id, pw_join));
                    Plan::Append { inputs, inh: None, alias: None, pw: Some(id), tree: None }
                };
                return Some(false);
            }
        }
        // (Nothing the plan's nodes ask of the group changes while they are made either: the
        // classes' members and the clauses' reads asked once, as while the search ran.)
        s.memo.set(true);
        #[cfg(debug_assertions)]
        s.assert_classes_checked(&best);
        let (mut plan, layout) = s.build_whole(&best);
        s.memo.set(false);
        if let Plan::Join { meta, .. } = &mut plan {
            meta.fdw_alt = crate::sql::plan::FdwAlt(s.fdw_alt(&layout).map(Arc::new));
            if let Some((alt, cost)) = s.par_alt(&best, &layout) {
                meta.par_alt = crate::sql::plan::FdwAlt(Some(Arc::new(alt)));
                meta.par_alt_cost = crate::sql::plan::AltCost(cost);
            }
            let (total, start) = s.ord_alts(&best, &layout);
            meta.ord_alt = crate::sql::plan::FdwAlt(total.map(Arc::new));
            meta.ord_alt_start = crate::sql::plan::FdwAlt(start.map(Arc::new));
        }
        // The columns of equalities turned into constants stay needed up to the join.
        // (Of a semi or anti join in a group of more, only its left side's: the numbers past it are the join's own, not the
        // group's, where its right side's columns are elsewhere. Those are kept up to it already, `kept_at`.)
        let kept: Vec<usize> = match &*p {
            Plan::Join { kind, meta, nleft, .. } => meta
                .kept
                .iter()
                .filter(|&&c| !general || c < *nleft || !matches!(kind, JoinKind::Semi | JoinKind::Anti))
                .filter_map(|c| layout.iter().position(|g| g == c))
                .collect(),
            _ => Vec::new(),
        };
        if let Plan::Join { meta, .. } = &mut plan {
            for k in kept {
                if !meta.kept.contains(&k) {
                    meta.kept.push(k);
                }
            }
            // (The equalities as written over the planned row, where its columns come out.)
            meta.ec_written = planned_written
                .iter()
                .filter(|e| e.columns().iter().all(|c| layout.contains(c)))
                .map(|e| {
                    e.clone()
                        .transform(&mut |x| {
                            Ok(match x {
                                Expr::Col(g, t) => Expr::Col(layout.iter().position(|h| *h == g).unwrap_or(g), t),
                                x => x,
                            })
                        })
                        .expect("an equality over the planned row")
                })
                .collect();
            // (The trees kept beside the plan return its row through a projection of their
            // own: the same equalities over each one's join row. EXPLAIN reads a sort's
            // presorted groups off the class's first member as written, whichever tree
            // the sort is over.)
            let written = meta.ec_written.clone();
            for alt in [&mut meta.par_alt.0, &mut meta.ord_alt.0, &mut meta.ord_alt_start.0] {
                if let Some(Plan::Project { input, exprs }) = alt.as_mut().and_then(Arc::get_mut)
                    && let Some(Plan::Join { meta: am, .. }) = Arc::get_mut(input)
                {
                    am.ec_written = written
                        .iter()
                        .filter_map(|e| {
                            let mut ok = true;
                            let e = e
                                .clone()
                                .transform(&mut |x| {
                                    Ok(match x {
                                        Expr::Col(m, t) => match exprs.get(m) {
                                            Some(Expr::Col(i, _)) => Expr::Col(*i, t),
                                            _ => {
                                                ok = false;
                                                Expr::Col(m, t)
                                            }
                                        },
                                        x => x,
                                    })
                                })
                                .ok()?;
                            ok.then_some(e)
                        })
                        .collect();
                }
            }
        }
        // Back to the group's column order.
        let w = layout.len();
        let identity = layout.iter().enumerate().all(|(i, &g)| i == g)
            && w == width
            && alias.iter().enumerate().all(|(i, &g)| i == g);
        let out = if identity {
            plan
        } else {
            let exprs = (0..width)
                .map(|g| {
                    let g = alias[g];
                    let ty = match &s.leaves[s.leaf_of[g]].scan {
                        _ if s.phv(g).is_some() => s.col_type(g),
                        // (A column of no item, a removed relation's: `leaf_of` says nothing of it.)
                        Some((sp, _)) => match g.checked_sub(s.leaves[s.leaf_of[g]].off).and_then(|c| sp.table.columns.get(c)) {
                            Some(c) => c.ty.clone(),
                            None => DataType::Unknown,
                        },
                        _ => DataType::Unknown,
                    };
                    match layout.iter().position(|&x| x == g) {
                        Some(i) => Expr::Col(i, ty),
                        // (Nothing above reads it: NULL.)
                        None => {
                            if s.needed.get(g).copied().unwrap_or(false) {
                                s.misplaced(g);
                            }
                            Expr::Const(Value::Null, ty)
                        }
                    }
                })
                .collect();
            Plan::Project {
                input: Arc::new(plan),
                exprs,
            }
        };
        // (Or some of the items joined partitionwise first.)
        if pw_none && !sorted && alias.iter().enumerate().all(|(i, &g)| i == g) {
            *p = self.pw_subset(&s, needed, width, out);
            return Some(sorted);
        }
        *p = out;
        Some(sorted)
    }
}

/// A parameterized index path's clauses per index column: the join clauses (the
/// parameterized ones, past the relation's own `nrq`) before the restriction clauses, as
/// get_join_index_paths collects them.
fn join_clauses_first(mut cs: Vec<IClause>, nrq: usize) -> Vec<IClause> {
    cs.sort_by_key(|c| (c.col, c.qual < nrq));
    cs
}

/// An item that is a join planned as a group of its own (through projections and
/// filters), not a partitionwise join's Append.
fn join_item(p: &Plan) -> bool {
    match p {
        Plan::Project { input, .. } | Plan::Filter { input, .. } => join_item(input),
        Plan::Join { params, .. } => params.is_empty(),
        _ => false,
    }
}

/// A LATERAL item that is a join Postgres would have pulled up into the query: a join
/// relation has no lateral_vars to cache it by (get_memoize_path).
pub(super) fn lateral_join_leaf(p: &Plan) -> bool {
    let mut q: &Plan = p;
    while let Plan::Project { input, exprs } = q
        && !exprs.iter().any(Expr::is_volatile)
    {
        q = input;
    }
    while let Plan::Filter { input, .. } = q {
        q = input;
    }
    matches!(q, Plan::Join { .. })
}

/// The order a LIMIT that reads a constant number of rows, or a cursor's tuple fraction,
/// plans a join group for (no keys): its cheapest path for that fraction.
fn limit_order(lim: Option<(f64, f64)>) -> Option<Order> {
    match lim {
        Some((c, off)) if (c > 0.0 && off >= 0.0) || super::cursor_fraction(c).is_some() => Some(Order {
            keys: Vec::new(),
            complete: true,
            limit: Some((c, off)),
            width: 0,
            hint: false,
        }),
        _ => None,
    }
}
