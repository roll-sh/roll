//! What the names in a statement that is kept meant when it was first analyzed: of types, relations, functions, collations and in the
//! literals that name objects. PostgreSQL analyzes a prepared statement and each statement of a function once, and its tree has what
//! they name by oid: one that is renamed stays the one that is meant, and another that takes the name, there or in a schema that the
//! path has before, or a function that fits a call better, changes nothing. Here statements are bound again when the catalog changes,
//! and ask this first: else a row goes to a table that was made since. As plancache.c does, a statement is analyzed anew, its names
//! forgotten, under another search path and once a relation it reads, a function it calls, a schema or an operator changed
//! (`plandeps::Deps`), or with DISCARD PLANS. What a PL/pgSQL function declares is compiled with it, and stands until the function
//! itself changes.
//! (Not a dynamic statement, DDL or what a function that is called does: those are analyzed when they run. Operators need no keeping:
//! any change of one is a reason to analyze anew. Nor yet the casts that were made since.)

use super::plandeps::Deps;
use crate::catalog::names::{RawPath, SearchPath};
use crate::catalog::{Catalog, FIRST_USER_OID, Function, Relation};
use crate::error::Result;
use crate::exec::fasthash;
use crate::sql::binder::perms::Perms;
use crate::types::DataType;
use parking_lot::Mutex;
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A type, and the domain (or array of one) that it is of.
type Found = (DataType, Option<u32>);

/// The place of a PL/pgSQL function's declarations (its statements' are their expressions' numbers).
pub(crate) const DECLARED: usize = usize::MAX;

/// A name as it is written, by what it is to name.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Name {
    Type(Vec<String>),
    /// `t%ROWTYPE`, `t.c%TYPE` of a declaration.
    Declared(String),
    Relation(Option<String>, String),
    /// Of a call, whatever its arguments are.
    Routine(Option<String>, String),
    Collation(Vec<String>),
    /// The text of a literal of the reg* type with this oid.
    Literal(u32, String),
    /// One in the body of this SQL function, which is merged into the statement.
    Merged(u32, Box<Name>),
}

/// What the names mean in the bodies of SQL functions that are merged into a statement (`Binder::sql_fn_at`). PostgreSQL reads those as it
/// plans the statement: a generic plan has them as they were when it was made, a custom plan as they are.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Bodies {
    /// Of a custom plan.
    Now,
    /// Of the generic plan, which is made now, or as the statement is first run.
    First,
    /// Of the generic plan, which was made before.
    Kept,
}

/// What a name was found to mean.
#[derive(Clone)]
enum Meant {
    /// A user's type, whatever it is called now.
    User(u32),
    Builtin(Found),
    /// The relation, the collation, or what a literal names.
    Object(u32),
    /// No user's relation, but a system one.
    System,
    Routines(Arc<Routines>),
}

impl PartialEq for Meant {
    fn eq(&self, o: &Meant) -> bool {
        match (self, o) {
            (Meant::User(a), Meant::User(b)) | (Meant::Object(a), Meant::Object(b)) => a == b,
            (Meant::Builtin(a), Meant::Builtin(b)) => a == b,
            (Meant::System, Meant::System) => true,
            (Meant::Routines(a), Meant::Routines(b)) => a.range == b.range && a.users.len() == b.users.len() && a.users.iter().zip(&b.users).all(|(a, b)| Arc::ptr_eq(a, b)),
            _ => false,
        }
    }
}

/// What a call of a name may mean, besides the built-ins: among the same ones, and with arguments of the same types, it means the same.
pub(crate) struct Routines {
    /// The users' functions, procedures and aggregates in the schemas that are searched.
    pub(crate) users: Vec<Arc<Function>>,
    /// The range type that has a constructor so named.
    pub(crate) range: Option<u32>,
}

impl Meant {
    /// None: another binding of the name wouldn't be this one's (nothing that the oid gives back).
    fn of(cat: &Catalog, t: &Found) -> Option<Meant> {
        let oid = t.1.unwrap_or_else(|| t.0.oid());
        if oid < FIRST_USER_OID {
            return Some(Meant::Builtin(t.clone()));
        }
        let m = Meant::User(oid);
        (m.now(cat).as_ref() == Some(t)).then_some(m)
    }

    /// The type as it is now; None: it was dropped (or this is none).
    fn now(&self, cat: &Catalog) -> Option<Found> {
        let oid = match self {
            Meant::Builtin(t) => return Some(t.clone()),
            Meant::User(oid) => *oid,
            _ => return None,
        };
        let domain = cat.domain_type(oid).is_some();
        cat.any_data_type(oid).map(|t| (t, domain.then_some(oid)))
    }
}

/// What the names of one statement meant as it was analyzed.
pub(crate) struct Analysis {
    path: SearchPath,
    names: HashMap<Name, Meant>,
    /// None: of declarations.
    deps: Option<Deps>,
    /// Over which catalog, by its version (no two have the same), it was last seen to stand, and to be apart by this `fingerprint`.
    stood: AtomicU64,
    print: Mutex<Option<(u64, u64)>>,
}

impl std::fmt::Debug for Analysis {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Analysis")
    }
}

impl Analysis {
    fn stands(&self, cat: &Catalog) -> bool {
        let Some(deps) = &self.deps else { return true };
        if self.stood.load(Ordering::Relaxed) == cat.version {
            return true;
        }
        let holds = deps.hold(cat);
        if holds {
            self.stood.store(cat.version, Ordering::Relaxed);
        }
        holds
    }
}

/// The names of a kept statement (at 0), or of a function's statements and declarations.
#[derive(Default)]
pub struct KeptNames(Mutex<fasthash::HashMap<usize, Arc<Analysis>>>);

/// A statement that is being bound.
pub(crate) struct Binding {
    names: Arc<KeptNames>,
    at: usize,
    path: SearchPath,
    known: Option<Arc<Analysis>>,
    found: RefCell<HashMap<Name, Meant>>,
    bodies: Bodies,
}

/// What is being bound of a statement: its own text, or the body of this SQL function.
#[derive(Clone)]
struct Text {
    of: Rc<Binding>,
    body: Option<u32>,
}

thread_local! {
    static NOW: RefCell<Option<Text>> = const { RefCell::new(None) };
}

/// Until the guard drops, names are looked up as `b` has them (None: as they are now).
#[must_use = "until the guard is dropped"]
pub(crate) fn keep(b: Option<Rc<Binding>>) -> impl Drop {
    crate::scoped::set_ref(&NOW, b.map(|of| Text { of, body: None }), "kept_names::NOW")
}

/// `keep` for the body of SQL function `f`, which is merged into the statement being bound.
#[must_use = "until the guard is dropped"]
pub(crate) fn merged(f: u32) -> impl Drop {
    let outer = NOW.with_borrow(Clone::clone).filter(|t| t.of.bodies != Bodies::Now);
    crate::scoped::set_ref(&NOW, outer.map(|t| Text { body: Some(f), ..t }), "kept_names::NOW")
}

/// The statement being bound whose names by `path` are kept. (By another path: a name in something stored, or one that the engine wrote.)
fn keeping(path: &SearchPath) -> Option<Text> {
    NOW.with_borrow(|t| t.as_ref().filter(|t| t.of.at == DECLARED || t.of.path == *path).cloned())
}

/// No other can take the name of a built-in object, unless the path has pg_catalog further on.
fn may_change(path: &SearchPath, oid: u32) -> bool {
    oid >= FIRST_USER_OID || path.iter().any(|s| s == "pg_catalog")
}

impl Text {
    fn name(&self, name: Name) -> Name {
        match self.body {
            Some(f) => Name::Merged(f, name.into()),
            None => name,
        }
    }

    /// What `name`, `Text::name`'s, meant.
    fn known(&self, name: &Name) -> Option<&Meant> {
        if self.body.is_some() && self.of.bodies != Bodies::Kept {
            return None;
        }
        self.of.known.as_ref()?.names.get(name)
    }

    fn note(&self, name: Name, m: Meant) {
        self.of.found.borrow_mut().insert(name, m);
    }
}

/// What the type named `parts` is by `path`: what it was when the statement was first analyzed, else what `find` finds.
pub(crate) fn meaning(cat: &Catalog, path: &SearchPath, parts: &[String], find: impl FnOnce() -> Result<Found>) -> Result<Found> {
    let Some(b) = keeping(path) else { return find() };
    let name = b.name(Name::Type(parts.to_vec()));
    if let Some(t) = b.known(&name).and_then(|m| m.now(cat)) {
        return Ok(t);
    }
    let found = find()?;
    if may_change(path, found.1.unwrap_or_else(|| found.0.oid())) {
        let m = Meant::of(cat, &found);
        debug_assert!(m.is_some(), "type {found:?} isn't what its oid is");
        m.into_iter().for_each(|m| b.note(name.clone(), m));
    }
    Ok(found)
}

/// The type that a declaration's `t%ROWTYPE` or `t.c%TYPE`, `text`, says: the one it was as the function was compiled, whatever became
/// of the column.
pub(crate) fn declared(cat: &Catalog, path: &SearchPath, text: String, find: impl FnOnce() -> Result<Found>) -> Result<Found> {
    let Some(b) = keeping(path) else { return find() };
    let name = b.name(Name::Declared(text));
    if let Some(t) = b.known(&name).and_then(|m| m.now(cat)) {
        return Ok(t);
    }
    let found = find()?;
    if let Some(m) = Meant::of(cat, &found) {
        b.note(name, m);
    }
    Ok(found)
}

/// The user's relation `name` is; None: a system one, or none.
pub(crate) fn relation(cat: &Catalog, path: &SearchPath, schema: Option<&str>, name: &str, find: impl FnOnce() -> Result<Option<Relation>>) -> Result<Option<Relation>> {
    let Some(b) = keeping(path) else { return find() };
    let key = b.name(Name::Relation(schema.map(str::to_string), name.to_string()));
    match b.known(&key) {
        Some(Meant::Object(oid)) => {
            if let Some(r) = cat.relation_by_oid(*oid) {
                return Ok(Some(r));
            }
        }
        Some(Meant::System) => return Ok(None),
        _ => {}
    }
    let found = find()?;
    if let Some(m) = relation_meant(path, schema, name, found.as_ref()) {
        b.note(key, m);
    }
    Ok(found)
}

fn relation_meant(path: &SearchPath, schema: Option<&str>, name: &str, found: Option<&Relation>) -> Option<Meant> {
    match found {
        Some(r) => Some(Meant::Object(r.oid())),
        None => crate::catalog::system::SysTable::lookup(schema, name, path).filter(|_| may_change(path, 0)).map(|_| Meant::System),
    }
}

/// What a call of `name` may mean.
pub(crate) fn routines(path: &SearchPath, schema: Option<&str>, name: &str, find: impl FnOnce() -> Result<Routines>) -> Result<Arc<Routines>> {
    let Some(b) = keeping(path) else { return find().map(Arc::new) };
    let key = b.name(Name::Routine(schema.map(str::to_string), name.to_string()));
    if let Some(Meant::Routines(r)) = b.known(&key) {
        return Ok(r.clone());
    }
    if let Some(Meant::Routines(r)) = b.of.found.borrow().get(&key) {
        return Ok(r.clone());
    }
    let found = Arc::new(find()?);
    b.note(key, Meant::Routines(found.clone()));
    Ok(found)
}

/// `routines`, of a statement that was analyzed before: those that it had then.
pub(crate) fn kept_routines(path: &SearchPath, schema: Option<&str>, name: &str) -> Option<Arc<Routines>> {
    let b = keeping(path)?;
    match b.known(&b.name(Name::Routine(schema.map(str::to_string), name.to_string())))? {
        Meant::Routines(r) => Some(r.clone()),
        _ => None,
    }
}

/// The collation `parts` names, by its oid: as `find` finds it, else.
pub(crate) fn collation(
    cat: &Catalog,
    path: &SearchPath,
    parts: &[String],
    find: impl FnOnce() -> Result<Option<crate::types::collation::CollationDef>>,
) -> Result<Option<crate::types::collation::CollationDef>> {
    let Some(b) = keeping(path) else { return find() };
    let key = b.name(Name::Collation(parts.to_vec()));
    if let Some(Meant::Object(oid)) = b.known(&key)
        && let Some(d) = crate::types::collation::def_by_oid(cat, *oid)
    {
        return Ok(Some(d));
    }
    let found = find()?;
    if let Some(d) = found.as_ref().filter(|d| may_change(path, d.oid)) {
        b.note(key, Meant::Object(d.oid));
    }
    Ok(found)
}

/// The object that the text of a literal of reg* type `class` named when the statement was first analyzed: a constant since. (A cast of
/// other text is made as the statement runs.)
pub(crate) fn literal(cat: &Catalog, path: &SearchPath, class: &DataType, text: &str) -> Option<u32> {
    let b = keeping(path)?;
    let Meant::Object(oid) = b.known(&b.name(Name::Literal(class.oid(), text.to_string())))? else { return None };
    // (Without one of these a statement is analyzed anew.)
    let there = match class {
        DataType::Regclass => *oid < FIRST_USER_OID || cat.relation_by_oid(*oid).is_some(),
        DataType::Regtype => *oid < FIRST_USER_OID || cat.any_data_type(*oid).is_some(),
        _ => true,
    };
    there.then_some(*oid)
}

/// `text`, which `literal` didn't know, names object `oid`.
pub(crate) fn note_literal(path: &SearchPath, class: &DataType, text: &str, oid: u32) {
    if may_change(path, oid)
        && let Some(b) = keeping(path)
    {
        b.note(b.name(Name::Literal(class.oid(), text.to_string())), Meant::Object(oid));
    }
}

impl Binding {
    /// Over `cat`, the statement was bound, reading and calling what `perms` says: its names are kept from now on.
    pub(crate) fn done(&self, cat: &Catalog, perms: Option<&Perms>) {
        if let Some(a) = self.read(cat, perms) {
            self.names.0.lock().insert(self.at, a);
        }
    }

    /// `done` of a statement that hasn't run yet: its names are kept once it does (`KeptNames::ran`), these.
    pub(crate) fn not_run(&self, cat: &Catalog, perms: &Perms) -> Option<Arc<Analysis>> {
        self.read(cat, Some(perms)).or_else(|| self.known.clone())
    }

    /// What was found now, with what was known; None: nothing was.
    fn read(&self, cat: &Catalog, perms: Option<&Perms>) -> Option<Arc<Analysis>> {
        let found = self.found.take();
        if found.is_empty() {
            return None;
        }
        let first = self.known.is_none();
        let mut names = self.known.as_ref().map(|k| k.names.clone()).unwrap_or_default();
        names.extend(found);
        // (Those that only a literal names too: fix_expr_common has a regclass constant's.)
        let bare = |n: &'_ Name| match n {
            Name::Merged(_, n) => (**n).clone(),
            n => n.clone(),
        };
        let named = names.iter().filter_map(|(n, m)| match (&bare(n), m) {
            (Name::Relation(..), Meant::Object(o)) => Some(*o),
            (Name::Literal(class, _), Meant::Object(o)) if *class == DataType::Regclass.oid() => Some(*o),
            _ => None,
        });
        let deps = perms.map(|p| Deps::of_perms_and(cat, p, [], named));
        // (All looked up just now: it is no other than one made now.)
        let print = Mutex::new(first.then_some((cat.version, 0)));
        Some(Arc::new(Analysis { path: self.path.clone(), names, deps, stood: AtomicU64::new(cat.version), print }))
    }
}

impl KeptNames {
    /// The names of statement `at`, about to be bound over `cat` by `path`.
    pub(crate) fn begin(self: &Arc<Self>, at: usize, cat: &Catalog, path: &SearchPath) -> Rc<Binding> {
        self.begin_plan(at, cat, path, Bodies::Now)
    }

    /// `begin`, for a plan of it.
    pub(crate) fn begin_plan(self: &Arc<Self>, at: usize, cat: &Catalog, path: &SearchPath, bodies: Bodies) -> Rc<Binding> {
        let mut known = self.0.lock().get(&at).cloned();
        if at != DECLARED && known.as_ref().is_some_and(|k| k.path != *path || !k.stands(cat)) {
            self.0.lock().remove(&at);
            known = None;
        }
        Rc::new(Binding { names: self.clone(), at, path: path.clone(), known, found: Default::default(), bodies })
    }

    /// The analysis of statement `at`, for a plan that others take too (`adopt`).
    pub(crate) fn analysis(&self, at: usize) -> Option<Arc<Analysis>> {
        self.0.lock().get(&at).cloned()
    }

    /// Statement `at` runs by a plan that was bound with `a`, as binding it now would be: its names are kept from now on.
    pub(crate) fn adopt(&self, at: usize, a: &Option<Arc<Analysis>>) {
        if let Some(a) = a {
            let mut l = self.0.lock();
            if !l.contains_key(&at) {
                l.insert(at, a.clone());
            }
        }
    }

    /// Statement `at` is about to run over `cat` by `path` with a plan that was bound with `a`: whether it is this one's, whose names are
    /// kept from now on. (Else the plan is another session's, or from before this one's names were kept: it is bound again.)
    pub(crate) fn ran(self: &Arc<Self>, at: usize, a: &Option<Arc<Analysis>>, cat: &Catalog, path: &SearchPath) -> bool {
        let known = self.begin(at, cat, path).known.clone();
        let same = match (&known, a) {
            (Some(k), Some(a)) if Arc::ptr_eq(k, a) => true,
            _ => known.as_ref().map_or(0, |k| k.apart(cat, path)) == a.as_ref().map_or(0, |a| a.apart(cat, path)),
        };
        if same && known.is_none() {
            self.adopt(at, a);
        }
        same
    }

    /// DISCARD PLANS: every statement is analyzed anew.
    pub(crate) fn discard(&self) {
        self.0.lock().retain(|at, _| *at == DECLARED);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.lock().is_empty()
    }

    /// Whether statement `at` is known to mean over the catalog of `version` by `path` what one made now would.
    pub(crate) fn as_now(&self, at: usize, version: u64, path: &RawPath) -> bool {
        self.0.lock().get(&at).is_none_or(|a| a.path.is(path) && *a.print.lock() == Some((version, 0)))
    }

    /// What sets a plan of statement `at` made with these names over `cat` by `path` apart from one made now (0: nothing): plans of
    /// PL/pgSQL are the thread's, any session's.
    pub(crate) fn fingerprint(&self, at: usize, cat: &Catalog, path: &SearchPath) -> u64 {
        let l = self.0.lock();
        let Some(a) = l.get(&at) else { return 0 };
        // (Asked for each run of each statement: mostly the same answer over the same catalog.)
        if let Some((version, print)) = *a.print.lock()
            && version == cat.version
            && a.path == *path
        {
            return print;
        }
        let a = a.clone();
        drop(l);
        a.apart(cat, path)
    }
}

impl Analysis {
    /// `KeptNames::fingerprint`.
    fn apart(&self, cat: &Catalog, path: &SearchPath) -> u64 {
        // (By another path, or once it doesn't stand, the statement is analyzed anew.)
        if self.path != *path {
            return 0;
        }
        if let Some((version, print)) = *self.print.lock()
            && version == cat.version
        {
            return print;
        }
        if !self.stands(cat) {
            return 0;
        }
        let _now = keep(None);
        let mut other: Vec<_> = self.names.iter().filter(|(name, m)| means_now(cat, path, name).as_ref() != Some(*m)).collect();
        other.sort_by_key(|n| n.0);
        let mut h = DefaultHasher::new();
        for (name, m) in &other {
            name.hash(&mut h);
            match m {
                Meant::User(o) | Meant::Object(o) => o.hash(&mut h),
                Meant::Builtin(t) => t.1.unwrap_or_else(|| t.0.oid()).hash(&mut h),
                Meant::System => {}
                Meant::Routines(r) => (r.users.iter().map(|f| Arc::as_ptr(f) as usize).collect::<Vec<_>>(), r.range).hash(&mut h),
            }
        }
        let print = if other.is_empty() { 0 } else { h.finish().max(1) };
        *self.print.lock() = Some((cat.version, print));
        print
    }
}

/// What a kept name would be found to mean now. (None: nothing, or it isn't known without binding it.)
fn means_now(cat: &Catalog, path: &SearchPath, name: &Name) -> Option<Meant> {
    use crate::sql::binder;
    match name {
        Name::Type(parts) => Meant::of(cat, &binder::type_from_names(cat, path, parts, -1).ok()?),
        Name::Declared(_) => None,
        Name::Merged(_, name) => means_now(cat, path, name),
        Name::Relation(schema, name) => relation_now(cat, path, schema.as_deref(), name),
        Name::Routine(schema, name) => binder::routines_on(cat, path, schema.as_deref(), name).ok().map(|r| Meant::Routines(r.into())),
        Name::Collation(parts) => crate::types::collation::resolve(cat, path, parts).ok()?.map(|d| Meant::Object(d.oid)),
        Name::Literal(class, text) if *class == DataType::Regtype.oid() => {
            let t = binder::resolve_type_name(cat, path, &binder::parse_type_string(text.trim()).ok()?).ok()?;
            Some(Meant::Object(t.1.unwrap_or_else(|| t.0.oid())))
        }
        Name::Literal(class, text) if *class == DataType::Regclass.oid() => match &crate::catalog::names::parse_qualified(text).ok()?[..] {
            [n] => relation_now(cat, path, None, n),
            [s, n] => relation_now(cat, path, Some(s), n),
            _ => None,
        },
        Name::Literal(..) => None,
    }
}

fn relation_now(cat: &Catalog, path: &SearchPath, schema: Option<&str>, name: &str) -> Option<Meant> {
    relation_meant(path, schema, name, cat.find(schema, name, path).ok()?.as_ref())
}

/// Of the sessions, and of each DISCARD PLANS: no two have the same (`SessionState::names_of`).
pub(crate) fn next_of() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}
