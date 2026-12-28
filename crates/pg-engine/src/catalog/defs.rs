//! What a command's new definitions refer to: read from their tables (`Decisions`), of whatever kind they are.

use super::{Catalog, ConstraintKind, Def, IndexKey, Table};
use crate::sql::binder::decisions::Decisions;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

type Refs = BTreeSet<(u32, u32)>;

fn of(d: &Def) -> &Decisions {
    &d.uses
}

fn table(t: &Table) -> Vec<&Decisions> {
    let columns = t.columns.iter().filter(|c| !c.dropped).flat_map(|c| c.default.iter().chain(&c.generated));
    let keys = t.partkey.iter().flat_map(|k| &k.cols).filter_map(|k| k.expr.as_ref());
    let constraints = t.constraints.iter().flat_map(|c| match &c.kind {
        ConstraintKind::Check { expr, .. } => std::slice::from_ref(expr),
        ConstraintKind::Exclusion { ops, .. } => &ops[..],
        _ => &[],
    });
    columns.chain(keys).chain(constraints).map(of).collect()
}

/// The user objects (class, oid) the definitions of `now` use that differ from `before`'s and didn't use them there.
/// (A rename rewrites the definitions over what it renames, which refer to what they did.)
pub fn new_references(before: &Catalog, now: &Catalog) -> Refs {
    let mut out = Refs::new();
    let mut add = |was: Vec<&Decisions>, is: Vec<&Decisions>| {
        if !is.is_empty() {
            // (Whose columns it knows: ALTER TYPE changes them under its relation's lock.)
            let all = |d: &[&Decisions]| -> Refs {
                let rows = d.iter().flat_map(|d| d.rows()).filter_map(|ty| Some((super::depend::REL, now.composites.get(&ty)?.relid)));
                d.iter().flat_map(|d| d.objects()).chain(rows).collect()
            };
            let had = all(&was);
            out.extend(all(&is).into_iter().filter(|r| !had.contains(r)));
        }
    };
    fn each<'c, T>(before: &'c BTreeMap<u32, Arc<T>>, now: &'c BTreeMap<u32, Arc<T>>, uses: impl Fn(&'c T) -> Vec<&'c Decisions>, add: &mut dyn FnMut(Vec<&'c Decisions>, Vec<&'c Decisions>)) {
        for (oid, x) in now {
            let was = before.get(oid);
            if !was.is_some_and(|w| Arc::ptr_eq(w, x)) {
                add(was.map(|w| uses(w)).unwrap_or_default(), uses(x));
            }
        }
    }
    for (_, was, is) in before.tables.changes(&now.tables) {
        // (What a temporary table refers to is this session's to lose.)
        if let Some(is) = is.filter(|t| !t.temporary) {
            add(was.map(|t| table(t)).unwrap_or_default(), table(is));
        }
    }
    for (_, was, is) in before.functions.changes(&now.functions) {
        fn all(f: &super::Function) -> Vec<&Decisions> {
            f.defaults.iter().flatten().map(of).chain([&*f.uses]).collect()
        }
        if let Some(is) = is {
            add(was.map(|f| all(f)).unwrap_or_default(), all(is));
        }
    }
    for (_, was, is) in before.views.changes(&now.views) {
        fn all(v: &super::ViewDef) -> Vec<&Decisions> {
            [&v.query].into_iter().chain(v.defaults.iter().flatten()).map(of).collect()
        }
        if let Some(is) = is {
            add(was.map(|v| all(v)).unwrap_or_default(), all(is));
        }
    }
    for (_, was, is) in before.indexes.changes(&now.indexes) {
        fn all(x: &super::Index) -> Vec<&Decisions> {
            let keys = x.columns.iter().filter_map(|c| if let IndexKey::Expr(d) = &c.key { Some(d) } else { None });
            keys.chain(&x.predicate).map(of).collect()
        }
        if let Some(is) = is {
            add(was.map(|x| all(x)).unwrap_or_default(), all(is));
        }
    }
    each(&before.domains, &now.domains, |d| d.default.iter().chain(d.checks.iter().map(|c| &c.1)).map(of).collect(), &mut add);
    each(&before.statistics, &now.statistics, |s| s.exprs.iter().map(of).collect(), &mut add);
    each(&before.policies, &now.policies, |p| p.qual.iter().chain(&p.with_check).map(of).collect(), &mut add);
    each(&before.triggers, &now.triggers, |t| t.when.iter().map(of).collect(), &mut add);
    each(&before.rules, &now.rules, |r| r.qual.iter().chain(&r.actions).map(of).collect(), &mut add);
    each(&before.publications, &now.publications, |p| p.rels.iter().filter_map(|r| r.qual.as_ref()).map(of).collect(), &mut add);
    out
}
