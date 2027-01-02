//! Changes of a catalog that a plan made over the one before may pass over (plancache.c replans what
//! its invalidations name: a relation of the plan, or anything of a kind every plan may rest on).
//!
//! Two catalogs of one `plan_epoch` differ, by whatever steps, in nothing but relations that stand
//! alone, their statistics and comments, and none of them took a name something else has: a statement
//! binds alike over both, unless it reads one of those relations. Which a kept plan checks for itself
//! (`session::plandeps::Reads`). Everything else, whatever it is, begins a new epoch.

use super::{Catalog, Table, persist};
use crate::types::DataType;
use std::cell::RefCell;

thread_local! {
    /// What the statement being bound names besides the relations it locks.
    static NAMED: RefCell<Option<Named>> = const { RefCell::new(None) };
}

/// See `naming`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Named {
    /// The relations of its regclass constants (fix_expr_common: a plan depends on them).
    pub rels: Vec<u32>,
    /// It names the row type of a table or view, which goes with that.
    pub row_types: bool,
    /// It has the body of an SQL function in it, wherever the call stands (a default, a trigger's WHEN, an
    /// operator, a cast, an aggregate, a policy): a plan of its own, by the catalog it was bound over.
    pub sql_bodies: bool,
    /// A regclass constant of it names nothing yet: it is looked up when it runs, and is a constant once there is one.
    pub absent: bool,
}

/// `f`, which binds a statement, and what else than the relations it locks it names.
pub fn naming<R>(f: impl FnOnce() -> R) -> (R, Named) {
    let _g = crate::scoped::set_ref(&NAMED, Some(Named::default()), "planepoch::NAMED");
    let r = f();
    (r, NAMED.take().unwrap_or_default())
}

/// What was bound before with the names `n` is part of what is bound now.
pub fn note_all(n: &Named) {
    let Named { rels, row_types, sql_bodies, absent } = n;
    NAMED.with_borrow_mut(|to| {
        if let Some(to) = to {
            to.rels.extend(rels);
            to.row_types |= row_types;
            to.sql_bodies |= sql_bodies;
            to.absent |= absent;
        }
    });
}

/// Relation `oid` is a regclass constant.
pub fn note(oid: u32) {
    if oid >= super::FIRST_USER_OID {
        NAMED.with_borrow_mut(|n| n.iter_mut().for_each(|n| n.rels.push(oid)));
    }
}

/// A name looked up as a relation's is none.
pub fn note_absent() {
    NAMED.with_borrow_mut(|n| n.iter_mut().for_each(|n| n.absent = true));
}

/// The body of an SQL function was bound.
pub fn note_sql_body() {
    NAMED.with_borrow_mut(|n| n.iter_mut().for_each(|n| n.sql_bodies = true));
}

/// Type `ty` was found by its name.
pub fn note_type(cat: &Catalog, ty: &DataType) {
    match ty {
        DataType::Array(e) => note_type(cat, e),
        DataType::Row(r) if r.oid >= super::FIRST_USER_OID && !cat.composites.contains_key(&r.oid) => {
            NAMED.with_borrow_mut(|n| n.iter_mut().for_each(|n| n.row_types = true));
        }
        _ => {}
    }
}

/// The header fields no plan is made by.
const HEADER: &[&str] = &["version", "next_oid", "comment_tick", "class_comments", "class_tick"];

/// More changes than this aren't looked through.
const MOST: usize = 256;

impl Catalog {
    /// `bump`, of a catalog that was `prev`.
    pub fn bump_from(&mut self, prev: &Catalog) {
        let same = passed_over(prev, self);
        self.bump();
        if same {
            self.plan_epoch = prev.plan_epoch;
        }
    }

    /// A table without another that a plan reading either would have to know of: no parent, child,
    /// partition or foreign key, on either side.
    fn stands_alone(&self, t: &Table) -> bool {
        t.partkey.is_none()
            && t.partbound.is_none()
            && t.inherits.is_empty()
            && !t.detach_pending
            && !t.rls
            && t.of_type == 0
            && self.children(t.oid).is_empty()
            && self.tables.ix().fk_refs.get(&t.oid).is_none()
            && !t.constraints.iter().any(|c| matches!(c.kind, super::ConstraintKind::ForeignKey { .. }))
    }
}

fn passed_over(a: &Catalog, b: &Catalog) -> bool {
    if a.view.is_some() || b.view.is_some() || a.has_detach_pending() || b.has_detach_pending() {
        return false;
    }
    if !persist::header_changed(a, b).iter().all(|h| HEADER.contains(h)) {
        return false;
    }
    let keys = persist::changed_record_keys(a, b);
    keys.len() <= MOST && keys.iter().all(|&(tag, oid)| record_passed_over(a, b, tag, oid))
}

fn record_passed_over(a: &Catalog, b: &Catalog, tag: u8, oid: u32) -> bool {
    match tag {
        2 => {
            let (was, now) = (a.tables.get(&oid), b.tables.get(&oid));
            if !was.is_none_or(|t| a.stands_alone(t)) || !now.is_none_or(|t| b.stands_alone(t)) {
                return false;
            }
            // (Its row type may be a column's, a function's or a variable's.)
            let (Some(w), Some(n)) = (was, now) else {
                return was.into_iter().chain(now).all(|t| nobody_else_is(a, b, oid, t.schema, &t.name));
            };
            let row = |t: &Table| t.columns.iter().map(|c| (c.name.clone(), c.ty.clone(), c.ty.typmod(), c.domain, c.dropped)).collect::<Vec<_>>();
            w.name == n.name && w.schema == n.schema && w.owner == n.owner && row(w) == row(n)
        }
        // (An index of a table in both: that table's plans look at it.)
        3 => one_name(a, b, oid, |c| c.indexes.get(&oid).map(|i| (c.index_table(i.table).map_or(0, |t| t.schema), i.name.clone()))),
        4 => a.views.get(&oid).is_none() != b.views.get(&oid).is_none() && one_name(a, b, oid, |c| c.views.get(&oid).map(|v| (v.schema, v.name.clone()))),
        5 => one_name(a, b, oid, |c| c.sequences.get(&oid).map(|s| (s.schema, s.name.clone()))),
        // relstats, colstats, frozen_xids, filenodes, class_order, comments, min_mxids
        18 | 38 | 44 | 45 | 46 | 50 | 52 => true,
        _ => false,
    }
}

/// Relation `oid`, its schema and name in a catalog (`of`): the same in both, or nothing else has it.
fn one_name(a: &Catalog, b: &Catalog, oid: u32, of: impl Fn(&Catalog) -> Option<(u32, String)>) -> bool {
    let (was, now) = (of(a), of(b));
    was == now || was.into_iter().chain(now).all(|(s, n)| nobody_else_is(a, b, oid, s, &n))
}

/// Whether no relation or type but relation `oid` of `schema` goes by `name` in either catalog, in any
/// schema: a statement's name that meant something else can't mean it, nor the other way round. (Each
/// session has temporary tables of its own: their names say nothing in another's.)
fn nobody_else_is(a: &Catalog, b: &Catalog, oid: u32, schema: u32, name: &str) -> bool {
    // (With the array types' names, "_" before the type's.)
    let array = format!("_{name}");
    let names = [Some(name), Some(array.as_str()), name.strip_prefix('_')];
    if name.starts_with("pg_") || names.iter().flatten().any(|n| DataType::from_name(n).is_some()) {
        return false;
    }
    let temp = |c: &Catalog, s: u32| c.schemas.get(&s).is_some_and(|s| s.name.starts_with("pg_temp_"));
    [a, b].into_iter().all(|c| {
        let types = c.enums.len() + c.composites.len() + c.ranges.len() + c.domains.len() + c.base_types.len();
        let mine = temp(a, schema) || temp(b, schema);
        c.schemas.len() <= MOST
            && types <= 4 * MOST
            && c.schemas.keys().all(|s| {
                (mine && *s != schema && temp(c, *s)) || names.iter().flatten().all(|n| c.relation_entry(*s, n).is_none_or(|e| e.1 == oid))
            })
            && !c.type_entries().any(|(.., t)| names.contains(&Some(t)))
            && !c.array_names.values().any(|t| names.contains(&Some(t.as_str())))
    })
}
