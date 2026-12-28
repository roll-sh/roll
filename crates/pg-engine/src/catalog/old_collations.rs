//! The builds before names format 2 kept a collation by its bare name: a column's, an index key's, a partition key's, a
//! domain's, a composite type's attribute's, a view column's. They took the name for the oldest collation of a user's that
//! has it, whatever its schema, else for the built-in one, and did so again each time: a collation that was renamed, or one
//! made since with the name of another, gave the column a new order, and its indexes kept the one they were built in.
//!
//! `upgrade` keeps what the name means now (`types::collation::identity`). In which order an index was built no name says,
//! so `in_doubt` has every one that can be concerned, and the partitioned tables whose key can: they are built again, or
//! their rows looked at, once (`Catalog::recollated`, `Engine::upgrade_index_keys`).

use super::{Catalog, Column, Doubt, IndexKey, Table, quote_ident};
use crate::types::DataType;
use crate::types::collation::{identity, static_by_name};
use std::collections::BTreeMap;
use std::sync::Arc;

/// What a name meant to the builds before.
struct Meant {
    /// What this build keeps; None: the name is nobody's, and the values compared as those of the default collation do.
    id: Option<String>,
    /// What to tell about it.
    doubt: Option<String>,
}

fn meant(cat: &Catalog, name: &str) -> Meant {
    if name == "default" {
        return Meant { id: Some(name.into()), doubt: None };
    }
    let shown = |d: &crate::types::collation::CollationDef| format!("{}.{}", quote_ident(cat.schema_name(d.namespace)), quote_ident(&d.name));
    let made: Vec<_> = cat.collations.values().filter(|d| d.name == name).collect();
    let builtin = static_by_name(name);
    match (made.first(), builtin) {
        (Some(d), _) => {
            let several = made.len() > 1 || builtin.is_some();
            let doubt = several.then(|| {
                let others = made[1..].iter().map(|d| shown(d)).chain(builtin.map(|_| format!("pg_catalog.{}", quote_ident(name))));
                format!("names a collation {}, which can be {} or {}: it is the first, as that version took it. Give it another with ALTER if that isn't meant", quote_ident(name), shown(d), others.collect::<Vec<_>>().join(", "))
            });
            Meant { id: Some(identity(d)), doubt }
        }
        (None, Some(_)) => Meant { id: Some(name.into()), doubt: None },
        (None, None) => Meant {
            id: None,
            doubt: Some(format!("names a collation {} that is there no more (it was renamed): it is the default one now. Give it the one that is meant with ALTER", quote_ident(name))),
        },
    }
}

struct Upgrade<'s> {
    cat: Catalog,
    said: &'s mut Vec<(String, String)>,
}

/// `cat` with its collations kept by what they are.
pub(super) fn upgrade(cat: Catalog, said: &mut Vec<(String, String)>) -> Catalog {
    let mut u = Upgrade { cat, said };
    u.all();
    u.cat
}

impl Upgrade<'_> {
    /// `of`'s collation; whether it changed.
    fn one(&mut self, c: &mut Option<String>, of: impl FnOnce(&Catalog) -> String) -> bool {
        let Some(name) = c.as_deref() else { return false };
        let m = meant(&self.cat, name);
        if let Some(doubt) = m.doubt {
            let what = of(&self.cat);
            self.said.push((what, doubt));
        }
        let changed = m.id.as_deref() != Some(name);
        *c = m.id;
        changed
    }

    /// An anonymous row's field collations, wherever `ty` holds one.
    fn within(&self, ty: &mut DataType) -> bool {
        match ty {
            DataType::Array(e) => self.within(e),
            DataType::Row(rt) if rt.oid == 0 && (!rt.colls.is_empty() || rt.fields.iter().any(|f| matches!(f.1, DataType::Row(_) | DataType::Array(_)))) => {
                let rt = Arc::make_mut(rt);
                let mut changed = false;
                for c in rt.colls.iter_mut().filter(|c| c.is_some()) {
                    let id = c.as_deref().and_then(|n| meant(&self.cat, n).id);
                    changed |= id.as_deref() != c.as_deref();
                    *c = id.map(Into::into);
                }
                rt.fields.iter_mut().fold(changed, |x, f| self.within(&mut f.1) | x)
            }
            _ => false,
        }
    }

    fn table(&mut self, t: &Table) -> Option<Table> {
        let mut n = t.clone();
        let mut changed = false;
        let named = |cat: &Catalog| format!("{}.{}", quote_ident(cat.schema_name(t.schema)), quote_ident(&t.name));
        for c in &mut n.columns {
            let Column { collation, name, ty, .. } = c;
            changed |= self.one(collation, |cat| format!("column {} of table {}", quote_ident(name), named(cat)));
            changed |= self.within(ty);
        }
        for k in n.partkey.iter_mut().flat_map(|k| &mut k.cols) {
            changed |= self.one(&mut k.collation, |cat| format!("the partition key of table {}", named(cat)));
        }
        changed.then_some(n)
    }

    fn all(&mut self) {
        for d in self.cat.domains.values().filter(|d| d.collation.is_some()).cloned().collect::<Vec<_>>() {
            let mut n = (*d).clone();
            if self.one(&mut n.collation, |cat| format!("domain {}.{}", quote_ident(cat.schema_name(d.schema)), quote_ident(&d.name))) {
                self.cat.domains.insert(n.oid, Arc::new(n));
            }
        }
        for c in self.cat.composites.values().cloned().collect::<Vec<_>>() {
            let mut n = (*c).clone();
            let mut changed = false;
            let of = |cat: &Catalog, field: &str| {
                let name = cat.user_type_name(c.oid).map_or("", |n| n.1);
                format!("attribute {} of type {}.{}", quote_ident(field), quote_ident(cat.schema_name(c.schema)), quote_ident(name))
            };
            for field in c.collations.keys() {
                let mut coll = n.collations.remove(field);
                changed |= self.one(&mut coll, |cat| of(cat, field));
                n.collations.extend(coll.map(|c| (field.clone(), c)));
            }
            for d in &mut n.dropped {
                let id = d.collation.as_deref().and_then(|name| meant(&self.cat, name).id);
                changed |= id != d.collation;
                d.collation = id;
            }
            if changed {
                self.cat.composites.insert(n.oid, Arc::new(n));
            }
        }
        for t in self.cat.tables.values().cloned().collect::<Vec<_>>() {
            if let Some(n) = self.table(&t) {
                self.cat.put_storage(n);
            }
        }
        for ix in self.cat.indexes.values().filter(|ix| ix.columns.iter().any(|c| c.collation.is_some())).cloned().collect::<Vec<_>>() {
            let mut n = (*ix).clone();
            let schema = self.cat.index_table(ix.table).map_or(0, |t| t.schema);
            let mut changed = false;
            for c in &mut n.columns {
                changed |= self.one(&mut c.collation, |cat| format!("index {}.{}", quote_ident(cat.schema_name(schema)), quote_ident(&ix.name)));
            }
            if changed {
                self.cat.put_index(n);
            }
        }
        for v in self.cat.views.values().cloned().collect::<Vec<_>>() {
            let mut n = (*v).clone();
            let mut changed = false;
            // (Said of nobody: the query says which it is, `old_defs`' `view_collations`.)
            for c in n.collations.iter_mut().filter(|c| c.is_some()) {
                let id = c.as_deref().and_then(|name| meant(&self.cat, name).id);
                changed |= id != *c;
                *c = id;
            }
            for (_, ty) in &mut n.columns {
                changed |= self.within(ty);
            }
            if let Some(st) = &v.storage
                && let Some(t) = self.table(st)
            {
                n.storage = Some(Arc::new(t));
                changed = true;
            }
            if changed {
                self.cat.put_view(n);
            }
        }
    }
}

/// The indexes of `cat`, a catalog of a build before, whose entries can be in another order than its collations' names say
/// now, and the partitioned tables whose rows can be in another partition. Each with whether its key itself is under such a
/// collation (else only something its expressions or its predicate do can be).
pub fn in_doubt(cat: &Catalog) -> BTreeMap<u32, Doubt> {
    let grade = |key: bool| if key { Doubt::Own } else { Doubt::Beside };
    let mut out = BTreeMap::new();
    let made = !cat.collations.is_empty();
    // (With collations of users' about, one may have had a built-in's name for a time.)
    let named = |c: Option<&String>| c.is_some_and(|n| n != "default" && (made || static_by_name(n).is_none()));
    fn holds(cat: &Catalog, ty: &DataType, named: &dyn Fn(Option<&String>) -> bool, depth: usize) -> bool {
        if depth > 32 {
            return true;
        }
        match ty {
            DataType::Array(e) => holds(cat, e, named, depth + 1),
            // (A range has a copy of its own collation's definition, and its oid.)
            DataType::Range(r) | DataType::Multirange(r) => holds(cat, &r.subtype, named, depth + 1),
            DataType::Row(rt) => {
                let domain = |oid: &u32| cat.domains.get(oid).is_some_and(|d| named(d.collation.as_ref()));
                rt.oid == 0
                    || cat.composites.get(&rt.oid).is_some_and(|c| c.collations.values().any(|c| named(Some(c))))
                    || cat.composite_domains.get(&rt.oid).is_some_and(|m| m.values().any(domain))
                    || cat.tables.ix().rowtypes.get(&rt.oid).and_then(|r| cat.tables.get(&r.0)).is_some_and(|t| t.columns.iter().any(|c| named(c.collation.as_ref())))
                    || rt.fields.iter().any(|f| holds(cat, &f.1, named, depth + 1))
            }
            _ => false,
        }
    }
    let column = |t: &Table, i: usize| t.columns.get(i).is_some_and(|c| named(c.collation.as_ref()) || holds(cat, &c.ty, &named, 0));
    let any = |t: &Table| made || (0..t.columns.len()).any(|i| column(t, i));
    for ix in cat.indexes.values() {
        let Some(t) = cat.index_table(ix.table) else { continue };
        let key = ix.columns.iter().any(|c| named(c.collation.as_ref()) || matches!(c.key, IndexKey::Column(i) if column(&t, i)));
        let computed = ix.predicate.is_some() || ix.columns.iter().any(|c| matches!(c.key, IndexKey::Expr(_)));
        if key || (computed && any(&t)) {
            out.insert(ix.oid, grade(key));
        }
    }
    for t in cat.tables.values() {
        let Some(k) = &t.partkey else { continue };
        let key = k.cols.iter().any(|k| named(k.collation.as_ref()) || k.col.is_some_and(|i| column(t, i)) || holds(cat, &k.ty, &named, 0));
        if key || (k.cols.iter().any(|k| k.expr.is_some()) && any(t)) {
            out.insert(t.oid, grade(key));
        }
    }
    out
}
