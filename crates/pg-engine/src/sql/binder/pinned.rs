//! What the dates, times and intervals written in a kept statement said when it was analysed.
//!
//! PostgreSQL reads a literal as it analyses its statement (coerce_type), and a kept statement (a prepared one, a
//! PL/pgSQL expression, a SQL function's) keeps its analysed tree: `'03/04/2020'::date` goes on being the day it was
//! under the DateStyle of then. The engine binds a kept statement from its text again, for a custom plan and after any
//! session's DDL. So what such a literal said is kept beside the statement, and asked first (`Binder::read_literal`).
//!
//! As a CachedPlanSource's tree it goes when the search path is another one, a relation of the statement is changed in
//! any way, with another role or row_security where one has row security, or with DISCARD PLANS
//! (`SessionState::plans_epoch`): the next analysis reads anew.

use crate::catalog::names::SearchPath;
use crate::catalog::{Catalog, Table, ViewDef};
use crate::exec::ExecCtx;
use crate::types::{DataType, Value};
use parking_lot::Mutex;
use std::sync::Arc;

#[derive(Default)]
pub struct Pinned(Mutex<Option<Read>>);

#[derive(Clone)]
struct Read {
    literals: Vec<Literal>,
    path: SearchPath,
    /// The schemas on it there were, by their oids: what another role's path is compared by.
    schemas: Vec<u32>,
    epoch: u64,
    /// The role and row_security it was analysed under; it holds for others only where no relation of the statement has
    /// row security (`dependsOnRLS`).
    who: (u32, bool),
    secured: bool,
    /// The catalog's entries of the statement's relations, once it was bound; and the version they were last looked at in.
    rels: Option<Vec<Rel>>,
    seen: u64,
}

#[derive(Clone, PartialEq)]
struct Literal {
    ty: DataType,
    explicit: bool,
    text: String,
    value: Value,
    /// An enum's: its label's oid (enum_in's constant), whatever the label is called by now.
    label: Option<u32>,
}

#[derive(Clone)]
enum Rel {
    Table(u32, Arc<Table>),
    View(u32, Arc<ViewDef>),
    Other,
}

impl Rel {
    fn of(cat: &Catalog, oid: u32) -> Rel {
        match (cat.tables.get(&oid), cat.views.get(&oid)) {
            (Some(t), _) => Rel::Table(oid, t.clone()),
            (_, Some(v)) => Rel::View(oid, v.clone()),
            _ => Rel::Other,
        }
    }

    fn stands(&self, cat: &Catalog) -> bool {
        match self {
            Rel::Table(oid, t) => cat.tables.get(oid).is_some_and(|n| Arc::ptr_eq(n, t)),
            Rel::View(oid, v) => cat.views.get(oid).is_some_and(|n| Arc::ptr_eq(n, v)),
            Rel::Other => true,
        }
    }
}

fn schemas(cat: &Catalog, path: &SearchPath) -> Vec<u32> {
    path.iter().filter_map(|s| cat.schema_unchecked(s).map(|s| s.oid)).collect()
}

fn who(ctx: &ExecCtx) -> (u32, bool) {
    (ctx.with_catalog(|c| ctx.sess.current_role(c)), ctx.sess.settings.borrow().hot().row_security)
}

impl Pinned {
    /// Whether a literal of the type says something else under another setting or at another time, or is an enum's label,
    /// which may be renamed. (Not one with a label beside a date in it, which is read anew.)
    pub(crate) fn matter_in(t: &DataType) -> bool {
        use DataType as T;
        fn has(t: &DataType, what: &dyn Fn(&DataType) -> bool) -> bool {
            what(t)
                || match t {
                    T::Array(e) => has(e, what),
                    T::Range(r) | T::Multirange(r) => has(&r.subtype, what),
                    T::Row(r) => r.fields.iter().any(|(_, t)| has(t, what)),
                    T::Base(b) => b.repr.as_ref().is_some_and(|r| has(r, what)),
                    _ => false,
                }
        }
        has(t, &|t| matches!(t, T::Date | T::Time(_) | T::Timetz(_) | T::Timestamp(_) | T::Timestamptz(_) | T::Interval(_)))
            && !has(t, &|t| matches!(t, T::Enum(..)))
            || matches!(t, T::Enum(..))
    }

    /// Before the statement is bound in `ctx`: what no longer holds is forgotten.
    pub(crate) fn settle(&self, ctx: &ExecCtx) {
        let mut read = self.0.lock();
        let Some(r) = &mut *read else { return };
        let path = ctx.with_catalog(|c| r.path == ctx.search_path && r.seen == c.version || r.schemas == schemas(c, &ctx.search_path));
        let holds = path
            && r.epoch == ctx.sess.plans_epoch.get()
            && (!r.secured || r.who == who(ctx))
            // (None: its analysis failed.)
            && r.rels.as_ref().is_some_and(|rels| {
                ctx.with_catalog(|c| {
                    let stand = r.seen == c.version || rels.iter().all(|x| x.stands(c));
                    r.seen = c.version;
                    stand
                })
            });
        if !holds {
            *read = None;
        }
    }

    pub(crate) fn value(&self, cat: &Catalog, ty: &DataType, text: &str, explicit: bool) -> Option<Value> {
        let read = self.0.lock();
        let mut literals = read.as_ref()?.literals.iter().filter(|l| l.text == text);
        if let DataType::Enum(oid, ..) = ty {
            let label = literals.find(|l| l.ty.oid() == *oid)?.label?;
            let e = cat.enums.get(oid)?;
            return (0..e.labels.len()).find(|i| e.label_oid(*i) == label).map(|i| Value::text(e.labels[i].as_str()));
        }
        let l = literals.find(|l| l.explicit == explicit && l.ty == *ty && l.ty.typmod() == ty.typmod())?;
        Some(l.value.clone())
    }

    pub(crate) fn note(&self, ctx: &ExecCtx, cat: &Catalog, ty: &DataType, text: &str, explicit: bool, value: &Value) {
        let label = match (ty, value) {
            (DataType::Enum(oid, ..), Value::Text(v)) => {
                cat.enums.get(oid).and_then(|e| Some(e.label_oid(e.labels.iter().position(|l| **l == **v)?)))
            }
            _ => None,
        };
        let mut read = self.0.lock();
        let r = read.get_or_insert_with(|| Read {
            literals: Vec::new(),
            path: ctx.search_path.clone(),
            schemas: ctx.with_catalog(|c| schemas(c, &ctx.search_path)),
            epoch: ctx.sess.plans_epoch.get(),
            who: who(ctx),
            secured: false,
            rels: None,
            seen: 0,
        });
        r.literals.push(Literal { ty: ty.clone(), explicit, text: text.to_string(), value: value.clone(), label });
    }

    /// The statement was bound over `cat`, with what `perms` has of relations: its literals stand from now on.
    pub(crate) fn analysed(&self, cat: &Catalog, perms: &super::perms::Perms) {
        if let Some(r) = &mut *self.0.lock()
            && r.rels.is_none()
        {
            r.rels = Some(perms.rels.iter().map(|p| Rel::of(cat, p.oid)).collect());
            r.seen = cat.version;
            r.secured = perms.rels.iter().any(|p| cat.tables.get(&p.oid).is_some_and(|t| t.rls));
        }
    }

    /// The same for another statement of the text: what becomes of either is its own.
    pub(crate) fn apart(self: &Arc<Self>) -> Arc<Pinned> {
        let read = self.0.lock().clone();
        if read.is_none() { self.clone() } else { Arc::new(Pinned(Mutex::new(read))) }
    }

    /// Whether the literals of a statement of the same text said the same there.
    pub(crate) fn says_as(&self, other: &Pinned) -> bool {
        if std::ptr::eq(self, other) {
            return true;
        }
        let (a, b) = (self.0.lock(), other.0.lock());
        fn of(r: &Option<Read>) -> &[Literal] {
            r.as_ref().map_or(&[], |r| &r.literals)
        }
        of(&a) == of(&b)
    }

    pub(crate) fn any(&self) -> bool {
        self.0.lock().is_some()
    }

    /// For the key of a plan that sessions share: what its literals say.
    pub(crate) fn key(&self) -> String {
        use std::fmt::Write;
        let mut k = String::new();
        if let Some(r) = &*self.0.lock() {
            for l in &r.literals {
                let _ = write!(k, "{:?}{:?}{:?};", l.ty, l.text, l.value);
            }
        }
        k
    }
}
