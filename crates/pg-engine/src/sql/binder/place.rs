//! Where a definition's expression stands: what its names reach, and what its value becomes.
//!
//! PostgreSQL stores each as a tree that was analyzed once (cookDefault, cookConstraint,
//! transformIndexStmt, domainAddCheckConstraint, CreateTriggerFiringOn, ...). Here one is a text and a
//! table of what its names mean (`catalog::Def`), and `bind_def_at` is the only way to bind it.

use super::{Binder, Clause, Level, Scope, ast, derived_rel, table_rel};
use crate::catalog::{Def, Table};
use crate::error::Result;
use crate::sql::expr::Expr;
use crate::sql::plan::OutCol;
use crate::types::DataType;
use pg_query::protobuf::Node;
use std::sync::Arc;

#[derive(Clone, Copy)]
pub enum Place<'t> {
    /// A table's CHECK.
    Check(&'t Arc<Table>),
    /// An index's predicate, a publication's row filter.
    Predicate(&'t Arc<Table>),
    /// A key of an index or a partition key, an expression with statistics.
    Key(&'t Arc<Table>),
    /// A partition key that rows and conditions are compared with: its constant calls are computed, as the ones they are compared with
    /// are (RelationBuildPartitionKey's eval_const_expressions).
    PartKey(&'t Arc<Table>),
    Policy(&'t Arc<Table>),
    /// A generated column's expression: the table, the column's type and name.
    Generated(&'t Arc<Table>, &'t DataType, &'t str),
    /// The same of a virtual one, read from rows that have their system columns there: `tableoid` is the row's own.
    Virtual(&'t Arc<Table>, &'t DataType, &'t str, usize),
    /// A default of a column, domain or parameter: over nothing, assigned to this type and name.
    Default(&'t DataType, &'t str),
    /// A CHECK of a domain over this type, and the domain that is itself over (`Domain::over`): VALUE is of that one's type.
    Domain(&'t DataType, Option<u32>),
    /// A trigger's WHEN, over OLD and NEW.
    When(&'t Arc<Table>),
    /// An exclusion constraint's operator, `a = b` over two values of its key's type.
    Exclude(&'t DataType),
}

impl<'t> Place<'t> {
    /// Column `i` of `t`'s default or generation expression.
    pub fn column(t: &'t Arc<Table>, i: usize) -> Place<'t> {
        let c = &t.columns[i];
        if c.generated.is_some() { Place::Generated(t, &c.ty, &c.name) } else { Place::Default(&c.ty, &c.name) }
    }

    /// Input parameter `i` of `f`'s default.
    pub fn arg(f: &'t crate::catalog::Function, i: usize) -> Place<'t> {
        let (name, ty) = &f.args[i];
        Place::Default(ty, name.as_deref().unwrap_or_default())
    }

    /// The table whose columns its names reach.
    pub fn table(self) -> Option<&'t Arc<Table>> {
        match self {
            Place::Check(t) | Place::Predicate(t) | Place::Key(t) | Place::PartKey(t) | Place::Policy(t) | Place::Generated(t, ..) | Place::Virtual(t, ..) | Place::When(t) => Some(t),
            Place::Default(..) | Place::Domain(..) | Place::Exclude(_) => None,
        }
    }

    /// Whether every column it names is its table's: written without the table's name then, so that a
    /// copy means the copy's. (A policy has subqueries, and no copies.)
    pub fn own_columns_only(self) -> bool {
        matches!(self, Place::Check(_) | Place::Predicate(_) | Place::Key(_) | Place::PartKey(_) | Place::Generated(..) | Place::Virtual(..))
    }

    pub fn clause(self) -> Clause {
        match self {
            Place::Check(_) | Place::Domain(..) => Clause::Check,
            Place::Predicate(_) => Clause::IndexPredicate,
            Place::Key(_) => Clause::IndexExpr,
            Place::PartKey(_) => Clause::PartitionKey,
            Place::Policy(_) => Clause::Policy,
            Place::Generated(..) | Place::Virtual(..) => Clause::Generated,
            Place::Default(..) => Clause::Default,
            Place::When(_) | Place::Exclude(_) => Clause::Where,
        }
    }
}

/// Writes out the columns of `t` where `n`, an expression over it, has them in a ROW as `t.*` or `(t).*`: they are fixed when it is
/// made (transformExpressionList), and a copy is of a table with another name. Whether there were any.
pub fn write_out_stars(t: &Table, n: &mut Node) -> bool {
    use pg_query::NodeEnum as N;
    use pg_query::protobuf as pb;
    let is_star = |x: Option<&Node>| matches!(x.and_then(|x| x.node.as_ref()), Some(N::AStar(_)));
    let names_it = |c: &pb::ColumnRef, bare: bool| {
        let star = is_star(c.fields.last());
        let quals = ast::names(&c.fields[..c.fields.len() - usize::from(star)]);
        // (`(a)` is a column first, and `(a.b)` always one, of table a.)
        let row = star || quals.len() == 1 && t.column_index(&quals[0]).is_none();
        row && quals.last().map_or(!bare, |q| *q == t.name)
    };
    let mut any = false;
    crate::sql::nodewalk::node(n, &mut |n| {
        let Some(N::RowExpr(r)) = n.node.as_mut() else { return };
        let stands_for = |a: &Node| match a.node.as_ref() {
            Some(N::ColumnRef(c)) => is_star(c.fields.last()) && names_it(c, false),
            Some(N::AIndirection(i)) => {
                i.indirection.len() == 1 && is_star(i.indirection.first()) && matches!(i.arg.as_deref().and_then(|a| a.node.as_ref()), Some(N::ColumnRef(c)) if names_it(c, true))
            }
            _ => false,
        };
        if !r.args.iter().any(stands_for) {
            return;
        }
        any = true;
        for a in std::mem::take(&mut r.args) {
            if !stands_for(&a) {
                r.args.push(a);
                continue;
            }
            r.args.extend(t.live_columns().map(|(_, c)| {
                let name = ast::mk(N::String(pb::String { sval: c.name.clone() }));
                ast::mk(N::ColumnRef(pb::ColumnRef { fields: vec![name], location: -1 }))
            }));
        }
    });
    any
}

/// The text of the operator `names` as a definition at `Place::Exclude`.
pub fn exclusion_text(names: &[String]) -> String {
    match names {
        [schema, op] => format!("a OPERATOR({}.{op}) b", crate::catalog::quote_ident(schema)),
        _ => format!("a {} b", names.last().map_or("=", String::as_str)),
    }
}

impl Binder<'_, '_> {
    /// Bind the stored definition `d`: its names mean what they meant when it was made.
    pub(crate) fn bind_def_at(&mut self, place: Place, d: &Def) -> Result<Expr> {
        match self.stand_in(place) {
            Some(e) => Ok(e),
            None => self.bind_own_def_at(place, d),
        }
    }

    /// `bind_def_at` of the definition that is asked about itself: under `following` only the others are stood in for.
    pub(crate) fn bind_own_def_at(&mut self, place: Place, d: &Def) -> Result<Expr> {
        let (node, mode) = d.look_expr()?.apart();
        super::decisions::beside_the_search(self, d, |b| b.bind_at(place, &node).map(|_| ()));
        // (Within a statement its plan says which constants that fail are looked at. Alone, this one: not those of a function's
        // body that is planned when it is called, if it is, `k > 0 OR f(k) > 0`.)
        let alone = self.fold_err.is_none() && !self.unplanned && !self.deparse;
        if alone {
            self.fold_err = Some(Vec::new());
        }
        let bound = self.with_mode(mode, |b| b.bind_at(place, &node)).0;
        if !alone {
            return bound;
        }
        let failed = self.fold_err.take().unwrap_or_default();
        let e = bound?;
        // (`defer_fold`: who uses it looks, `check_folds`.)
        if failed.is_empty() || self.defer_fold && super::check_folds(&e, self.ctx).is_err() {
            return Ok(e);
        }
        super::fold::error_in(&e, &failed, self.ctx).map_or(Ok(e), Err)
    }

    /// The collation the stored key expression `d` of `t` derives, not one written for the key itself.
    pub(crate) fn def_key_collation(&mut self, t: &Arc<Table>, d: &Def) -> Result<super::KeyCollation> {
        let (node, mode) = d.look_expr()?.apart();
        let mut rel = table_rel(t, &t.name, Some(self.cat.schema_name(t.schema).to_string()));
        let bound = self.with_mode(mode, |b| {
            b.own_columns(t, &mut rel)?;
            b.bind_key_over(rel, &node, Clause::IndexExpr)
        });
        bound.0.map(|k| k.1)
    }

    /// `bind_def_at` of a generated column of `t` for a statement that only goes by it: None when it can't be bound, which
    /// is an error of the statements that compute it. But never for a fault of this build's: the value would be wrong in silence.
    pub(crate) fn bind_generated_of(&mut self, t: &Arc<Table>, c: &crate::catalog::Column, d: &Def) -> Result<Option<Expr>> {
        match self.bind_def_at(Place::Generated(t, &c.ty, &c.name), d) {
            Err(e) if e.code == crate::error::code::INTERNAL_ERROR => Err(e),
            r => Ok(r.ok()),
        }
    }

    /// What another stored definition is while one is followed through a rename: that asks for its own names only,
    /// and the other may not have been followed yet (a table's CHECK, read for the view over it).
    fn stand_in(&self, place: Place) -> Option<Expr> {
        use crate::types::{DataType, Value};
        self.following.then(|| {
            let ty = match place {
                Place::Generated(_, ty, _) | Place::Virtual(_, ty, ..) | Place::Default(ty, _) => ty.clone(),
                Place::Key(_) | Place::PartKey(_) => DataType::Text,
                Place::Check(_) | Place::Predicate(_) | Place::Policy(_) | Place::Domain(..) | Place::When(_) | Place::Exclude(_) => DataType::Bool,
            };
            Expr::Const(Value::Null, ty)
        })
    }

    /// Bind an expression where it stands, its names found by the binder's mode.
    pub(crate) fn bind_at(&mut self, place: Place, n: &Node) -> Result<Expr> {
        match place {
            Place::Check(t) | Place::Predicate(t) => {
                let e = self.bind_here_over(t, n, place.clause())?;
                self.coerce_bool(e, if matches!(place, Place::Check(_)) { "CHECK" } else { "WHERE" })
            }
            Place::Key(t) | Place::PartKey(t) => self.bind_here_over(t, n, place.clause()),
            Place::Policy(t) => self.policy_expr(t, n, Some(t.columns.len()), false),
            Place::Generated(t, ty, name) => {
                let e = self.bind_here_over(t, n, place.clause())?;
                self.coerce_assign(e, ty, name)
            }
            Place::Virtual(t, ty, name, sys) => {
                let e = self.bind_here_over_row(t, n, place.clause(), Some(sys))?;
                self.coerce_assign(e, ty, name)
            }
            Place::Default(ty, name) => {
                let e = self.level_of_its_own(Scope::default(), |b| b.in_clause(place.clause(), |b| b.bind_expr(n)))?;
                self.coerce_default(e, ty, None, name)
            }
            Place::Domain(base, over) => self.bind_domain_check(n, base, over),
            Place::When(t) => self.bind_trigger_when(t, n, false),
            Place::Exclude(ty) => {
                let cols = [OutCol::new("a", ty.clone()), OutCol::new("b", ty.clone())];
                self.level_of_its_own(Scope { rels: vec![derived_rel("", &cols, 0)] }, |b| b.in_clause(place.clause(), |b| b.bind_expr(n)))
            }
        }
    }

    /// `apart`, in a level of its own.
    pub(crate) fn level_of_its_own<T>(&mut self, scope: Scope, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.levels.push(Level::new());
        let r = self.apart(scope, f);
        self.levels.pop();
        r
    }

    /// WHEN condition `e` of a trigger on partitioned table `over`, read from the rows of its partition `t`: each column is
    /// the partition's of that name (a virtual one its expression there), the rows are still `over`'s.
    pub(crate) fn when_on_partition(&mut self, e: Expr, over: &Arc<Table>, t: &Arc<Table>) -> Result<Expr> {
        let mut rel = table_rel(t, "new", None);
        self.virtual_columns(t, &mut rel, None)?;
        let (n, width) = (over.columns.len(), t.columns.len());
        e.transform(&mut |x| {
            let Expr::Col(i, _) = x else { return Ok(x) };
            let c = &over.columns[i % n];
            let at = t.column_index(&c.name).ok_or_else(|| crate::error::internal(format!("partition \"{}\" has no column \"{}\"", t.name, c.name)))?;
            let e = rel.cols[at].expr.clone();
            Ok(if i < n { e } else { e.shift_cols(width as isize) })
        })
    }

    /// A trigger's WHEN condition: OLD's columns at 0.., NEW's after them. To fire it (`firing`), its
    /// virtual generated columns read as their expressions over the row, as ExecInitExpr gets them
    /// expanded (what it depends on is the columns as written).
    pub(crate) fn bind_trigger_when(&mut self, t: &Arc<Table>, n: &Node, firing: bool) -> Result<Expr> {
        let mut rels = Vec::new();
        for (name, at) in [("old", 0), ("new", t.columns.len())] {
            let mut rel = table_rel(t, name, None);
            self.own_columns(t, &mut rel)?;
            if firing {
                self.virtual_columns(t, &mut rel, None)?;
            }
            rels.append(&mut Scope { rels: vec![rel] }.shifted(at).rels);
        }
        // (`OLD.a` in a trigger function's UPDATE isn't ambiguous: a level of its own.)
        self.level_of_its_own(Scope { rels }, |b| {
            let e = b.in_clause(Clause::Where, |b| b.bind_expr(n))?;
            b.coerce_implicit(e, &DataType::Bool)
        })
    }
}
