//! Automatically updatable views (rewriteHandler.c's `rewriteTargetView`): INSERT / UPDATE /
//! DELETE on a simple view becomes the same statement on its base table, with the view's
//! columns as expressions over the base row and its WHERE added as a filter.

use super::ast::{self, inner};
use super::perms::Perms;
use super::{Binder, Level, Scope, ScopeRel, derived_rel, table_rel};
use crate::catalog::{Relation, Table, ViewDef};
use crate::error::{Error, Result, code};
use crate::sql::expr::Expr;
use crate::sql::plan::OutCol;
use pg_query::NodeEnum;
use pg_query::protobuf as pb;
use std::collections::BTreeSet;
use std::sync::Arc;

/// A view column: its value over the base row, and the base column when it is a plain one.
#[derive(Clone, Debug)]
pub struct ViewCol {
    pub name: String,
    pub expr: Expr,
    pub base: Option<usize>,
    /// Why it can't be written (when `base` is None).
    pub why: &'static str,
    /// What reading it needs besides the relation under the view: its sub-selects' relations, as
    /// the view's owner, and the functions it calls.
    pub needs: Arc<Perms>,
}

/// An automatically updatable view resolved down to its base table.
#[derive(Clone, Debug)]
pub struct ViewBase {
    pub view: Arc<ViewDef>,
    pub base: Arc<Table>,
    pub cols: Vec<ViewCol>,
    /// Every view layer's WHERE over the base row, innermost first: (view, condition, whether
    /// a check option makes new rows satisfy it).
    pub conds: Vec<(String, Expr, bool)>,
    /// What each of `conds` needs, as `ViewCol::needs`.
    pub cond_needs: Vec<Perms>,
    /// The views written through, outermost first, each with its columns' places in the
    /// relation under it (and why a column has none).
    pub layers: Vec<(Arc<ViewDef>, Vec<Option<usize>>, Vec<&'static str>)>,
    /// The columns of the relation under each of `layers` that its query reads, whichever of its
    /// outputs the statement does.
    pub reads: Vec<BTreeSet<i16>>,
    /// `reads` of each output alone.
    pub col_reads: Vec<BTreeSet<i16>>,
    /// `reads` of the view's WHERE alone.
    pub cond_reads: BTreeSet<i16>,
    /// The relation under the view as its query has it, asked for with `shallow`.
    pub seen: Option<ScopeRel>,
}

impl ViewBase {
    /// The innermost view's alias for its relation (`FROM base_tbl b`): the result
    /// relation's name once the rewriter makes it the target.
    pub fn base_alias(&self) -> Option<String> {
        let v = self.layers.last().map_or(&self.view, |l| &l.0);
        match v.query.look().ok().as_ref().and_then(|l| l.kind()) {
            Some(NodeEnum::SelectStmt(s)) => match s.from_clause.first().and_then(inner) {
                // (Not one the engine added when the relation was renamed.)
                Some(NodeEnum::RangeVar(rv)) => rv.alias.as_ref().map(ast::alias_name).filter(|a| a.written).map(|a| a.name.to_string()),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether the innermost view reads its relation with inheritance (no ONLY).
    pub fn base_inh(&self) -> bool {
        let v = self.layers.last().map_or(&self.view, |l| &l.0);
        match v.query.look().ok().as_ref().and_then(|l| l.kind()) {
            Some(NodeEnum::SelectStmt(s)) => match s.from_clause.first().and_then(inner) {
                Some(NodeEnum::RangeVar(rv)) => rv.inh,
                _ => true,
            },
            _ => true,
        }
    }
}

/// Why a view isn't automatically updatable: the view at fault and the error detail.
pub type NotUpdatable = (String, &'static str);

pub(crate) const NON_COLUMN: &str =
    "View columns that are not columns of their base relation are not updatable.";
const SYSTEM_COLUMN: &str = "View columns that refer to system columns are not updatable.";

/// What a view's column takes by default, and the column of the base table that is.
struct ViewDefault {
    view: Arc<ViewDef>,
    column: usize,
    base: Option<usize>,
    name: String,
    ty: crate::types::DataType,
    def: crate::catalog::Def,
}

/// Whether an INSERT may have a value for column `col` that is no DEFAULT.
fn takes_a_value(col: &crate::catalog::Column, overriding: bool) -> Result<()> {
    let always = |detail: String| Error::new(code::GENERATED_ALWAYS, format!("cannot insert a non-DEFAULT value into column \"{}\"", col.name)).detail(detail);
    if col.generated.is_some() {
        return Err(always(format!("Column \"{}\" is a generated column.", col.name)));
    }
    if col.identity == Some(crate::catalog::Identity::Always) && !overriding {
        return Err(always(format!("Column \"{}\" is an identity column defined as GENERATED ALWAYS.", col.name)).hint("Use OVERRIDING SYSTEM VALUE to override."));
    }
    Ok(())
}

impl ViewBase {
    /// What the columns of the views written through take by default (build_column_default at each), the outermost first:
    /// the view's own default, else that of the column's domain.
    fn defaults(&self, cat: &crate::catalog::Catalog) -> Vec<ViewDefault> {
        let mut out = Vec::new();
        for (k, (v, ..)) in self.layers.iter().enumerate() {
            for (c, (name, ty)) in v.columns.iter().enumerate() {
                let base = self.layers[k..].iter().try_fold(c, |c, l| l.1.get(c).copied().flatten());
                let domain = || cat.domains.get(&self.base.columns.get(base?)?.domain?)?.default.clone();
                if let Some(def) = v.defaults.get(c).cloned().flatten().or_else(domain) {
                    out.push(ViewDefault { view: v.clone(), column: c, base, name: name.clone(), ty: ty.clone(), def });
                }
            }
        }
        out
    }

    /// An INSERT (`verb`: it, or a MERGE's) gives the views' columns with a default a value, whether they are
    /// written or not, and the rewriter treats it as one: it can't go to what isn't a column, or is generated.
    pub(crate) fn defaults_insertable(&self, cat: &crate::catalog::Catalog, verb: &str, overriding: bool) -> Result<()> {
        for ViewDefault { view: v, column: c, base, .. } in self.defaults(cat) {
            let Some(i) = base else {
                let why = self.layers.iter().find(|l| l.0.oid == v.oid).and_then(|l| l.2.get(c)).copied().unwrap_or(NON_COLUMN);
                return Err(Error::new(code::FEATURE_NOT_SUPPORTED, format!("cannot {verb} column \"{}\" of view \"{}\"", v.columns[c].0, v.name)).detail(why));
            };
            takes_a_value(&self.base.columns[i], overriding)?;
        }
        Ok(())
    }

    /// The view's columns as a FROM item named `alias` (expressions over the base row).
    pub fn scope_rel(&self, alias: &str) -> ScopeRel {
        let cols: Vec<OutCol> = self
            .cols
            .iter()
            .map(|c| OutCol {
                name: c.name.clone(),
                ty: c.expr.ty(),
                table: self.view.oid,
                attnum: 0,
                domain_array: None,
                domain: None,
                collation: None,
            })
            .collect();
        let mut rel = derived_rel(alias, &cols, 0);
        for (i, (sc, vc)) in rel.cols.iter_mut().zip(&self.cols).enumerate() {
            sc.expr = self.outside(i, vc.expr.clone());
            sc.attnum = i as i16 + 1;
            sc.src = Some(-1);
        }
        // (What a computed column reads may not be a column of the view: it goes by the table column's collation all the same. Of no
        // relation, so that nothing else is known of it.)
        for (i, c) in self.base.columns.iter().enumerate().filter(|(_, c)| !c.dropped) {
            if let Some(coll) = &c.collation {
                rel.cols.push(super::ScopeCol {
                    name: String::new(),
                    expr: Expr::Col(i, c.ty.clone()),
                    hidden: true,
                    merged: false,
                    table: 0,
                    attnum: 0,
                    collation: Some(super::Coll::Implicit(coll.clone())),
                    src: None,
                    rowtype_col: None,
                    domain: None,
                    opaque_record: false,
                    renamed: false,
                });
            }
        }
        // Its whole row (RETURNING `v`, `old`, `new`) has the view's row type.
        rel.rel = Some(self.view.oid);
        rel
    }

    /// `e`, what column `i` of the view is, as it stands in a statement that writes through the view: a COLLATE written in it is the
    /// view's, and the column's collation an implicit one there (a Var's varcollid).
    fn outside(&self, i: usize, e: Expr) -> Expr {
        let mut written = false;
        e.walk(&mut |x| written |= matches!(x, Expr::Collate(_, _, l) if *l > super::IMPLICIT_COLLATE));
        let ty = e.ty();
        if !written || !ty.collatable() {
            return e;
        }
        let coll = match (self.view.collations.get(i), &e) {
            (Some(Some(c)), _) => c.clone(),
            (Some(None), _) => ty.default_collation().unwrap_or_default().to_string(),
            (None, Expr::Collate(_, c, _)) => c.clone(),
            _ => return e,
        };
        // (At the top, casts aside, it is all that is asked: that one is implicit, whatever is under it.)
        fn top(e: Expr, coll: &str) -> std::result::Result<Expr, Expr> {
            Ok(match e {
                Expr::Collate(x, c, _) if c == coll => Expr::Collate(x, c, super::IMPLICIT_COLLATE),
                Expr::Cast(x, from, to, k) if from.collatable() => match top(*x, coll) {
                    Ok(x) => Expr::Cast(Box::new(x), from, to, k),
                    Err(x) => return Err(Expr::Cast(Box::new(x), from, to, k)),
                },
                Expr::Relabel(x, t) if x.ty().collatable() => match top(*x, coll) {
                    Ok(x) => Expr::Relabel(Box::new(x), t),
                    Err(x) => return Err(Expr::Relabel(Box::new(x), t)),
                },
                e => return Err(e),
            })
        }
        let e = match top(e, &coll) {
            Ok(e) => return e,
            Err(e) => e,
        };
        // (Written as the column's own and beside no other, it derives that as an implicit one too: the expression stays what an index is on.)
        let mut one = true;
        e.walk(&mut |x| match x {
            Expr::Collate(_, c, _) => one &= *c == coll,
            Expr::Col(i, _) => one &= self.base.columns.get(*i).is_none_or(|c| c.collation.as_ref().is_none_or(|c| *c == coll)),
            _ => {}
        });
        if !one || coll == "default" && !matches!(e, Expr::Collate(..)) {
            return Expr::Collate(Box::new(e), coll, super::IMPLICIT_COLLATE);
        }
        e.rewrite(&mut |x| match x {
            Expr::Collate(x, c, l) if l > super::IMPLICIT_COLLATE => Expr::Collate(x, c, super::IMPLICIT_COLLATE),
            x => x,
        })
    }

    /// This one with the base table's system columns at `sys` in the row its columns and conditions are read from.
    /// (As it was bound they are right behind the columns, where a check option finds them.) None: it reads none.
    pub fn at(&self, sys: usize) -> Option<ViewBase> {
        if !self.reads_sys() {
            return None;
        }
        let n = self.base.columns.len();
        let mut v = self.clone();
        let put = |e: &mut Expr| *e = std::mem::replace(e, Expr::bool(true)).remap_cols(&|i| if i < n { i } else { i - n + sys });
        v.cols.iter_mut().for_each(|c| put(&mut c.expr));
        v.conds.iter_mut().for_each(|c| put(&mut c.1));
        Some(v)
    }

    /// Whether a column or a condition of the views reads a system column of the base table: its scan has to
    /// have them. (`tableoid` tells a parent's members apart.)
    pub fn reads_sys(&self) -> bool {
        let n = self.base.columns.len();
        self.cols.iter().map(|c| &c.expr).chain(self.conds.iter().map(|c| &c.1)).any(|e| e.columns().iter().any(|i| *i >= n))
    }

    /// `view_cols_are_auto_updatable` view by view, outermost first: the first of the
    /// `required` top-level columns a view doesn't have as a plain column of the relation
    /// under it (in its column order): the view, its column, and why.
    pub fn first_not_updatable(&self, required: &[usize]) -> Option<(String, String, &'static str)> {
        let mut req = required.to_vec();
        for (view, map, why) in &self.layers {
            for (k, m) in map.iter().enumerate() {
                if m.is_none() && req.contains(&k) {
                    let name = view.columns.get(k).map_or_else(String::new, |c| c.0.clone());
                    return Some((view.name.clone(), name, why[k]));
                }
            }
            req = req.iter().filter_map(|k| map.get(*k).copied().flatten()).collect();
        }
        None
    }

    /// The conditions new rows must satisfy, innermost view first.
    pub fn checks(&self) -> Vec<(String, Expr)> {
        self.conds
            .iter()
            .filter(|c| c.2)
            .map(|c| (c.0.clone(), c.1.clone()))
            .collect()
    }

    /// The views' WHERE conditions split as rewriteTargetView adds them: a security barrier
    /// view's become security quals of the base relation (sublinks in them stay
    /// SubPlans), one level a view, the innermost view's first (rewriteTargetView puts each at
    /// the head of securityQuals as it gets to it, the outermost first); the others the
    /// statement's quals (pull_up_sublinks sees them), ANDed, the outer view's first.
    pub fn filters_by_security(&self) -> (Vec<Expr>, Option<Expr>) {
        let secure = |name: &str| {
            std::iter::once(&self.view)
                .chain(self.layers.iter().map(|l| &l.0))
                .any(|v| v.name == name && v.option("security_barrier"))
        };
        let and = |v: Vec<Expr>| (!v.is_empty()).then(|| Expr::And(v));
        let (s, p): (Vec<_>, Vec<_>) = self.conds.iter().rev().partition(|c| secure(&c.0));
        (s.into_iter().rev().map(|c| c.1.clone()).collect(), and(p.into_iter().map(|c| c.1.clone()).collect()))
    }

    /// All the views' WHERE conditions, ANDed.
    pub fn filter(&self) -> Option<Expr> {
        match self.conds.len() {
            0 => None,
            // (The outer view's first: the rewriter adds each view's as it gets to it.)
            _ => Some(Expr::And(self.conds.iter().rev().map(|c| c.1.clone()).collect())),
        }
    }
}

/// Whether a select-list item names a system column of the base relation (`t`'s, when it
/// has no user column of that name).
fn system_column_ref(n: &pb::Node, t: &Table, alias: &str) -> bool {
    let Some(NodeEnum::ResTarget(rt)) = inner(n) else {
        return false;
    };
    let Some(NodeEnum::ColumnRef(c)) = rt.val.as_deref().and_then(inner) else {
        return false;
    };
    let names: Vec<&str> = c.fields.iter().filter_map(ast::sval).collect();
    if names.len() != c.fields.len() {
        return false;
    }
    let col = match names.as_slice() {
        [col] => *col,
        [q, col] if *q == alias => *col,
        _ => return false,
    };
    t.column_index(col).is_none() && crate::exec::scan::SYS_COLS.iter().any(|(n, _)| *n == col)
}

impl Binder<'_, '_> {
    /// Resolve a view for INSERT / UPDATE / DELETE (`cols`: whether the statement assigns
    /// columns). `cascaded`: an outer view has WITH CASCADED CHECK OPTION.
    pub(crate) fn auto_update_view(
        &mut self,
        v: &Arc<ViewDef>,
        cols: bool,
        cascaded: bool,
    ) -> Result<std::result::Result<ViewBase, NotUpdatable>> {
        self.check_view_restricted(v)?;
        if self.written_views.contains(&v.oid) {
            return Err(super::rules::ring(&v.name));
        }
        self.written_views.push(v.oid);
        let r = crate::stack::guard(|| self.view_update_layer(v, cols, cascaded, false));
        self.written_views.pop();
        r
    }

    /// `auto_update_view`, down to the base table; `shallow`: only this view's own query
    /// (`view_query_is_auto_updatable`), its base relation a view written as itself.
    pub(crate) fn view_update_layer(
        &mut self,
        v: &Arc<ViewDef>,
        cols: bool,
        cascaded: bool,
        shallow: bool,
    ) -> Result<std::result::Result<ViewBase, NotUpdatable>> {
        let (query, mode) = v.query.look()?.apart();
        self.with_mode(mode, |b| b.view_update_layer_in(v, &query, cols, cascaded, shallow)).0
    }

    fn view_update_layer_in(
        &mut self,
        v: &Arc<ViewDef>,
        query: &pb::Node,
        cols: bool,
        cascaded: bool,
        shallow: bool,
    ) -> Result<std::result::Result<ViewBase, NotUpdatable>> {
        let fail = |why: &'static str| Ok(Err((v.name.clone(), why)));
        let Some(NodeEnum::SelectStmt(s)) = &query.node else {
            return fail(SINGLE);
        };
        if !s.distinct_clause.is_empty() {
            return fail("Views containing DISTINCT are not automatically updatable.");
        }
        if !s.group_clause.is_empty() {
            return fail("Views containing GROUP BY are not automatically updatable.");
        }
        if s.having_clause.is_some() {
            return fail("Views containing HAVING are not automatically updatable.");
        }
        if s.op != pb::SetOperation::SetopNone as i32 {
            return fail(
                "Views containing UNION, INTERSECT, or EXCEPT are not automatically updatable.",
            );
        }
        if s.with_clause.is_some() {
            return fail("Views containing WITH are not automatically updatable.");
        }
        if s.limit_count.is_some() || s.limit_offset.is_some() {
            return fail("Views containing LIMIT or OFFSET are not automatically updatable.");
        }
        if !s.values_lists.is_empty() || s.from_clause.len() != 1 {
            return fail(SINGLE);
        }
        let rv = match inner(&s.from_clause[0]) {
            Some(NodeEnum::RangeVar(rv)) => rv,
            Some(NodeEnum::RangeTableSample(_)) => {
                return fail("Views containing TABLESAMPLE are not automatically updatable.");
            }
            _ => return fail(SINGLE),
        };
        let schema = if rv.schemaname.is_empty() {
            None
        } else {
            Some(rv.schemaname.as_str())
        };
        // (The name its columns are written with, also when it was renamed since.)
        let named = rv.alias.as_ref().map(ast::alias_name);
        let alias = named.as_ref().map_or(&*rv.relname, |a| a.name).to_string();
        // Its columns under the names the FROM item gives them.
        let given = rv.alias.as_ref().map(|a| ast::names(&a.colnames)).unwrap_or_default();
        let cascade_down = cascaded || v.check_option.as_deref() == Some("cascaded");
        // The base relation: a table, or another automatically updatable view.
        let (base, inner_view, rel) =
            match self.named_relation(schema, &rv.relname)? {
                Some(Relation::Table(t)) => {
                    let rel = table_rel(&t, &alias, None);
                    (t, None, rel)
                }
                // A view with INSTEAD OF triggers for the statement's events takes the write
                // itself (the rewrite stops there).
                Some(Relation::View(iv))
                    if !iv.materialized
                        && (shallow || self.rule_target == Some(iv.oid) || self.instead_triggers_for(iv.oid)) =>
                {
                    let t = iv.as_table();
                    let rel = table_rel(&t, &alias, None);
                    (t, None, rel)
                }
                Some(Relation::View(iv)) if !iv.materialized => {
                    match self.auto_update_view(&iv, cols, cascade_down)? {
                        Ok(vb) => {
                            let rel = vb.scope_rel(&alias);
                            (vb.base.clone(), Some(vb), rel)
                        }
                        Err(e) => return Ok(Err(e)),
                    }
                }
                _ => return fail(SINGLE),
            };
        let mut rel = rel;
        for (c, n) in rel.cols.iter_mut().filter(|c| !c.hidden).zip(&given) {
            c.name = n.clone();
        }
        // (By its schema too, where it has no alias.)
        rel.schema = match &named {
            Some(a) => a.schema.map(str::to_string),
            None => {
                let of = inner_view.as_ref().map_or(base.schema, |iv| iv.view.schema);
                Some(self.cat.schema_name(of).to_string())
            }
        };
        // (As the view's query has it: a FROM item.)
        rel.src = Some(rv.location);
        rel.cols.iter_mut().for_each(|c| c.src = Some(rv.location));
        if !named.as_ref().is_some_and(|a| a.implicit_cols) {
            // (Under a name of its own a column goes by that: `bind_range_var`.)
            rel.cols.iter_mut().filter(|c| !c.hidden).take(given.len()).for_each(|c| c.rename(c.name.clone()));
        }
        // (The base table's system columns are behind its own: `ViewBase::at`.)
        if inner_view.is_none() && self.cat.tables.contains_key(&base.oid) {
            rel.sys_col = Some(base.columns.len());
        }
        // Select-list items naming a system column of the base table can't be written.
        let targets_list = s.target_list.clone();
        let mut sys_cols: Vec<usize> = Vec::new();
        // Over a view: which of its columns each item names (a plain reference).
        let mut names_under: Vec<Option<usize>> = Vec::new();
        {
            // The columns of the relation right under the view.
            let mut under_names: Vec<Option<String>> = match &inner_view {
                Some(iv) => iv.view.columns.iter().map(|c| Some(c.0.clone())).collect(),
                None => (base.columns.iter())
                    .map(|c| (!c.dropped).then(|| c.name.clone()))
                    .collect(),
            };
            for (c, n) in under_names.iter_mut().flatten().zip(&given) {
                *c = n.clone();
            }
            let col_index =
                |n: &str| under_names.iter().position(|x| x.as_deref() == Some(n));
            let live = under_names.iter().filter(|c| c.is_some()).count();
            let mut pos = 0;
            for t in &targets_list {
                let star = matches!(inner(t), Some(NodeEnum::ResTarget(rt))
                    if matches!(rt.val.as_deref().and_then(inner), Some(NodeEnum::ColumnRef(c))
                        if matches!(c.fields.last().and_then(inner), Some(NodeEnum::AStar(_)))));
                if star {
                    pos += live;
                    names_under.extend(
                        (0..under_names.len())
                            .filter(|i| under_names[*i].is_some())
                            .map(Some),
                    );
                    continue;
                }
                names_under.push(match inner(t) {
                    Some(NodeEnum::ResTarget(rt)) => match rt.val.as_deref().and_then(inner) {
                        Some(NodeEnum::ColumnRef(c)) => {
                            let names: Vec<&str> = c.fields.iter().filter_map(ast::sval).collect();
                            match names.as_slice() {
                                [n] => col_index(n),
                                [q, n] if *q == alias => col_index(n),
                                _ => None,
                            }
                        }
                        _ => None,
                    },
                    _ => None,
                });
                if inner_view.is_none()
                    && system_column_ref(t, &base, &alias)
                {
                    sys_cols.push(pos);
                }
                pos += 1;
            }
        }
        // Bind the view's select list and WHERE over the base row, as the view owner. The column
        // reads don't count as SELECTs here (`require_view_reads`); what else each output and the
        // WHERE need is kept for the statement (`require_view_bodies`).
        let saved_perms = std::mem::take(&mut self.perms);
        let base_oid = inner_view.as_ref().map_or(base.oid, |iv| iv.view.oid);
        let saved_as = self.check_as;
        self.check_as = self.view_role(v);
        let mut lvl = Level::new();
        lvl.barrier = true;
        let seen = shallow.then(|| rel.clone());
        lvl.scope = Scope { rels: vec![ScopeRel { target: true, ..rel }] };
        self.levels.push(lvl);
        let saved_reach = self.leave_statement();
        // (Of sub-selects in it: the relation written has them where it reads one, `reads_sys`.)
        self.names_sys(query, Some(v.query.sql.len()));
        // (What it reads of the relation is the view's to read: noted, whatever is of the statement's target.)
        let saved_target = (self.target_read, self.target_refs.take(), std::mem::take(&mut self.target_noted));
        let r = (|| -> Result<_> {
            let (mut targets, mut col_reads, mut cond_reads) = (Vec::new(), Vec::new(), BTreeSet::new());
            for item in &targets_list {
                let mut reads = BTreeSet::new();
                let (bound, needs) = self.needing(base_oid, inner_view.as_ref(), &mut reads, |b| {
                    b.in_clause(super::Clause::Select, |b| b.bind_targets(std::slice::from_ref(item)))
                })?;
                let needs = Arc::new(needs);
                col_reads.extend(bound.iter().map(|_| reads.clone()));
                targets.extend(bound.into_iter().map(|t| (t, needs.clone())));
            }
            let st = std::mem::take(&mut self.level().st);
            let cond = match s.where_clause.as_deref() {
                Some(w) => Some(self.needing(base_oid, inner_view.as_ref(), &mut cond_reads, |b| {
                    let e = b.in_clause(super::Clause::Where, |b| b.bind_expr(w))?;
                    b.coerce_bool(e, "WHERE")
                })?),
                None => None,
            };
            let reads: BTreeSet<i16> = col_reads.iter().chain([&cond_reads]).flatten().copied().collect();
            Ok((targets, st, cond, reads, (col_reads, cond_reads)))
        })();
        (self.target_read, self.target_refs, self.target_noted) = saved_target;
        self.back_in_statement(saved_reach);
        self.levels.pop();
        self.check_as = saved_as;
        self.perms = saved_perms;
        let (targets, st, cond, own_reads, (col_reads, cond_reads)) = r?;
        if !st.aggs.is_empty() {
            return fail("Views that return aggregate functions are not automatically updatable.");
        }
        if !st.windows.is_empty() {
            return fail("Views that return window functions are not automatically updatable.");
        }
        if !st.srfs.is_empty() {
            return fail(
                "Views that return set-returning functions are not automatically updatable.",
            );
        }
        let n = base.columns.len();
        // Each column's place in the relation right under the view.
        let under: Vec<Option<usize>> = targets
            .iter()
            .enumerate()
            .map(|(k, (t, _))| match &inner_view {
                _ if sys_cols.contains(&k) => None,
                Some(_) => names_under.get(k).copied().flatten(),
                None => match &t.expr {
                    Expr::Col(c, _) if *c < n => Some(*c),
                    _ => None,
                },
            })
            .collect();
        let cols_out: Vec<ViewCol> = targets
            .into_iter()
            .zip(&v.columns)
            .enumerate()
            .map(|(k, ((t, needs), (name, _)))| {
                let base_col = match &t.expr {
                    Expr::Col(c, _) if *c < n => Some(*c),
                    _ => None,
                };
                ViewCol {
                    name: name.clone(),
                    expr: t.expr,
                    base: base_col,
                    why: if sys_cols.contains(&k) { SYSTEM_COLUMN } else { NON_COLUMN },
                    needs,
                }
            })
            .collect();
        // (Its own columns: a lower view's computed ones make an error about them later.)
        if cols && under.iter().all(|c| c.is_none()) {
            return fail("Views that have no updatable columns are not automatically updatable.");
        }
        let whys: Vec<&'static str> = (0..under.len())
            .map(|k| if sys_cols.contains(&k) { SYSTEM_COLUMN } else { NON_COLUMN })
            .collect();
        let mut layers = vec![(v.clone(), under, whys)];
        let mut reads = vec![own_reads];
        let (mut conds, mut cond_needs) = match inner_view {
            Some(iv) => {
                layers.extend(iv.layers);
                reads.extend(iv.reads);
                (iv.conds, iv.cond_needs)
            }
            None => Default::default(),
        };
        if let Some((c, needs)) = cond {
            conds.push((v.name.clone(), c, cascaded || v.check_option.is_some()));
            cond_needs.push(needs);
        }
        Ok(Ok(ViewBase {
            view: v.clone(),
            base,
            cols: cols_out,
            conds,
            cond_needs,
            layers,
            reads,
            col_reads,
            cond_reads,
            seen,
        }))
    }

    /// Binds a part of a view's query over the relation under it, `oid`, with what it needs besides that
    /// relation, whose columns read go to `reads`. If that is a view, `under`: what each column of it
    /// needs which is read, too. (Of a relation nothing is noted unless it is required: an entry for it
    /// is put in to note its columns.)
    fn needing<R>(&mut self, oid: u32, under: Option<&ViewBase>, reads: &mut BTreeSet<i16>, f: impl FnOnce(&mut Self) -> Result<R>) -> Result<(R, Perms)> {
        let outer = std::mem::take(&mut self.perms);
        let at = self.require_rel(oid, 0);
        let r = f(self);
        reads.extend(&self.perms.rels[at].select_cols);
        if let Some(u) = under {
            let of = self.check_as;
            self.require_view_outputs(u, of);
        }
        self.perms.rels.retain(|p| p.privs != 0);
        let needs = std::mem::replace(&mut self.perms, outer);
        Ok((r?, needs))
    }

    /// What the outputs of `vb` need that the statement read (`note_col`), noted for `as_user`.
    fn require_view_outputs(&mut self, vb: &ViewBase, as_user: Option<u32>) {
        let Some(read) = self.perms.rels.iter().find(|p| p.oid == vb.view.oid && p.as_user == as_user).map(|p| p.select_cols.clone()) else {
            return;
        };
        for (k, c) in vb.cols.iter().enumerate() {
            if read.contains(&(k as i16 + 1)) {
                self.perms.add(&c.needs);
            }
        }
    }

    /// What a write through updatable view `vb`, all of it bound, needs of the views' queries, whose
    /// range tables come with what the rewriter takes from them (rewriteTargetView): of each output
    /// read, and of the views' conditions, an INSERT's only where a check option has them
    /// (`insert`).
    /// A statement that reads the view (needs SELECT on it) reads what is under it, too.
    pub(crate) fn require_view_bodies(&mut self, vb: &ViewBase, insert: bool) {
        let as_user = self.target_as();
        let read = |p: &super::perms::RelPerm| {
            p.oid == vb.view.oid && p.as_user == as_user && (p.privs & crate::catalog::acl::SELECT != 0 || !p.select_cols.is_empty())
        };
        let reads = match self.written_through.needs {
            Some(_) => self.reads_target(),
            None => self.perms.rels.iter().any(read),
        };
        if reads {
            self.require_view_reads(vb);
        }
        self.require_view_outputs(vb, as_user);
        for (c, needs) in vb.conds.iter().zip(&vb.cond_needs) {
            if c.2 || !insert {
                self.perms.add(needs);
            }
        }
    }
}

impl Binder<'_, '_> {
    /// The defaults of a statement's columns through views (rewriteTargetListIU): each view's own come
    /// before those of the relation under it, the outermost first. `rules`: the base table's. `over_user`:
    /// OVERRIDING USER VALUE, under which an identity column takes its own.
    pub(crate) fn apply_view_defaults(&mut self, rules: &mut crate::sql::plan::TableRules, view: Option<&ViewBase>, over_user: bool) -> Result<()> {
        let mut done = vec![false; rules.defaults.len()];
        let cat = self.cat.clone();
        for d in view.into_iter().flat_map(|v| v.defaults(&cat)) {
            if let Some(i) = d.base.filter(|i| !(over_user && rules.table.columns[*i].identity.is_some()) && !std::mem::replace(&mut done[*i], true)) {
                rules.defaults[i] = Some(self.bind_default(&d.ty, &d.name, &d.def, i, &mut rules.late)?);
            }
        }
        Ok(())
    }

    /// `SET column = DEFAULT` through a view: the default of the view that is named, or of the column's domain, else NULL,
    /// whatever the column under it has (rewriteTargetListIU, before the view is written through).
    pub(crate) fn set_view_default(&mut self, vb: &ViewBase, column: &str) -> Result<Expr> {
        let cat = self.cat.clone();
        match vb.defaults(&cat).into_iter().find(|d| d.view.oid == vb.view.oid && d.name == column) {
            Some(d) => self.bind_def_at(super::place::Place::Default(&d.ty, &d.name), &d.def),
            None => Ok(Expr::null(crate::types::DataType::Unknown)),
        }
    }

    /// `apply_view_defaults`, and `defaults_insertable`, for the views an INSERT was rewritten through before it came to
    /// this relation, `view` or a table.
    pub(crate) fn apply_defaults_above(&mut self, rules: &mut crate::sql::plan::TableRules, view: Option<&ViewBase>, (over_system, over_user): (bool, bool)) -> Result<()> {
        for (name, value) in self.written_through.defaults.clone() {
            let i = match view {
                Some(v) => match v.cols.iter().find(|c| c.name == name) {
                    Some(ViewCol { base: Some(i), .. }) => *i,
                    c => {
                        return Err(Error::new(code::FEATURE_NOT_SUPPORTED, format!("cannot insert into column \"{name}\" of view \"{}\"", v.view.name))
                            .detail(c.map_or(NON_COLUMN, |c| c.why)));
                    }
                },
                None => rules.table.column_index(&name).ok_or_else(|| crate::error::internal("a view's default for no column"))?,
            };
            takes_a_value(&rules.table.columns[i], over_system || over_user)?;
            if !(over_user && rules.table.columns[i].identity.is_some()) {
                rules.defaults[i] = Some(self.bind_expr(&value)?);
            }
        }
        Ok(())
    }

    /// Whether view `oid` has INSTEAD OF row triggers for every event being written
    /// (`view_events`).
    fn instead_triggers_for(&self, oid: u32) -> bool {
        use crate::catalog::trigger_type as tt;
        let events = self.view_events;
        events != 0
            && [tt::INSERT, tt::UPDATE, tt::DELETE]
                .into_iter()
                .filter(|e| events & e != 0)
                .all(|e| {
                    self.cat.triggers.values().any(|x| {
                        x.table == oid
                            && x.tgtype & tt::INSTEAD != 0
                            && x.tgtype & tt::ROW != 0
                            && x.tgtype & e != 0
                    })
                })
    }

    /// Whose rights a view's query has: its owner's, or with security_invoker its invoker's.
    pub(crate) fn view_role(&self, v: &ViewDef) -> Option<u32> {
        if v.option("security_invoker") { self.definer } else { Some(v.owner) }
    }

    /// The privileges a write through updatable view `vb` needs under it: each relation
    /// under a view needs `privs` as that view's owner (its invoker with security_invoker),
    /// outermost first. `cols`: the top view's columns written (as INSERT or UPDATE
    /// columns), noted at each layer.
    pub(crate) fn require_view_layers(
        &mut self,
        vb: &ViewBase,
        privs: u32,
        cols: Option<(&[usize], bool)>,
    ) {
        let saved = self.check_as;
        let mut cur: Vec<usize> = cols.map(|c| c.0.to_vec()).unwrap_or_default();
        for (k, (view, map, _)) in vb.layers.iter().enumerate() {
            self.check_as = self.view_role(view);
            let next = vb.layers.get(k + 1).map_or(vb.base.oid, |l| l.0.oid);
            cur = cur
                .iter()
                .filter_map(|c| map.get(*c).copied().flatten())
                .collect();
            let idx = self.require_rel(next, privs);
            if let Some((_, insert)) = cols {
                self.note_target_cols(idx, &cur, insert);
            }
        }
        self.check_as = saved;
    }

    /// A write through updatable view `vb` that reads the view: each view's owner (its
    /// invoker with security_invoker) needs SELECT on every column of the relation under
    /// it that the view's query mentions (`rewriteTargetView` leaves selectedCols whole).
    pub(crate) fn require_view_reads(&mut self, vb: &ViewBase) {
        let saved = self.check_as;
        for (k, (view, ..)) in vb.layers.iter().enumerate() {
            self.check_as = self.view_role(view);
            let next = vb.layers.get(k + 1).map_or(vb.base.oid, |l| l.0.oid);
            let idx = self.require_rel(next, crate::catalog::acl::SELECT);
            self.perms.rels[idx].select_cols.extend(&vb.reads[k]);
        }
        self.check_as = saved;
    }
}

const SINGLE: &str =
    "Views that do not select from a single table or view are not automatically updatable.";

const UPDATE: i32 = 1 << 2;
const INSERT: i32 = 1 << 3;
const DELETE: i32 = 1 << 4;
const ALL_EVENTS: i32 = UPDATE | INSERT | DELETE;

/// `relation_is_updatable`: the events (1 << CMD_UPDATE | 1 << CMD_INSERT | 1 << CMD_DELETE)
/// relation `oid` supports through its unconditional INSTEAD rules, its INSTEAD OF triggers
/// (`include_triggers`), or as an automatically updatable view (limited to `include_cols`,
/// view column indexes, when given). `outer`: the views being looked through.
fn relation_events(
    b: &mut Binder,
    oid: u32,
    outer: &mut Vec<u32>,
    include_triggers: bool,
    include_cols: Option<&[usize]>,
) -> Result<i32> {
    use crate::catalog::trigger_type as tt;
    if outer.contains(&oid) {
        return Ok(0);
    }
    if b.cat.tables.contains_key(&oid) {
        return Ok(ALL_EVENTS);
    }
    let Some(v) = b.cat.views.get(&oid).cloned() else {
        return Ok(0);
    };
    if v.materialized {
        return Ok(0);
    }
    let mut events = 0;
    for r in b.cat.rules.values().filter(|r| r.table == oid) {
        if r.instead && r.qual.is_none() {
            events |= match r.event {
                '2' => UPDATE,
                '3' => INSERT,
                '4' => DELETE,
                _ => 0,
            };
        }
    }
    if events == ALL_EVENTS {
        return Ok(events);
    }
    if include_triggers {
        for x in b
            .cat
            .triggers
            .values()
            .filter(|x| x.table == oid && x.tgtype & tt::INSTEAD != 0 && x.tgtype & tt::ROW != 0)
        {
            for (bit, ev) in [(UPDATE, tt::UPDATE), (INSERT, tt::INSERT), (DELETE, tt::DELETE)] {
                if x.tgtype & ev != 0 {
                    events |= bit;
                }
            }
        }
        if events == ALL_EVENTS {
            return Ok(events);
        }
    }
    if let Ok(Ok(vb)) = b.view_update_layer(&v, false, false, true) {
        let updatable: Vec<usize> = (0..vb.cols.len())
            .filter(|k| vb.cols[*k].base.is_some())
            .filter(|k| include_cols.is_none_or(|i| i.contains(k)))
            .collect();
        let mut auto = if updatable.is_empty() {
            DELETE
        } else {
            ALL_EVENTS
        };
        if b.cat.views.contains_key(&vb.base.oid) {
            let base_cols: Vec<usize> = updatable.iter().filter_map(|k| vb.cols[*k].base).collect();
            outer.push(oid);
            auto &= crate::stack::guard(|| relation_events(b, vb.base.oid, outer, include_triggers, Some(&base_cols)))?;
            outer.pop();
        }
        events |= auto;
    }
    Ok(events)
}

/// pg_relation_is_updatable's event mask for a view and, per column, pg_column_is_updatable
/// (it supports both UPDATE and DELETE when only that column is looked at).
pub fn view_updatability(
    ctx: &crate::exec::ExecCtx,
    v: &Arc<ViewDef>,
    include_triggers: bool,
) -> Result<(i32, Vec<bool>)> {
    let mut b = Binder::new(ctx, Vec::new());
    // (Only analyzed, never planned: its PL/pgSQL calls don't run, view_query_is_auto_updatable.)
    b.skip_procs = true;
    b.unplanned = true;
    let mask = relation_events(&mut b, v.oid, &mut Vec::new(), include_triggers, None)?;
    let cols = (0..v.columns.len())
        .map(|k| {
            let events = relation_events(&mut b, v.oid, &mut Vec::new(), include_triggers, Some(&[k]))?;
            Ok(events & (UPDATE | DELETE) == UPDATE | DELETE)
        })
        .collect::<Result<_>>()?;
    Ok((mask, cols))
}
