//! What a type's name meant when a statement that is kept was first analyzed. PostgreSQL analyzes a prepared statement and each
//! statement of a function once, and its tree has the types by oid: one that is renamed stays the one that is meant, and another that
//! takes the name, there or in a schema that the path has before, changes nothing. Here statements are bound again when the catalog
//! changes, and ask this first. As plancache.c does, a statement is analyzed anew, its names forgotten, under another search path and once
//! a relation it reads, a function it calls, a schema or an operator changed (`plandeps::Deps`), or with DISCARD PLANS. What a PL/pgSQL
//! function declares is compiled with it, and stands until the function itself changes.
//! (Not a dynamic statement, DDL or what a function that is called does: those are analyzed when they run. Nor yet the names of
//! relations and functions.)

use super::plandeps::Deps;
use crate::catalog::Catalog;
use crate::catalog::names::SearchPath;
use crate::error::Result;
use crate::sql::binder::perms::Perms;
use crate::types::DataType;
use parking_lot::Mutex;
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

/// A type, and the domain (or array of one) that it is of.
type Found = (DataType, Option<u32>);

/// The place of a PL/pgSQL function's declarations (its statements' are their expressions' numbers).
pub(crate) const DECLARED: usize = usize::MAX;

/// What a name was found to mean.
#[derive(Clone, PartialEq)]
enum Meant {
    /// A user's type, whatever it is called now.
    User(u32),
    Builtin(Found),
}

impl Meant {
    /// None: another binding of the name wouldn't be this one's (nothing that the oid gives back).
    fn of(cat: &Catalog, t: &Found) -> Option<Meant> {
        let oid = t.1.unwrap_or_else(|| t.0.oid());
        if oid < crate::catalog::FIRST_USER_OID {
            return Some(Meant::Builtin(t.clone()));
        }
        let m = Meant::User(oid);
        let same = m.now(cat).as_ref() == Some(t);
        debug_assert!(same, "type {t:?} isn't what its oid {oid} is: {:?}", m.now(cat));
        same.then_some(m)
    }

    /// The type as it is now; None: it was dropped.
    fn now(&self, cat: &Catalog) -> Option<Found> {
        let oid = match self {
            Meant::Builtin(t) => return Some(t.clone()),
            Meant::User(oid) => *oid,
        };
        let domain = cat.domain_type(oid).is_some();
        cat.any_data_type(oid).map(|t| (t, domain.then_some(oid)))
    }
}

/// What the names of one statement meant as it was analyzed.
pub(crate) struct Analysis {
    path: Vec<String>,
    /// By the name's parts (or a `literal`).
    types: HashMap<Vec<String>, Meant>,
    /// None: of declarations.
    deps: Option<Deps>,
}

/// The names of a kept statement (at 0), or of a function's statements and declarations.
#[derive(Default)]
pub struct KeptNames(Mutex<Names>);

#[derive(Default)]
struct Names {
    at: HashMap<usize, Arc<Analysis>>,
    /// `fingerprint`, over which catalog and by which path.
    print: Option<(u64, Vec<String>, u64)>,
}

/// A statement that is being bound.
pub(crate) struct Binding {
    names: Arc<KeptNames>,
    at: usize,
    path: SearchPath,
    known: Option<Arc<Analysis>>,
    found: RefCell<HashMap<Vec<String>, Meant>>,
}

thread_local! {
    static NOW: RefCell<Option<Rc<Binding>>> = const { RefCell::new(None) };
}

/// Until the guard drops, names are looked up as `b` has them (None: as they are now).
#[must_use = "until the guard is dropped"]
pub(crate) fn keep(b: Option<Rc<Binding>>) -> impl Drop {
    crate::scoped::set_ref(&NOW, b, "kept_names::NOW")
}

/// What `parts` means by `path`: what it did when the statement was first analyzed, else what `find` finds.
pub(crate) fn meaning(cat: &Catalog, path: &SearchPath, parts: &[String], find: impl FnOnce() -> Result<Found>) -> Result<Found> {
    // (By another path: a name in something stored, or one that the engine wrote.)
    let Some(b) = NOW.with_borrow(Clone::clone).filter(|b| b.at == DECLARED || b.path == *path) else { return find() };
    if let Some(t) = b.known.as_ref().and_then(|k| k.types.get(parts)?.now(cat)) {
        return Ok(t);
    }
    let found = find()?;
    // (No other type can take the name of one in pg_catalog, unless the path has that further on.)
    let user = found.1.unwrap_or_else(|| found.0.oid()) >= crate::catalog::FIRST_USER_OID;
    if (user || path.iter().any(|s| s == "pg_catalog"))
        && let Some(m) = Meant::of(cat, &found)
    {
        b.found.borrow_mut().insert(parts.to_vec(), m);
    }
    Ok(found)
}

/// The type that the text of a `regtype` literal named when the statement was first analyzed. (A cast of other text is made as the
/// statement runs.)
pub(crate) fn literal_regtype(cat: &Catalog, path: &SearchPath, text: &str) -> Option<u32> {
    let b = NOW.with_borrow(Clone::clone).filter(|b| b.path == *path)?;
    match b.known.as_ref()?.types.get(&literal(text)[..])? {
        Meant::User(o) => cat.any_data_type(*o).map(|_| *o),
        Meant::Builtin(_) => None,
    }
}

/// `text`, which `literal_regtype` didn't know, names type `oid`.
pub(crate) fn note_regtype(path: &SearchPath, text: &str, oid: u32) {
    if oid >= crate::catalog::FIRST_USER_OID
        && let Some(b) = NOW.with_borrow(Clone::clone).filter(|b| b.path == *path)
    {
        b.found.borrow_mut().insert(literal(text).into(), Meant::User(oid));
    }
}

/// The parts that a `regtype` literal's text is kept as: no name's.
fn literal(text: &str) -> [String; 3] {
    [String::new(), String::new(), text.to_string()]
}

impl Binding {
    /// Over `cat`, the statement was bound, reading and calling what `perms` says: its names are kept from now on.
    pub(crate) fn done(&self, cat: &Catalog, perms: Option<&Perms>) {
        let found = self.found.take();
        if found.is_empty() {
            return;
        }
        let mut types = self.known.as_ref().map(|k| k.types.clone()).unwrap_or_default();
        types.extend(found);
        let a = Analysis { path: self.path.to_vec(), types, deps: perms.map(|p| Deps::of_perms(cat, p, [])) };
        let mut n = self.names.0.lock();
        n.at.insert(self.at, Arc::new(a));
        n.print = None;
    }
}

impl KeptNames {
    /// The names of statement `at`, about to be bound over `cat` by `path`.
    pub(crate) fn begin(self: &Arc<Self>, at: usize, cat: &Catalog, path: &SearchPath) -> Rc<Binding> {
        let mut n = self.0.lock();
        let known = n.at.get(&at).cloned();
        let stands = |k: &Arc<Analysis>| at == DECLARED || k.path[..] == path[..] && k.deps.as_ref().is_none_or(|d| d.hold(cat));
        let known = match known {
            Some(k) if !stands(&k) => {
                n.at.remove(&at);
                n.print = None;
                None
            }
            k => k,
        };
        drop(n);
        Rc::new(Binding { names: self.clone(), at, path: path.clone(), known, found: Default::default() })
    }

    /// The analysis of statement `at`, for a plan that others take too (`adopt`).
    pub(crate) fn analysis(&self, at: usize) -> Option<Arc<Analysis>> {
        self.0.lock().at.get(&at).cloned()
    }

    /// Statement `at` runs by a plan that was bound with `a`, as binding it now would be: its names are kept from now on.
    pub(crate) fn adopt(&self, at: usize, a: &Option<Arc<Analysis>>) {
        let Some(a) = a else { return };
        let mut n = self.0.lock();
        if let std::collections::hash_map::Entry::Vacant(e) = n.at.entry(at) {
            e.insert(a.clone());
            n.print = None;
        }
    }

    /// DISCARD PLANS: every statement is analyzed anew.
    pub(crate) fn discard(&self) {
        let mut n = self.0.lock();
        n.at.retain(|at, _| *at == DECLARED);
        n.print = None;
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.lock().at.is_empty()
    }

    /// What sets a plan made with these names over `cat` by `path` apart from one made now (0: nothing): plans of PL/pgSQL are the
    /// thread's, any session's. (Declarations show in the types of the variables.)
    pub(crate) fn fingerprint(&self, cat: &Catalog, path: &SearchPath) -> u64 {
        let mut n = self.0.lock();
        if n.at.is_empty() {
            return 0;
        }
        if let Some((v, p, print)) = &n.print
            && *v == cat.version
            && p[..] == path[..]
        {
            return *print;
        }
        n.at.retain(|at, a| *at == DECLARED || a.deps.as_ref().is_none_or(|d| d.hold(cat)));
        let mut all: Vec<_> = n.at.iter().filter(|(at, a)| **at != DECLARED && a.path[..] == path[..]).map(|(at, a)| (*at, a.clone())).collect();
        drop(n);
        all.sort_by_key(|a| a.0);
        let _now = keep(None);
        let mut h = DefaultHasher::new();
        let mut apart = false;
        for (at, a) in &all {
            let mut types: Vec<_> = a.types.iter().filter(|(parts, m)| means_now(cat, path, parts).as_ref() != Some(*m)).collect();
            types.sort_by_key(|t| t.0);
            for (parts, m) in types {
                let oid = match m {
                    Meant::User(o) => *o,
                    Meant::Builtin(t) => t.1.unwrap_or_else(|| t.0.oid()),
                };
                (at, parts, oid).hash(&mut h);
                apart = true;
            }
        }
        let print = if apart { h.finish().max(1) } else { 0 };
        self.0.lock().print = Some((cat.version, path.to_vec(), print));
        print
    }
}

/// What a kept name would be found to mean now.
fn means_now(cat: &Catalog, path: &SearchPath, parts: &[String]) -> Option<Meant> {
    if let [a, b, text] = parts
        && a.is_empty()
        && b.is_empty()
    {
        let tn = crate::sql::binder::parse_type_string(text.trim()).ok()?;
        let t = crate::sql::binder::resolve_type_name(cat, path, &tn).ok()?;
        return Some(Meant::User(t.1.unwrap_or_else(|| t.0.oid())));
    }
    Meant::of(cat, &crate::sql::binder::type_from_names(cat, path, parts, -1).ok()?)
}
