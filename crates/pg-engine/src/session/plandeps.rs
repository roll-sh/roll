//! What PostgreSQL's plan cache invalidates a prepared statement's plan by, for the
//! statements whose planning ran immutable PL/pgSQL calls (`Procs::calls`). The engine binds a
//! statement again after any catalog change; PostgreSQL replans only when an object its plan
//! depends on changed (plancache.c: PlanCacheRelCallback for the plan's relations, whose
//! relcache entries ALTER, CREATE / DROP INDEX, ANALYZE, VACUUM, GRANT and TRUNCATE reset;
//! PlanCacheObjectCallback for its functions; PlanCacheSysCallback, every plan, for schemas and
//! operators). When none did, the binding takes the values the earlier planning got
//! (`Binder::proc_memo`), so the calls (their NOTICEs) don't run again.

use crate::catalog::{Catalog, ColStats, Function, Index, Operator, Policy, RelStats, Schema, Sequence, Table, Trigger, ViewDef};
use crate::catalog::acl::{Acl, ObjAcl, ObjKind};
use crate::catalog::planepoch::Named;
use crate::sql::binder::BoundQuery;
use crate::sql::binder::perms::Perms;
use crate::txn::locks::LockMode;
use std::collections::BTreeMap;
use std::sync::Arc;

/// The state of one relation the plan reads, as its relcache entry would see it. (Not its columns' statistics: ANALYZE resets the entry
/// where it changes the pg_class row.)
struct Rel {
    table: Option<Arc<Table>>,
    view: Option<Arc<ViewDef>>,
    index: Option<Arc<Index>>,
    seq: Option<Arc<Sequence>>,
    stats: Option<RelStats>,
    filenode: Option<u32>,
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
            && self.acl == o.acl
            && same_all(&self.policies, &o.policies)
            && same_all(&self.triggers, &o.triggers)
    }
}

/// A plan's invalidation items at one catalog version.
pub(crate) struct Deps {
    rels: Vec<(u32, Rel)>,
    funcs: Vec<(u32, Option<Arc<Function>>, Option<Acl>)>,
    every: Arc<Every>,
}

/// What every plan goes by.
struct Every {
    schemas: BTreeMap<u32, Schema>,
    operators: Vec<Arc<Operator>>,
}

impl Every {
    fn same(&self, cat: &Catalog) -> bool {
        self.schemas == cat.schemas && self.operators.len() == cat.operators.len() && self.operators.iter().zip(cat.operators.values()).all(|(a, b)| Arc::ptr_eq(a, b))
    }

    /// `cat`'s: the ones asked for last, while they are the same.
    fn of(cat: &Catalog) -> Arc<Every> {
        thread_local!(static LAST: std::cell::RefCell<Option<Arc<Every>>> = const { std::cell::RefCell::new(None) });
        LAST.with_borrow_mut(|l| match l {
            Some(e) if e.same(cat) => e.clone(),
            _ => l.insert(Arc::new(Every { schemas: cat.schemas.clone(), operators: cat.operators.values().cloned().collect() })).clone(),
        })
    }
}

impl Deps {
    /// `b`'s, in catalog `cat`: the relations it locks (its range table's, the views'
    /// included, and the indexes it scans), the functions it calls or planning ran.
    pub(super) fn of(cat: &Catalog, b: &BoundQuery) -> Deps {
        Deps::of_perms(cat, &b.perms, b.procs.calls.iter().flat_map(|c| c.calls.iter().map(|(f, ..)| *f)))
    }

    /// `of` a plan with `perms`; `ran`: the functions planning ran.
    pub(super) fn of_perms(cat: &Catalog, perms: &Perms, ran: impl IntoIterator<Item = u32>) -> Deps {
        Deps::of_perms_and(cat, perms, ran, [])
    }

    /// `of_perms`, and of relations `named` besides.
    pub(super) fn of_perms_and(cat: &Catalog, perms: &Perms, ran: impl IntoIterator<Item = u32>, named: impl IntoIterator<Item = u32>) -> Deps {
        let mut rels: Vec<u32> = perms.locks.iter().map(|(o, _)| *o).chain(perms.rels.iter().map(|r| r.oid)).chain(named).collect();
        rels.sort_unstable();
        rels.dedup();
        let mut funcs: Vec<u32> = perms.funcs.clone();
        funcs.extend(ran);
        funcs.sort_unstable();
        funcs.dedup();
        Deps {
            rels: rels.into_iter().map(|o| (o, Rel::of(cat, o))).collect(),
            funcs: funcs.into_iter().map(|f| (f, cat.functions.get(&f).cloned(), cat.acl(ObjKind::Function, f, 0).cloned())).collect(),
            every: Every::of(cat),
        }
    }

    /// Whether a plan with these items is still valid in catalog `cat`.
    pub(super) fn hold(&self, cat: &Catalog) -> bool {
        self.every.same(cat)
            && self.funcs.iter().all(|(f, d, acl)| same(d, &cat.functions.get(f).cloned()) && acl.as_ref() == cat.acl(ObjKind::Function, *f, 0))
            && self.rels.iter().all(|(o, r)| r.same(&Rel::of(cat, *o)))
    }
}

/// What of the catalog a kept plan rests on, for its next execution after others' DDL: the epoch it
/// was made in (`Catalog::plan_epoch`), and the relations it reads, as they were. (The schemas its names
/// were looked up in are the same ones: any change of a schema begins an epoch.)
pub(super) struct Reads {
    epoch: u64,
    rels: Vec<Read>,
}

/// A relation a plan reads: what planning takes from the catalog of it. (A table's indexes are locked
/// with it, all of them, so each is one too.)
#[derive(PartialEq)]
struct Read {
    oid: u32,
    kind: Entry,
    stats: Option<RelStats>,
    filenode: Option<u32>,
    cols: Option<ByPtr<Vec<ColStats>>>,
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
        let cols = cat.colstats.get(&oid).cloned().map(ByPtr);
        Read { oid, kind, stats: cat.relstats.get(&oid).copied(), filenode: cat.filenodes.get(&oid).copied(), cols }
    }
}

impl Reads {
    /// `b`'s, bound over `cat`, naming `named` besides. None: it is bound again after any DDL.
    pub(super) fn of(cat: &Catalog, b: &BoundQuery, named: Named) -> Option<Reads> {
        if named.row_types || named.sql_bodies || named.absent || cat.view.is_some() {
            return None;
        }
        // (Rows routed to partitions, and an SQL function's own statements, go by the version they were
        // bound over (`PartRouting::over`, their `Perms`): they would be bound again at each execution.)
        let routed = |(o, m): &(u32, LockMode)| *m >= LockMode::RowExclusive && cat.tables.get(o).is_some_and(|t| t.partkey.is_some());
        if b.perms.locks.iter().any(routed) {
            return None;
        }
        let mut rels: Vec<u32> = (b.perms.locks.iter().map(|l| l.0)).chain(b.perms.rels.iter().map(|r| r.oid)).chain(named.rels).collect();
        rels.retain(|o| *o >= crate::catalog::FIRST_USER_OID);
        rels.sort_unstable();
        rels.dedup();
        // (Those it reads: of one only named, a regclass constant's, nothing else is known.)
        debug_assert!(
            (b.perms.locks.iter().filter_map(|l| cat.tables.get(&l.0))).all(|t| t.indexes.iter().chain(&t.pkey_index).all(|i| rels.binary_search(i).is_ok())),
            "a plan whose tables' indexes aren't all locked: {:?}",
            b.perms
        );
        Some(Reads { epoch: cat.plan_epoch, rels: rels.into_iter().map(|o| Read::of(cat, o)).collect() })
    }

    /// Whether the plan is what binding the statement again over `cat` would make (but
    /// for what the sizes of its relations have become, which make no plan stale).
    pub(super) fn hold(&self, cat: &Catalog) -> bool {
        self.epoch == cat.plan_epoch && cat.view.is_none() && self.rels.iter().all(|r| *r == Read::of(cat, r.oid))
    }
}
