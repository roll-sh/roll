//! A PL/pgSQL function as this session has compiled it (PLpgSQL_function): its body, the settings
//! that hold from then on, and the types it declares. It is compiled when it is validated (CREATE
//! FUNCTION) or first called, and anew once its pg_proc row is another one.

use super::parse::{Block, DeclKind, Stmt, StmtKind, TypeSpec};
use super::{compile_spec, compile_spec_warned, parse, parsed, resolve_spec};
use crate::catalog::names::SearchPath;
use crate::catalog::acl::{Acl, ObjKind};
use crate::catalog::{Catalog, CompositeType, FIRST_USER_OID, Function, Table, ViewDef};
use crate::error::{Error, Result, code};
use crate::exec::ExecCtx;
use crate::sql::binder::VarConflict;
use crate::sql::binder::pinned::Pinned;
use crate::types::DataType;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// A pg_proc row, to know it again: what a session keeps of a function is kept while its row is the same
/// (fn_xmin and fn_tid of a CachedFunction).
#[derive(Debug)]
pub struct FnRow {
    instance: u64,
    row: Arc<Function>,
    acl: Option<Acl>,
    /// The catalog version its proacl was last looked at in.
    seen: AtomicU64,
    /// How many GRANTs and REVOKEs without a change it had had (`granted`), and how many there were of any function
    /// when that was last looked at.
    grants: u64,
    grants_seen: AtomicU64,
}

impl FnRow {
    /// Function `oid`'s in `cat`, as it is now.
    pub(crate) fn of(instance: u64, cat: &Catalog, oid: u32) -> Option<FnRow> {
        let row = cat.functions.get(&oid)?.clone();
        Some(FnRow {
            instance,
            acl: cat.acl(ObjKind::Function, oid, 0).cloned(),
            seen: AtomicU64::new(cat.version),
            grants_seen: AtomicU64::new(GRANTS.load(Ordering::Acquire)),
            grants: grants_of(instance, oid),
            row,
        })
    }

    /// Whether `row`, the function's in `cat`, is this one. (A GRANT or REVOKE makes another one, too.)
    pub(crate) fn is(&self, instance: u64, cat: &Catalog, row: &Arc<Function>) -> bool {
        if self.instance != instance || !Arc::ptr_eq(&self.row, row) {
            return false;
        }
        if self.seen.load(Ordering::Relaxed) != cat.version {
            if cat.acl(ObjKind::Function, row.oid, 0) != self.acl.as_ref() {
                return false;
            }
            self.seen.store(cat.version, Ordering::Relaxed);
        }
        let grants = GRANTS.load(Ordering::Acquire);
        if self.grants_seen.load(Ordering::Relaxed) != grants {
            if grants_of(instance, row.oid) != self.grants {
                return false;
            }
            self.grants_seen.store(grants, Ordering::Relaxed);
        }
        true
    }
}

pub struct PlFn {
    /// The pg_proc row it was compiled from. None: nothing that is kept.
    row: Option<FnRow>,
    /// What it was compiled for (CachedFunctionHashKey): the trigger, the input collation where an argument
    /// has one, and the argument types where the function is polymorphic or takes a record.
    trigger: u32,
    coll: Option<String>,
    args: Option<Vec<DataType>>,
    pub block: Arc<Block>,
    /// Its signature as CONTEXT lines show it (`fn_signature`), under the search path of then.
    pub sig: String,
    /// Its body, for keys; and that hashed.
    pub body_key: String,
    pub body_hash: u64,
    /// `#variable_conflict` and `#print_strict_params`, else the settings of then.
    pub conflict: VarConflict,
    pub strict_params: bool,
    /// The types it declares, by the place of their `TypeSpec` in `block`: not those that name a
    /// variable of it.
    types: Mutex<HashMap<usize, Declared>>,
    /// What the dates in its expressions and statements said when each was first analysed, by its id: of those that
    /// have any, and whether one has.
    pinned: Mutex<HashMap<usize, Arc<Pinned>>>,
    has_pinned: AtomicBool,
}

/// A declared type as it was resolved (PLpgSQL_type), and the catalog version it was looked at in.
struct Declared {
    ty: DataType,
    domain: Option<u32>,
    /// What a composite type is of, as it was then.
    of: Option<Entry>,
    version: u64,
}

/// The catalog's entry of a composite type or of the relation whose row type it is: another one once
/// anything of it is changed, its name, schema or an index too (a relcache invalidation).
enum Entry {
    Table(Arc<Table>),
    View(Arc<ViewDef>),
    Composite(Arc<CompositeType>),
}

impl Entry {
    fn of(cat: &Catalog, ty: &DataType) -> Option<Entry> {
        let DataType::Row(row) = ty else { return None };
        let rel = |r: &(u32, bool)| (!r.1).then_some(r.0);
        if let Some(t) = cat.tables.ix().rowtypes.get(&row.oid).and_then(rel).and_then(|r| cat.tables.get(&r)) {
            return Some(Entry::Table(t.clone()));
        }
        if let Some(v) = cat.views.ix().rowtypes.get(&row.oid).and_then(rel).and_then(|r| cat.views.get(&r)) {
            return Some(Entry::View(v.clone()));
        }
        cat.composites.get(&row.oid).map(|c| Entry::Composite(c.clone()))
    }

    fn same(&self, other: &Entry) -> bool {
        match (self, other) {
            (Entry::Table(a), Entry::Table(b)) => Arc::ptr_eq(a, b),
            (Entry::View(a), Entry::View(b)) => Arc::ptr_eq(a, b),
            (Entry::Composite(a), Entry::Composite(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// The functions a session has compiled, by oid: one for each trigger, input collation and set of
/// argument types it was called with.
pub type Kept = HashMap<u32, Vec<Arc<PlFn>>>;

/// What a function is compiled for, beside its argument types.
#[derive(Clone, Copy, Default)]
pub(super) struct Called<'a> {
    /// The trigger it is called by.
    pub trigger: u32,
    /// The call's input collation (None: the default one).
    pub coll: Option<&'a str>,
}

/// The most functions a session keeps compiled.
const MAX: usize = 1024;

/// The most it keeps of one function.
const MAX_EACH: usize = 64;

/// The GRANTs and REVOKEs of functions that changed no right since the process began, all and by function (engine
/// instance, oid).
static GRANTS: AtomicU64 = AtomicU64::new(0);
static GRANTS_OF: Mutex<Option<HashMap<(u64, u32), u64>>> = Mutex::new(None);

/// A GRANT or REVOKE of function `oid` that changed no right (of what nobody has) was committed. That makes another
/// pg_proc row all the same, so what is compiled of it isn't used any more. (Others are told by the rights; one that is
/// rolled back leaves the row, and the compile, as they were.)
pub(crate) fn granted(instance: u64, oid: u32) {
    *GRANTS_OF.lock().unwrap().get_or_insert_default().entry((instance, oid)).or_default() += 1;
    GRANTS.fetch_add(1, Ordering::Release);
}

fn grants_of(instance: u64, oid: u32) -> u64 {
    GRANTS_OF.lock().unwrap().as_ref().and_then(|m| m.get(&(instance, oid)).copied()).unwrap_or(0)
}

/// Whether a call's input collation is none, as the validator compiles with.
fn no_input_collation(f: &Function) -> bool {
    f.ret != DataType::Trigger && f.args.iter().all(|(_, t)| !t.collatable())
}

/// The argument types `f` is compiled for: an anonymous row's is record, whatever its shape.
fn arg_types(f: &Function) -> impl Iterator<Item = &DataType> {
    f.args.iter().map(|(_, t)| if matches!(t, DataType::Row(r) if r.oid == 0) { &DataType::Record } else { t })
}

/// Whether a function declared so is compiled for the argument types of its call.
fn by_call(f: &Function) -> bool {
    f.args.iter().any(|(_, t)| t.is_polymorphic() || *t == DataType::Record)
}

/// The input collation `f` is compiled for.
fn collation(f: &Function, coll: Option<&str>) -> Option<String> {
    (!no_input_collation(f)).then(|| coll.unwrap_or_default().to_string())
}

impl PlFn {
    /// `body` compiled now; `f`: the function it is of (None: a DO block).
    pub(super) fn new(ctx: &ExecCtx, f: Option<&Function>, body: &str, call: Called) -> Result<PlFn> {
        use std::hash::{Hash, Hasher};
        let block = parsed(body, f.map_or("inline_code_block", |f| &f.name))?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        body.hash(&mut h);
        let body_hash = h.finish();
        let cat = ctx.catalog();
        // As declared (format_procedure): a polymorphic function's call has its argument types
        // resolved.
        let declared = f.map(|f| cat.functions.get(&f.oid).map_or(f, |g| &**g));
        let sig = match declared {
            Some(f) => {
                let path = ctx.session_path();
                format!("{}({})", cat.function_name(f, &path), cat.param_type_names(f, &path).join(","))
            }
            None => "inline_code_block".into(),
        };
        let settings = ctx.sess.settings.borrow();
        let conflict = parse::variable_conflict(body)
            .or_else(|| settings.get_str("plpgsql.variable_conflict").and_then(VarConflict::parse))
            .unwrap_or(VarConflict::Error);
        let strict_params = parse::print_strict_params(body).unwrap_or_else(|| settings.get_str("plpgsql.print_strict_params") == Some("on"));
        let mut types = HashMap::new();
        block_types(&block, &mut |t| {
            if let Ok((ty, domain)) = resolve_spec(&cat, &ctx.search_path, t) {
                let of = Entry::of(&cat, &ty);
                types.insert(t as *const TypeSpec as usize, Declared { ty, domain, of, version: cat.version });
            }
        });
        Ok(PlFn {
            row: f.and_then(|f| FnRow::of(ctx.sess.db.instance, &cat, f.oid)),
            trigger: call.trigger,
            coll: f.and_then(|f| collation(f, call.coll)),
            args: declared.zip(f).filter(|(d, _)| by_call(d)).map(|(_, f)| arg_types(f).cloned().collect()),
            block,
            sig,
            body_key: format!("{body_hash:x}:{}", body.len()),
            body_hash,
            conflict,
            strict_params,
            types: Mutex::new(types),
            pinned: Default::default(),
            has_pinned: AtomicBool::new(false),
        })
    }

    /// What the dates of expression `id` said when it was analysed, if it was and has any, and that still holds in `ctx`.
    pub(super) fn pinned(&self, id: usize, ctx: &ExecCtx) -> Option<Arc<Pinned>> {
        if !self.has_pinned.load(Ordering::Relaxed) {
            return None;
        }
        let p = self.pinned.lock().unwrap().get(&id).cloned()?;
        p.settle(ctx);
        p.any().then_some(p)
    }

    pub(super) fn pin(&self, id: usize, p: Arc<Pinned>) {
        self.pinned.lock().unwrap().insert(id, p);
        self.has_pinned.store(true, Ordering::Relaxed);
    }

    /// Declared type `t` of its body (and the domain, or array of one, it names).
    pub(super) fn declared(&self, ctx: &ExecCtx, t: &TypeSpec) -> Result<(DataType, Option<u32>)> {
        let mut types = self.types.lock().unwrap();
        let Some(d) = types.get_mut(&(t as *const TypeSpec as usize)) else {
            return resolve_spec(&ctx.catalog(), &ctx.session_path(), t);
        };
        if ctx.with_catalog(|c| c.version) != d.version {
            // (By the role and the settings of now: `ctx` may be the caller's.)
            d.follow(&ctx.catalog(), &ctx.session_path(), t)?;
        }
        Ok((d.ty.clone(), d.domain))
    }

    /// Whether it was compiled from `row`, `f`'s in `cat`, as that is now.
    fn is_of(&self, instance: u64, cat: &Catalog, row: &Arc<Function>) -> bool {
        self.row.as_ref().is_some_and(|r| r.is(instance, cat, row))
    }

    /// Whether a call of `f` as `call` says runs it.
    fn takes(&self, f: &Function, call: Called) -> bool {
        self.trigger == call.trigger
            && self.coll.as_ref().is_none_or(|c| c == call.coll.unwrap_or_default())
            && self.args.as_ref().is_none_or(|a| a.iter().eq(arg_types(f)))
    }
}

impl Declared {
    /// It in catalog `cat`, another than it was looked at in. Its oid stands, whatever has the name
    /// now (a type renamed is followed, one dropped isn't there); a composite type whose relation was
    /// changed in any way is looked up by its name again (revalidate_rectypeid): another one may have it.
    fn follow(&mut self, cat: &Catalog, path: &SearchPath, t: &TypeSpec) -> Result<()> {
        let gone = |oid: u32| Error::new(code::INTERNAL_ERROR, format!("cache lookup failed for type {oid}"));
        if let (DataType::Row(row), Some(of)) = (&self.ty, &self.of) {
            let now = Entry::of(cat, &self.ty);
            let there = self.domain.is_none_or(|d| cat.domain_type(d).is_some());
            let unchanged = there && now.as_ref().is_some_and(|n| n.same(of));
            // (A column's type has no name to look up.)
            if unchanged || matches!(t, TypeSpec::TypeOf(_)) {
                // (One of its columns' types may have changed.)
                self.ty = cat.user_data_type(row.oid).ok_or_else(|| gone(row.oid))?;
                self.of = now;
            } else {
                (self.ty, self.domain) = resolve_spec(cat, path, t).map_err(|e| match t {
                    TypeSpec::RowType(name) if e.code == code::UNDEFINED_TABLE => {
                        Error::new(code::UNDEFINED_OBJECT, format!("type \"{name}\" does not exist"))
                    }
                    _ => e,
                })?;
                self.of = Entry::of(cat, &self.ty);
            }
        } else if let Some(d) = self.domain {
            let (domain, array) = cat.domain_type(d).ok_or_else(|| gone(d))?;
            self.ty = if array { DataType::array_of(domain.base.clone()) } else { domain.base.clone() };
        } else if self.ty.oid() >= FIRST_USER_OID {
            let now = cat.any_data_type(self.ty.oid()).ok_or_else(|| gone(self.ty.oid()))?;
            self.ty = match (&self.ty, &now) {
                (DataType::Base(was), DataType::Base(b)) => DataType::base_with_typmod(b, was.typmod),
                _ => now,
            };
        }
        self.version = cat.version;
        Ok(())
    }
}

/// `f` compiled for a call (plpgsql_compile): an error has the body as its internal query and says
/// how far compiling got.
pub(super) fn compiled(ctx: &ExecCtx, f: &Function, call: Called) -> Result<Arc<PlFn>> {
    // A call passing an `anyarray` statistics column keeps that pseudo-type: compiled
    // apart (and failing), not from the validated or cached compile.
    let fixed = f.args.iter().any(|a| a.1 == DataType::AnyArray);
    let kept = ctx.with_catalog(|c| {
        if fixed {
            return None;
        }
        let row = c.functions.get(&f.oid)?;
        let kept = ctx.sess.pl_fns.borrow();
        kept.get(&f.oid)?.iter().find(|p| p.takes(f, call) && p.is_of(ctx.sess.db.instance, c, row)).cloned()
    });
    if let Some(p) = kept {
        return Ok(p);
    }
    // What it declares is looked up by whoever it runs as, its owner where it is SECURITY DEFINER, and by the
    // settings of its SET clause: the caller's path has the schemas the caller may use.
    let own = ctx.path_stale().then(|| ctx.resynced());
    let ctx = own.as_ref().unwrap_or(ctx);
    if fixed {
        compile_spec(ctx, f, true)?;
        return PlFn::new(ctx, Some(f), &f.body, call).map(Arc::new);
    }
    compile_once(ctx, f)?;
    let p = Arc::new(PlFn::new(ctx, Some(f), &f.body, call)?);
    keep(ctx, f.oid, &p);
    Ok(p)
}

/// `p`, function `oid`'s, for the session's calls from now on; those of a pg_proc row that isn't the
/// function's any more go.
fn keep(ctx: &ExecCtx, oid: u32, p: &Arc<PlFn>) {
    let mut fns = ctx.sess.pl_fns.borrow_mut();
    if fns.len() >= MAX && !fns.contains_key(&oid) {
        fns.clear();
    }
    let of = fns.entry(oid).or_default();
    ctx.with_catalog(|c| match c.functions.get(&oid) {
        Some(row) => of.retain(|k| k.is_of(ctx.sess.db.instance, c, row)),
        None => of.clear(),
    });
    if of.len() >= MAX_EACH {
        of.clear();
    }
    if p.row.is_some() {
        of.push(p.clone());
    }
}

/// The validator has compiled `f`, whose pg_proc row is stored: its first call takes that
/// (cached_function_compile), when it is compiled alike: not as a trigger or for a collation, which the
/// validator doesn't know. A polymorphic function it compiles for integers.
pub(super) fn validated(ctx: &ExecCtx, f: &Function) -> Result<()> {
    use DataType as T;
    if !no_input_collation(f) {
        return Ok(());
    }
    let mut p = PlFn::new(ctx, Some(f), &f.body, Called::default())?;
    // (cfunc_resolve_polymorphic_argtypes.)
    for t in p.args.iter_mut().flatten() {
        *t = match &*t {
            T::AnyArray | T::AnyCompatibleArray => T::array_of(T::Int4),
            T::AnyRange | T::AnyCompatibleRange | T::AnyMultirange | T::AnyCompatibleMultirange => return Ok(()),
            t if t.is_polymorphic() => T::Int4,
            _ => continue,
        };
    }
    keep(ctx, f.oid, &Arc::new(p));
    Ok(())
}

/// Functions (database, catalog version, role, oid, argument types, search path, scanner settings, body) whose
/// compile for a call succeeded without warnings, in any session: another session's first
/// call of one would compile it alike, so it needn't (`compile_once`).
static COMPILED_CLEAN: crate::lru::Shared<String, ()> =
    crate::lru::Shared::new("PL/pgSQL functions compiled", crate::lru::PLAN_CACHE_BYTES / 9);

/// The footprint of `COMPILED_CLEAN` (`lru::footprints`).
pub(crate) fn compiled_footprint() -> (&'static str, crate::lru::Footprint) {
    COMPILED_CLEAN.footprint()
}

/// `COMPILED_CLEAN`'s bound (`lru::set_plan_cache_bytes`).
pub(crate) fn set_compiled_bytes(bytes: usize) {
    drop(COMPILED_CLEAN.set_capacity(bytes));
}

/// `f`'s body checked as it compiles, its scanner's warnings given. A compile that succeeded
/// without a warning over this catalog, search path and scanner settings does so in every session:
/// only its first is done. (A session's temporary schema that doesn't exist yet finds nothing: one
/// entry for all. Of one role: its declarations name types and tables, whose schemas another may
/// not use.)
fn compile_once(ctx: &ExecCtx, f: &Function) -> Result<()> {
    let cat = ctx.catalog();
    let path: Vec<&str> =
        ctx.search_path.iter().map(|s| if s.starts_with("pg_temp_") && cat.schema_unchecked(s).is_none() { "pg_temp" } else { s.as_str() }).collect();
    let args: Vec<u32> = f.args.iter().map(|(_, t)| t.oid()).collect();
    let role = ctx.sess.current_role(&cat);
    let clean = format!("{}#{}#{role}#{}#{args:?}#{path:?}#{:?}#{}", ctx.sess.db.instance, cat.version, f.oid, crate::sql::scs::opts(), f.body);
    drop(cat);
    if COMPILED_CLEAN.get(&clean).is_none() && !compile_spec_warned(ctx, f, false)? {
        let bytes = clean.len() + 64;
        COMPILED_CLEAN.insert(clean, (), bytes);
    }
    Ok(())
}

/// Every type `b` and the blocks in it declare (of `t[]` the `t`).
fn block_types(b: &Block, f: &mut dyn FnMut(&TypeSpec)) {
    fn one(mut t: &TypeSpec, f: &mut dyn FnMut(&TypeSpec)) {
        while let TypeSpec::ArrayOf(inner) = t {
            t = inner;
        }
        f(t);
    }
    fn stmts(list: &[Stmt], f: &mut dyn FnMut(&TypeSpec)) {
        for s in list {
            match &s.kind {
                StmtKind::Block(b) => block_types(b, f),
                StmtKind::If { branches: arms, else_ } | StmtKind::Case { whens: arms, else_, .. } => {
                    arms.iter().for_each(|(_, body)| stmts(body, f));
                    stmts(else_.as_deref().unwrap_or_default(), f);
                }
                StmtKind::Loop { body, .. }
                | StmtKind::While { body, .. }
                | StmtKind::ForInt { body, .. }
                | StmtKind::ForQuery { body, .. }
                | StmtKind::ForEach { body, .. }
                | StmtKind::ForCursor { body, .. } => stmts(body, f),
                _ => {}
            }
        }
    }
    for d in &b.decls {
        match &d.kind {
            DeclKind::Var { ty, .. } => one(ty, f),
            DeclKind::Cursor { args, .. } => args.iter().for_each(|(_, t)| one(t, f)),
            DeclKind::Alias(_) => {}
        }
    }
    stmts(&b.body, f);
    b.handlers.iter().for_each(|h| stmts(&h.body, f));
}
