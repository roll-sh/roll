//! What PostgreSQL's plan cache invalidates a prepared statement's plan by, for the
//! statements whose planning ran immutable PL/pgSQL calls (`Procs::calls`). The engine binds a
//! statement again after any catalog change; PostgreSQL replans only when an object its plan
//! depends on changed (plancache.c: PlanCacheRelCallback for the plan's relations, whose
//! relcache entries ALTER, CREATE / DROP INDEX, ANALYZE, VACUUM, GRANT and TRUNCATE reset;
//! PlanCacheObjectCallback for its functions; PlanCacheSysCallback, every plan, for schemas and
//! operators). When none did, the binding takes the values the earlier planning got
//! (`Binder::proc_memo`), so the calls (their NOTICEs) don't run again.

use crate::catalog::{Catalog, ColStats, Function, Index, Operator, Policy, RelStats, Schema, Sequence, Table, Trigger, ViewDef};
use crate::catalog::acl::ObjAcl;
use crate::catalog::planepoch::Named;
use crate::sql::binder::BoundQuery;
use std::collections::BTreeMap;
use std::sync::Arc;

/// The state of one relation the plan reads, as its relcache entry would see it.
struct Rel {
    table: Option<Arc<Table>>,
    view: Option<Arc<ViewDef>>,
    index: Option<Arc<Index>>,
    seq: Option<Arc<Sequence>>,
    stats: Option<RelStats>,
    filenode: Option<u32>,
    cols: Option<std::sync::Arc<Vec<ColStats>>>,
    acl: Vec<ObjAcl>,
    policies: Vec<Arc<Policy>>,
    triggers: Vec<Arc<Trigger>>,
}

fn same<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

fn same_all<T>(a: &[Arc<T>], b: &[Arc<T>]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(a, b))
}

impl Rel {
    fn of(cat: &Catalog, oid: u32) -> Rel {
        Rel {
            table: cat.tables.get(&oid).cloned(),
            view: cat.views.get(&oid).cloned(),
            index: cat.indexes.get(&oid).cloned(),
            seq: cat.sequences.get(&oid).cloned(),
            stats: cat.relstats.get(&oid).copied(),
            filenode: cat.filenodes.get(&oid).copied(),
            cols: cat.colstats.get(&oid).cloned(),
            acl: cat.acls.iter().filter(|a| a.oid == oid).cloned().collect(),
            policies: cat.policies.values().filter(|p| p.table == oid).cloned().collect(),
            triggers: cat.triggers.values().filter(|t| t.table == oid).cloned().collect(),
        }
    }

    fn same(&self, o: &Rel) -> bool {
        same(&self.table, &o.table)
            && same(&self.view, &o.view)
            && same(&self.index, &o.index)
            && same(&self.seq, &o.seq)
            && self.stats == o.stats
            && self.filenode == o.filenode
            && self.cols == o.cols
            && self.acl == o.acl
            && same_all(&self.policies, &o.policies)
            && same_all(&self.triggers, &o.triggers)
    }
}

/// A plan's invalidation items at one catalog version.
pub(super) struct Deps {
    rels: Vec<(u32, Rel)>,
    funcs: Vec<(u32, Option<Arc<Function>>)>,
    schemas: BTreeMap<u32, Schema>,
    operators: Vec<Arc<Operator>>,
}

impl Deps {
    /// `b`'s, in catalog `cat`: the relations it locks (its range table's, the views'
    /// included, and the indexes it scans), the functions it calls or planning ran.
    pub(super) fn of(cat: &Catalog, b: &BoundQuery) -> Deps {
        let mut rels: Vec<u32> = b.perms.locks.iter().map(|(o, _)| *o).chain(b.perms.rels.iter().map(|r| r.oid)).collect();
        rels.sort_unstable();
        rels.dedup();
        let mut funcs: Vec<u32> = b.perms.funcs.clone();
        funcs.extend(b.procs.calls.iter().flat_map(|c| c.calls.iter().map(|(f, ..)| *f)));
        funcs.sort_unstable();
        funcs.dedup();
        Deps {
            rels: rels.into_iter().map(|o| (o, Rel::of(cat, o))).collect(),
            funcs: funcs.into_iter().map(|f| (f, cat.functions.get(&f).cloned())).collect(),
            schemas: cat.schemas.clone(),
            operators: cat.operators.values().cloned().collect(),
        }
    }

    /// Whether a plan with these items is still valid in catalog `cat`.
    pub(super) fn hold(&self, cat: &Catalog) -> bool {
        self.schemas == cat.schemas
            && same_all(&self.operators, &cat.operators.values().cloned().collect::<Vec<_>>())
            && self.funcs.iter().all(|(f, d)| same(d, &cat.functions.get(f).cloned()))
            && self.rels.iter().all(|(o, r)| r.same(&Rel::of(cat, *o)))
    }
}

/// What of the catalog a kept plan rests on, for its next execution after others' DDL: the epoch it
/// was made in (`Catalog::plan_epoch`), the schemas its names were looked up in, and the relations it
/// reads, as they were.
pub(super) struct Reads {
    epoch: u64,
    path: Vec<u32>,
    rels: Vec<Read>,
}

/// A relation a plan reads, with its indexes: what planning takes from the catalog of them.
#[derive(PartialEq)]
struct Read {
    oid: u32,
    kind: Entry,
    indexes: Vec<ByPtr<Index>>,
    /// Of the relation, then of its indexes.
    stats: Vec<(Option<RelStats>, Option<u32>, Option<ByPtr<Vec<ColStats>>>)>,
}

/// A relation's entry in the catalog, which every change of it replaces.
#[derive(PartialEq)]
enum Entry {
    Table(ByPtr<Table>),
    View(ByPtr<ViewDef>),
    Index(ByPtr<Index>),
    Sequence(ByPtr<Sequence>),
    None,
}

/// An `Arc`, equal only to itself. (Held, so no other takes its place.)
struct ByPtr<T>(Arc<T>);

impl<T> PartialEq for ByPtr<T> {
    fn eq(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
}

impl Read {
    fn of(cat: &Catalog, oid: u32) -> Read {
        let kind = if let Some(t) = cat.tables.get(&oid) {
            Entry::Table(ByPtr(t.clone()))
        } else if let Some(i) = cat.indexes.get(&oid) {
            Entry::Index(ByPtr(i.clone()))
        } else if let Some(v) = cat.views.get(&oid) {
            Entry::View(ByPtr(v.clone()))
        } else if let Some(s) = cat.sequences.get(&oid) {
            Entry::Sequence(ByPtr(s.clone()))
        } else {
            Entry::None
        };
        let own: Vec<u32> = match &kind {
            Entry::Table(t) => t.0.indexes.iter().chain(&t.0.pkey_index).copied().collect(),
            _ => Vec::new(),
        };
        let stats = |o: &u32| (cat.relstats.get(o).copied(), cat.filenodes.get(o).copied(), cat.colstats.get(o).cloned().map(ByPtr));
        Read {
            oid,
            kind,
            indexes: own.iter().filter_map(|i| cat.indexes.get(i).cloned().map(ByPtr)).collect(),
            stats: std::iter::once(&oid).chain(&own).map(stats).collect(),
        }
    }
}

impl Reads {
    /// `b`'s, bound over `cat` with `path`, naming `named` besides. None: it is bound again after any DDL.
    pub(super) fn of(cat: &Catalog, path: &[String], b: &BoundQuery, named: Named) -> Option<Reads> {
        if named.row_types || cat.view.is_some() {
            return None;
        }
        let mut rels: Vec<u32> = (b.perms.locks.iter().map(|l| l.0)).chain(b.perms.rels.iter().map(|r| r.oid)).chain(named.rels).collect();
        rels.retain(|o| *o >= crate::catalog::FIRST_USER_OID);
        rels.sort_unstable();
        rels.dedup();
        Some(Reads { epoch: cat.plan_epoch, path: cat.effective_path(path), rels: rels.into_iter().map(|o| Read::of(cat, o)).collect() })
    }

    /// Whether the plan is what binding the statement again over `cat`, with `path`, would make (but
    /// for what the sizes of its relations have become, which make no plan stale).
    pub(super) fn hold(&self, cat: &Catalog, path: &[String]) -> bool {
        self.epoch == cat.plan_epoch && cat.view.is_none() && self.path == cat.effective_path(path) && self.rels.iter().all(|r| *r == Read::of(cat, r.oid))
    }
}
