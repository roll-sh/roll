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
use crate::txn::locks::LockMode;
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

impl Entry {
    /// Whether a plan bound over it runs over `now`: the same, or but for its columns' defaults. (An INSERT has those from its Bind.)
    fn as_bound(&self, now: &Entry) -> bool {
        let bare = |t: &Table| {
            let mut t = t.clone();
            // (A generation expression has the other's oid: `Column::def_oid`.)
            t.columns.iter_mut().filter(|c| c.generated.is_none()).for_each(|c| (c.default, c.def_oid) = (None, 0));
            format!("{t:?}")
        };
        match (self, now) {
            (Entry::Table(a), Entry::Table(b)) => a == b || a.0.columns.len() == b.0.columns.len() && bare(&a.0) == bare(&b.0),
            (a, b) => a == b,
        }
    }
}

/// Whether portal's plan `b`, bound over `was`, runs as it is over `now`: nothing it reads or writes has changed. (18.6 runs the
/// plan of the Bind whatever happened since, and looks again only for what the executor starts with: a written table's
/// partitions, indexes, triggers and domains. A name that would find something else now is no matter, nor a function replaced or
/// dropped: what was inlined or folded of it stays, and what is called is found then, `ExecCtx::heard_function`; but see
/// `aggregates_run_as_bound`.) `own`: the
/// transaction changed the catalog itself (it holds no lock against that), and this is what the others have.
pub(super) fn runs_as_bound(was: &Catalog, now: &Catalog, b: &BoundQuery, own: Option<&Catalog>) -> bool {
    // Whether those there were are the same now, or as `others` have them. (Of new ones the plan has none.)
    fn all_same<T>(was: &BTreeMap<u32, Arc<T>>, now: &BTreeMap<u32, Arc<T>>, others: Option<&BTreeMap<u32, Arc<T>>>) -> bool {
        let as_is = |i: &u32, a: &Arc<T>| now.get(i).is_some_and(|n| Arc::ptr_eq(a, n));
        let as_theirs = |i: &u32| others.is_some_and(|o| same(&o.get(i).cloned(), &now.get(i).cloned()));
        was.iter().all(|(i, a)| as_is(i, a) || as_theirs(i))
    }
    let p = &b.perms;
    if !p.locks.iter().map(|l| l.0).chain(p.rels.iter().map(|r| r.oid)).all(|o| Read::of(was, o).kind.as_bound(&Read::of(now, o).kind)) {
        return false;
    }
    let written: Vec<u32> = p.locks.iter().filter(|l| l.1 >= LockMode::RowExclusive && now.tables.contains_key(&l.0)).map(|l| l.0).collect();
    if let Some(o) = own
        && !(all_same(&was.composites, &now.composites, Some(&o.composites))
            && all_same(&was.enums, &now.enums, Some(&o.enums))
            && all_same(&was.base_types, &now.base_types, Some(&o.base_types))
            && all_same(&was.domains, &now.domains, Some(&o.domains)))
    {
        return false;
    }
    let triggers = |cat: &Catalog, o: u32| -> Vec<Arc<Trigger>> { cat.triggers.values().filter(|t| t.table == o).cloned().collect() };
    let starts_with = |o: u32| {
        let trigs = triggers(now, o);
        was.inheritors(o) == now.inheritors(o)
            && same_all(&triggers(was, o), &trigs)
            && trigs.iter().all(|t| same(&was.functions.get(&t.function).cloned(), &now.functions.get(&t.function).cloned()))
            && was.referencing_fks(o).iter().map(|(t, c)| (t.oid, c.oid)).eq(now.referencing_fks(o).iter().map(|(t, c)| (t.oid, c.oid)))
    };
    // (Of a column that is an array or a row, any may be in it.)
    let domains = || {
        let columns = || written.iter().filter_map(|o| was.tables.get(o)).flat_map(|t| t.columns.iter().filter(|c| !c.dropped));
        let plain = columns().all(|c| c.ty.elem().is_none() && c.ty.row_oid().is_none());
        let used = columns().filter_map(|c| c.domain).flat_map(|d| std::iter::successors(Some(d), |d| was.domains.get(d).and_then(|d| d.parent)));
        plain && used.into_iter().all(|d| same(&was.domains.get(&d).cloned(), &now.domains.get(&d).cloned())) || all_same(&was.domains, &now.domains, None)
    };
    written.is_empty() || domains() && (!b.procs.rules_call || was.functions.ptr_eq(&now.functions)) && written.iter().all(|o| starts_with(*o))
}

/// Whether what the aggregates of a portal's plan `b` run is over `now` as it was. (It is in our plan, inlined too; 18.6 calls their functions,
/// and looks the aggregate up as the executor starts.) `at_start`: the statement knows of the change by then.
pub(super) fn aggregates_run_as_bound(was: &Catalog, now: &Catalog, b: &BoundQuery, at_start: bool) -> bool {
    let kept = |f: &u32| same(&was.functions.get(f).cloned(), &now.functions.get(f).cloned());
    b.perms.funcs.iter().all(|f| was.functions.get(f).and_then(|a| a.agg.as_deref()).is_none_or(|a| (!at_start || kept(f)) && a.functions().iter().all(kept)))
}

/// As what a function that has been replaced since a portal's Bind runs: with the rights and settings it has now, or as the caller. 18.6
/// decides that for each call as the executor is set up: at the Bind, or at the Execute of what writes. By then it may have heard of
/// other sessions' changes or not, as its caches and the locks it holds have it: here it has what it knew before.
#[derive(Clone, Default)]
pub struct Started {
    /// The Bind's catalog.
    bound: Option<Arc<Catalog>>,
    /// The one the transaction knew as the statement began to run, if that is newer.
    began: Option<Arc<Catalog>>,
    writes: bool,
}

impl Started {
    /// The start of a statement bound over `was`.
    pub(super) fn of(was: &Arc<Catalog>, writes: bool, txn: &crate::txn::Txn) -> Started {
        Started { bound: Some(was.clone()), began: txn.heard_since(was.version).cloned(), writes }
    }

    /// The same where the catalog is still `was`.
    pub(super) fn unmoved(was: &Arc<Catalog>, writes: bool) -> Started {
        Started { bound: Some(was.clone()), began: None, writes }
    }

    /// Function `now`, called where the plan has `f`. `above`: whether the caller has all the rights of a role.
    pub fn called_as(&self, f: &Function, now: &Arc<Function>, above: impl FnOnce(u32) -> bool) -> Arc<Function> {
        let began = self.began.as_ref().filter(|_| self.writes);
        as_set_up(began.and_then(|c| c.functions.get(&f.oid)).map_or(f, |then| then), now, |owner| self.writes && above(owner))
    }

    /// The same where the plan is made anew. A SELECT's too, if the transaction hadn't heard of `now`: 18.6 has the old one there.
    pub fn bound_as(&self, f: &Function, now: &Arc<Function>, above: impl FnOnce(u32) -> bool) -> Arc<Function> {
        match &self.began {
            None => as_set_up(f, now, above),
            Some(_) => self.called_as(f, now, above),
        }
    }

    /// Function `now`, called by what is bound while the statement runs (in a function's body, a partition's trigger), if that isn't it.
    pub fn called_within(&self, now: &Arc<Function>, above: impl FnOnce(u32) -> bool) -> Option<Arc<Function>> {
        let known = |c: &Option<Arc<Catalog>>| c.as_ref().and_then(|c| c.functions.get(&now.oid)).cloned();
        let f = as_set_up(&*known(&self.began).or_else(|| known(&self.bound))?, now, above);
        (!Arc::ptr_eq(&f, now)).then_some(f)
    }
}

/// Function `now` by a call that was set up with `then`. One that had SECURITY DEFINER or a SET clause then is looked up at the call,
/// with its rights, owner and settings. Any other runs its body as it is by now, but as the caller and under the caller's settings,
/// whatever the function says by now. But not where that is more than its owner may (`above`): then SECURITY DEFINER takes rights away, and
/// it runs as its owner. (18.6 does, or it runs the old body. The calls of a SELECT or an INSERT it has set up at the Bind, as the caller's.)
fn as_set_up(then: &Function, now: &Arc<Function>, above: impl FnOnce(u32) -> bool) -> Arc<Function> {
    let looked_up = then.security_definer || !then.config.is_empty();
    match looked_up || !now.security_definer && now.config.is_empty() || now.security_definer && above(now.owner) {
        true => now.clone(),
        false => Arc::new(Function { security_definer: false, config: Vec::new(), ..(**now).clone() }),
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
