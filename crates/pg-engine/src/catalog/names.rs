//! Name ↔ oid resolution for the reg* types (`'users'::regclass`, `oid::regtype`).

use super::system::SysTable;
use super::{Catalog, PG_CATALOG_OID, quote_ident};
use crate::error::{Error, Result, code};
use crate::sql::func::{monitor::INFORMATION_SCHEMA_FUNCS, registry};
use crate::types::DataType;
use crate::types::text::NameResolver;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

/// The built-in functions' names by oid (the registry's, then pg_proc's): regprocout looks
/// one up per value, so not by scanning thousands of entries.
fn builtin_names() -> &'static HashMap<u32, &'static str> {
    static M: OnceLock<HashMap<u32, &'static str>> = OnceLock::new();
    M.get_or_init(|| {
        let mut m = HashMap::new();
        for f in registry().funcs.values().flatten() {
            m.entry(f.oid).or_insert(f.name);
        }
        for p in super::system::builtin_proc_sigs() {
            m.entry(p.oid).or_insert(p.name);
        }
        m
    })
}

fn builtin_schema(name: &str) -> u32 {
    if INFORMATION_SCHEMA_FUNCS.contains(&name) {
        super::INFORMATION_SCHEMA_OID
    } else {
        PG_CATALOG_OID
    }
}

/// pg_oids::PROCS by name.
fn procs_by_name() -> &'static HashMap<&'static str, Vec<(u32, &'static [u32])>> {
    static M: OnceLock<HashMap<&'static str, Vec<(u32, &'static [u32])>>> = OnceLock::new();
    M.get_or_init(|| {
        let mut m: HashMap<&'static str, Vec<(u32, &'static [u32])>> = HashMap::new();
        for &(oid, n, args) in crate::sql::func::pg_oids::PROCS {
            m.entry(n).or_default().push((oid, args));
        }
        m
    })
}

/// The schemas `search_path` names, as the setting has them: shared, since every statement and context of
/// a session copies it (`SessionState::shared_search_path`). Nobody looks a name up through it: that takes
/// a `SearchPath`, which knows who asks.
pub type RawPath = Arc<[String]>;

/// Who looks names up.
#[derive(Clone, Copy, Debug)]
enum Asker {
    /// The engine itself, or what was bound before (a view's query, a column's default): whoever wrote it
    /// had the right then.
    Engine,
    /// The session's current role, live; and what it and the database's owner were when the path was made,
    /// for a thread that runs no statement.
    Role { role: u32, db_owner: u32 },
}

/// The schemas names are looked up in, and who asks: a name qualified with a schema is found only through
/// `namespace`, which checks USAGE on it (LookupExplicitNamespace). Every lookup of an object by the name a
/// statement gives takes one of these, and `Catalog` finds no schema by its name otherwise
/// (`schema_unchecked` says that it doesn't).
#[derive(Clone, Debug)]
pub struct SearchPath {
    schemas: RawPath,
    asker: Asker,
}

impl std::ops::Deref for SearchPath {
    type Target = [String];
    fn deref(&self) -> &[String] {
        &self.schemas
    }
}

/// (The same schemas: a plan bound by one asker is another's too, as plancache's SearchPathMatcher has it.)
impl PartialEq for SearchPath {
    #[inline]
    fn eq(&self, o: &SearchPath) -> bool {
        self.is(&o.schemas)
    }
}

/// The path of a command that waits for locks: worked out again as it takes in what others committed meanwhile, who may have
/// closed one of its schemas to the caller, or opened one (recomputeNamespacePath).
#[derive(Clone, Debug)]
pub struct LivePath {
    /// The schemas the setting names; of a path that isn't the session's, those that were open.
    raw: RawPath,
    now: SearchPath,
}

impl LivePath {
    /// `path`, that of a statement over `cat`; `set`: the session's search_path.
    pub fn new(path: &SearchPath, set: RawPath, cat: &Catalog) -> LivePath {
        let whole = match path.asker {
            Asker::Role { role, db_owner } => SearchPath::of_role(&set, cat, role, db_owner) == *path,
            Asker::Engine => false,
        };
        LivePath { raw: if whole { set } else { path.schemas.clone() }, now: path.clone() }
    }

    /// The path as the rights are in `cat`.
    pub fn over(&self, cat: &Catalog) -> LivePath {
        let now = match self.now.asker {
            Asker::Role { role, db_owner } => SearchPath::of_role(&self.raw, cat, role, db_owner),
            Asker::Engine => self.now.clone(),
        };
        LivePath { raw: self.raw.clone(), now }
    }
}

impl std::ops::Deref for LivePath {
    type Target = SearchPath;
    fn deref(&self) -> &SearchPath {
        &self.now
    }
}

impl SearchPath {
    /// Whether its schemas are `path`'s. (Mostly the same list: each statement of a loop asks.)
    #[inline]
    pub fn is(&self, path: &RawPath) -> bool {
        Arc::ptr_eq(&self.schemas, path) || self.schemas == *path
    }

    /// A path for names the engine wrote itself: nobody's rights are asked.
    pub fn engine(schemas: impl Into<RawPath>) -> SearchPath {
        SearchPath { schemas: schemas.into(), asker: Asker::Engine }
    }

    /// `raw` for `role`, less the schemas it may not use, which lookups skip (recomputeNamespacePath).
    pub fn of_role(raw: &RawPath, cat: &Catalog, role: u32, db_owner: u32) -> SearchPath {
        let usable = |s: &String| cat.schema_unchecked(s).is_none_or(|sc| may_use(cat, sc, role, || db_owner));
        let schemas = if cat.is_superuser(role) || raw.iter().all(usable) {
            raw.clone()
        } else {
            raw.iter().filter(|s| usable(s)).cloned().collect()
        };
        SearchPath { schemas, asker: Asker::Role { role, db_owner } }
    }

    /// This path without the temporary schema.
    pub fn without_temp(&self) -> SearchPath {
        SearchPath { schemas: self.schemas.iter().filter(|s| !s.starts_with("pg_temp")).cloned().collect(), asker: self.asker }
    }

    /// This path for what was bound before.
    pub fn as_bound(&self) -> SearchPath {
        SearchPath { schemas: self.schemas.clone(), asker: Asker::Engine }
    }

    /// LookupExplicitNamespace: the schema a qualified name names, if there is one; an error when the asker
    /// has no USAGE on it.
    pub fn namespace(&self, cat: &Catalog, schema: &str) -> Result<Option<u32>> {
        super::seal::by_name("schema", schema);
        let Some(sc) = cat.schema_unchecked(schema) else {
            return Ok(None);
        };
        // (`pg_temp` is the session's own.)
        if let Asker::Role { role, db_owner } = self.asker
            && schema != "pg_temp"
        {
            let role = crate::session::current::with_current(|c| c.sess.current_role(cat)).unwrap_or(role);
            let db_owner = || crate::session::current::with_current(|c| c.sess.db_owner(cat)).unwrap_or(db_owner);
            if !may_use(cat, sc, role, db_owner) {
                return Err(super::no_schema_right(schema));
            }
        }
        Ok(Some(sc.oid))
    }

    /// `namespace` of a schema that has to be there.
    pub fn namespace_oid(&self, cat: &Catalog, schema: &str) -> Result<u32> {
        self.namespace(cat, schema)?.ok_or_else(|| super::no_such_schema(schema))
    }

    /// Whether the asker may look the name `parts` up, for a caller that then goes by its last part alone.
    pub fn may_name(&self, cat: &Catalog, parts: &[String]) -> Result<()> {
        match parts {
            [.., s, _] => self.namespace(cat, s).map(|_| ()),
            _ => Ok(()),
        }
    }

    /// The schemas a name is looked up in: the one it is qualified with (none when there is no such schema),
    /// or the path's.
    pub fn schemas_for(&self, cat: &Catalog, schema: Option<&str>) -> Result<Vec<u32>> {
        Ok(match schema {
            Some(s) => self.namespace(cat, s)?.into_iter().collect(),
            None => cat.effective_path(self),
        })
    }

    /// `schemas_for` of a function or an operator, never looked for in the temporary schema unless it is named.
    pub fn routine_schemas(&self, cat: &Catalog, schema: Option<&str>) -> Result<Vec<u32>> {
        Ok(match schema {
            Some(s) => self.namespace(cat, s)?.into_iter().collect(),
            None => cat.routine_path(self),
        })
    }
}

/// USAGE on a schema (pg_namespace_aclmask_ext). In the session's own temporary schema everyone may look.
fn may_use(cat: &Catalog, sc: &super::Schema, role: u32, db_owner: impl FnOnce() -> u32) -> bool {
    use super::acl::{ObjKind, USAGE};
    // (What the role or PUBLIC holds itself, before the roles it is a member of are gathered, and those once for a
    // catalog: a call written with its schema asks several times.)
    let held = match cat.acl(ObjKind::Schema, sc.oid, 0) {
        Some(acl) => acl.iter().any(|i| (i.grantee == role || i.grantee == 0) && i.privs & USAGE != 0),
        None => sc.oid == PG_CATALOG_OID || sc.owner == role,
    };
    if held || cat.is_superuser(role) || cat.lookups.usable.read().contains(&(role, sc.oid)) {
        return true;
    }
    if super::is_session_temp_schema(&sc.name) {
        return true;
    }
    // (Without what only the database's owner has: whoever that is isn't the catalog's to say.)
    if cat.obj_mask(ObjKind::Schema, sc.oid, role, 0).0 & USAGE != 0 {
        if cat.lookups.frozen {
            cat.lookups.usable.write().insert((role, sc.oid));
        }
        return true;
    }
    cat.obj_mask(ObjKind::Schema, sc.oid, role, db_owner()).0 & USAGE != 0
}

/// The names of one catalog, seen through a search path.
struct NamesAt {
    catalog: Arc<Catalog>,
    search_path: SearchPath,
}

/// A context's names: those of the catalog it was made with, until it is bound over another
/// (`follow`: DDL of its own, or what a lock let in).
pub struct CatalogNames {
    first: NamesAt,
    /// That catalog's alone: a command's, still being edited (`over`).
    fixed: bool,
    moved: AtomicBool,
    now: RwLock<Option<NamesAt>>,
}

impl CatalogNames {
    pub fn new(catalog: Arc<Catalog>, search_path: SearchPath) -> Self {
        CatalogNames {
            first: NamesAt { catalog, search_path },
            fixed: false,
            moved: AtomicBool::new(false),
            now: RwLock::new(None),
        }
    }

    /// The names of `catalog`, whatever others commit meanwhile: what a command has made and not stored yet
    /// is in no other. (They followed the transaction's catalog as that moved on: CREATE TABLE beside
    /// another session's commit didn't find the sequence of its own serial column.)
    pub fn over(catalog: Arc<Catalog>, search_path: SearchPath) -> Self {
        CatalogNames { fixed: true, ..CatalogNames::new(catalog, search_path) }
    }

    #[inline]
    fn at<R>(&self, f: impl FnOnce(&NamesAt) -> R) -> R {
        match self.moved.load(Ordering::Acquire) {
            false => f(&self.first),
            true => f(self.now.read().as_ref().unwrap_or(&self.first)),
        }
    }
}

macro_rules! names_at {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
        impl NameResolver for CatalogNames {
            fn follow(&self, catalog: &Arc<Catalog>) {
                if self.fixed {
                    return;
                }
                *self.now.write() = Some(NamesAt { catalog: catalog.clone(), search_path: self.first.search_path.clone() });
                self.moved.store(true, Ordering::Release);
            }
            fn as_bound(&self) -> Option<Arc<dyn NameResolver>> {
                let names = self.at(|n| CatalogNames::new(n.catalog.clone(), n.search_path.as_bound()));
                Some(Arc::new(CatalogNames { fixed: self.fixed, ..names }))
            }
            $(fn $name(&self $(, $arg: $ty)*) -> $ret { self.at(|n| n.$name($($arg),*)) })*
        }
    };
}

names_at! {
    fn rel_name(oid: u32) -> Option<String>;
    fn rel_oid(name: &str) -> Result<u32>;
    fn type_name(oid: u32) -> Option<String>;
    fn type_oid(name: &str) -> Result<u32>;
    fn proc_name(oid: u32) -> Option<String>;
    fn proc_oid(name: &str) -> Result<u32>;
    fn procedure_oid(name: &str) -> Result<u32>;
    fn nsp_name(oid: u32) -> Option<String>;
    fn nsp_oid(name: &str) -> Result<u32>;
    fn role_name(oid: u32) -> Option<String>;
    fn role_oid(name: &str) -> Result<u32>;
    fn field_domain(rowtype: u32, i: usize) -> Option<u32>;
    fn array_domain_elem(array: u32) -> Option<u32>;
    fn enum_labels(oid: u32) -> Option<Vec<String>>;
    fn catalog_version() -> Option<u64>;
    fn oper_display(oid: u32, with_args: bool) -> Option<String>;
    fn opers_named(name: &str) -> Result<Vec<(u32, Option<u32>, u32)>>;
    fn proc_signature(oid: u32) -> Option<String>;
    fn ts_oid(kind: super::tsearch::TsKind, name: &str) -> Result<u32>;
    fn ts_name(kind: super::tsearch::TsKind, oid: u32) -> Option<String>;
    fn collation_oid(parts: &[String]) -> Result<Option<u32>>;
    fn collation_name(oid: u32) -> Option<String>;
}

impl NamesAt {
    /// A built-in function's name.
    fn builtin_proc_name(&self, oid: u32) -> Option<String> {
        if let Some(f) = super::Function::builtin_trigger(oid, "") {
            return Some(f.name.clone());
        }
        if let Some((_, n)) = super::ESTIMATORS.iter().find(|(o, _)| *o == oid) {
            return Some(n.to_string());
        }
        // (The registry's, else pg_proc's own name: procedure_description quotes it.)
        if let Some(n) = builtin_names().get(&oid) {
            return Some(n.to_string());
        }
        // The languages' handlers: their signature without the argument list.
        if let Some(n) = super::depend::procedure_description(&self.catalog, oid, &self.search_path)
            .and_then(|s| s.split('(').next().map(str::to_string))
        {
            return Some(n);
        }
        // Other built-ins (internal-only ones like prsd_start), by Postgres's own names.
        crate::sql::func::pg_oids::PROCS
            .iter()
            .find(|(o, _, _)| *o == oid)
            .map(|(_, n, _)| n.to_string())
    }

    /// Every function (oid, argument type oids) named by `parts`: in its schema if qualified,
    /// else in the search path's schemas, in path order.
    fn visible_procs(&self, parts: &[String]) -> Result<Vec<(u32, Vec<u32>)>> {
        let cat = &self.catalog;
        let (schemas, fname) = match parts {
            [n] => (self.search_path.schemas_for(cat, None)?, n),
            [s, n] => (self.search_path.schemas_for(cat, Some(s))?, n),
            _ => return Ok(Vec::new()),
        };
        let mut procs: Vec<(u32, u32, Vec<u32>)> = Vec::new();
        for f in cat.functions_named(fname) {
            let args = f
                .args
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    f.arg_domains
                        .get(i)
                        .copied()
                        .flatten()
                        .unwrap_or_else(|| crate::sql::func::param_oid(&a.1))
                })
                .collect();
            procs.push((f.schema, f.oid, args));
        }
        for r in cat.ranges.values().filter(|r| r.fn_oids.len() == 6) {
            let (ctor, multi) = if r.ctors.0.is_empty() {
                (&r.name, &r.multi_name)
            } else {
                (&r.ctors.0, &r.ctors.1)
            };
            let (st, rt) = (r.subtype.oid(), DataType::Range(r.range_type()));
            let sigs = [
                (ctor, vec![st, st]),
                (ctor, vec![st, st, DataType::Text.oid()]),
                (multi, vec![]),
                (multi, vec![rt.oid()]),
                (multi, vec![DataType::array_of(rt).oid()]),
            ];
            for (i, (n, args)) in sigs.into_iter().enumerate() {
                if n == fname {
                    procs.push((r.schema, r.fn_oids[i], args));
                }
            }
        }
        // A registered information_schema function has its own pg_proc OID
        // and must not also be visible through pg_catalog.
        let schema = builtin_schema(fname);
        if schemas.contains(&schema) {
            for d in registry().funcs.get(fname.as_str()).into_iter().flatten() {
                procs.push((
                    schema,
                    d.oid,
                    d.args.iter().map(crate::sql::func::param_oid).collect(),
                ));
            }
        }
        if schemas.contains(&PG_CATALOG_OID) {
            let builtin = |oid: u32, args: Vec<u32>| (PG_CATALOG_OID, oid, args);
            for d in crate::exec::agg::agg_registry().sigs(fname) {
                procs.push(builtin(
                    d.oid,
                    d.args.iter().map(crate::sql::func::param_oid).collect(),
                ));
            }
            // Internal-only built-ins (estimators, trigger functions, handlers), by Postgres's
            // own signatures.
            for (oid, args) in procs_by_name().get(fname.as_str()).into_iter().flatten() {
                if !procs.iter().any(|p| p.1 == *oid) {
                    procs.push(builtin(*oid, args.to_vec()));
                }
            }
        }
        let mut out = Vec::new();
        for s in schemas {
            out.extend(
                procs
                    .iter()
                    .filter(|p| p.0 == s)
                    .map(|p| (p.1, p.2.clone())),
            );
        }
        Ok(out)
    }
}

/// parseNameAndArgTypes: `name(type, ...)` split into the name and the argument type names.
pub fn parse_name_and_args(s: &str) -> Result<(String, Vec<String>)> {
    let syntax = |m: &str| Error::new(code::INVALID_TEXT_REPRESENTATION, m.to_string());
    let mut quoted = false;
    let open = s.char_indices().find(|&(_, c)| {
        if c == '"' {
            quoted = !quoted;
        }
        c == '(' && !quoted
    });
    let Some((open, _)) = open else {
        return Err(syntax("expected a left parenthesis"));
    };
    let rest = s[open + 1..].trim_end();
    let Some(rest) = rest.strip_suffix(')') else {
        return Err(syntax("expected a right parenthesis"));
    };
    let mut args = Vec::new();
    if !rest.trim().is_empty() {
        let (mut depth, mut quoted, mut cur) = (0, false, String::new());
        for c in rest.chars() {
            match c {
                '"' => quoted = !quoted,
                '(' | '[' if !quoted => depth += 1,
                ')' | ']' if !quoted => depth -= 1,
                ',' if !quoted && depth == 0 => {
                    args.push(std::mem::take(&mut cur));
                    continue;
                }
                _ => {}
            }
            cur.push(c);
        }
        args.push(cur);
    }
    let args: Vec<String> = args.into_iter().map(|a| a.trim().to_string()).collect();
    if args.iter().any(String::is_empty) {
        return Err(syntax("expected a type name"));
    }
    Ok((s[..open].trim().to_string(), args))
}

/// Split `a.b."C"` into identifiers, folding unquoted parts to lower case and truncating
/// overlength ones (silently, as SplitIdentifierString does).
pub fn parse_qualified(s: &str) -> Result<Vec<String>> {
    // SplitIdentifierString: a double quote starts a quoted name only at the start of one;
    // an unquoted name runs to a dot or whitespace (and is downcased).
    let bad = || Error::new(code::INVALID_NAME, "invalid name syntax");
    let mut parts = Vec::new();
    let mut chars = s.chars().peekable();
    let skip_ws = |chars: &mut std::iter::Peekable<std::str::Chars>| {
        while chars.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            chars.next();
        }
    };
    skip_ws(&mut chars);
    loop {
        let mut cur = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            loop {
                match chars.next() {
                    Some('"') if chars.peek() == Some(&'"') => {
                        chars.next();
                        cur.push('"');
                    }
                    Some('"') => break,
                    Some(c) => cur.push(c),
                    None => {
                        return Err(Error::new(
                            code::INVALID_NAME,
                            format!("invalid name syntax: {s}"),
                        ));
                    }
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == '.' || c.is_ascii_whitespace() {
                    break;
                }
                cur.push(c.to_ascii_lowercase());
                chars.next();
            }
            if cur.is_empty() {
                return Err(bad());
            }
        }
        parts.push(super::truncate_ident(&cur));
        skip_ws(&mut chars);
        match chars.next() {
            Some('.') => skip_ws(&mut chars),
            None => break,
            Some(_) => return Err(bad()),
        }
    }
    Ok(parts)
}

impl NameResolver for NamesAt {
    fn catalog_version(&self) -> Option<u64> {
        Some(self.catalog.version)
    }
    fn collation_oid(&self, parts: &[String]) -> Result<Option<u32>> {
        Ok(crate::types::collation::resolve(&self.catalog, &self.search_path, parts)?.map(|d| d.oid))
    }

    fn collation_name(&self, oid: u32) -> Option<String> {
        let d = crate::types::collation::def_by_oid(&self.catalog, oid)?;
        Some(crate::catalog::depend::collation_name_in_path(
            &self.catalog,
            &self.search_path,
            &d,
        ))
    }

    fn oper_display(&self, oid: u32, with_args: bool) -> Option<String> {
        let Some(o) = self.catalog.operators.get(&oid) else {
            // A built-in, its name hidden by a user's.
            let b = crate::sql::func::operator_by_oid(oid)?;
            let users = |o: &&Arc<super::Operator>| o.name == b.name && o.left == b.left && o.right == b.right;
            let path = self.catalog.effective_path(&self.search_path);
            let at = |s: u32| path.iter().position(|x| *x == s);
            let hidden = self.catalog.operators.values().filter(users).any(|o| at(o.schema).is_some_and(|i| at(super::PG_CATALOG_OID).is_none_or(|p| i < p)));
            if !hidden {
                return None;
            }
            let left = b.left.as_ref().map_or_else(|| "NONE".into(), DataType::display);
            return Some(if with_args { format!("pg_catalog.{}({left},{})", b.name, b.right.display()) } else { format!("pg_catalog.{}", b.name) });
        };
        Some(if with_args {
            self.catalog.operator_signature(o, &self.search_path)
        } else {
            self.catalog.operator_name(o, &self.search_path)
        })
    }

    fn opers_named(&self, name: &str) -> Result<Vec<(u32, Option<u32>, u32)>> {
        let (schema, name) = match name.rsplit_once('.') {
            Some((sc, n)) => (Some(sc.trim().trim_matches('"')), n.trim()),
            None => (None, name),
        };
        let schemas = self.search_path.schemas_for(&self.catalog, schema)?;
        let mut out: Vec<(u32, Option<u32>, u32)> = Vec::new();
        for sc in schemas {
            for o in self
                .catalog
                .operators
                .values()
                .filter(|o| o.schema == sc && o.name == name)
            {
                let sig = (o.oid, o.left.as_ref().map(|t| t.oid()), o.right.oid());
                if !out.iter().any(|x| x.1 == sig.1 && x.2 == sig.2) {
                    out.push(sig);
                }
            }
        }
        Ok(out)
    }

    fn rel_name(&self, oid: u32) -> Option<String> {
        let c = &self.catalog;
        // A renumbered relation (`Catalog::rel_oid_edits`) answers to the oid its pg_class row
        // shows; its own oid then names no pg_class row, and prints as a number.
        let e = &c.rel_oid_edits;
        let oid = match e.moved_to(true, oid) {
            Some(rel) => rel,
            None if e.shown(true, oid) != oid => return None,
            None => oid,
        };
        let (schema, name) = if let Some(t) = c.tables.get(&oid) {
            (t.schema, t.name.clone())
        } else if let Some(v) = c.views.get(&oid) {
            (v.schema, v.name.clone())
        } else if let Some(s) = c.sequences.get(&oid) {
            (s.schema, s.name.clone())
        } else if let Some(i) = c.indexes.get(&oid) {
            (
                c.index_table(i.table).map(|t| t.schema).unwrap_or(0),
                i.name.clone(),
            )
        } else if let Some(ct) = c.composite_of_rel(oid) {
            (ct.schema, ct.name.clone())
        } else if let Some((t, index)) = c.toast_owner(oid) {
            // TOAST tables: bare when their schema is on the path.
            let (ns, name) = (c.toast_schema(t), t.toast_relname(index));
            return Some(if c.effective_path(&self.search_path).contains(&ns) {
                quote_ident(&name)
            } else {
                format!("{}.{}", quote_ident(c.schema_name(ns)), quote_ident(&name))
            });
        } else if SysTable::by_oid(oid).is_none()
            && let Some(r) = super::static_rows::rows(SysTable::PgClass)
                .iter()
                .find(|r| super::static_rows::oid_at(r, 0) == oid)
        {
            // System indexes and TOAST tables: bare when the path finds them first.
            let (ns, name) = (
                super::static_rows::oid_at(r, 2),
                super::static_rows::text_at(r, 1),
            );
            let path = c.effective_path(&self.search_path);
            let shadowed = path.iter().take_while(|s| **s != ns).any(|s| {
                c.relation_in(*s, name).is_some()
            });
            return Some(if path.contains(&ns) && !shadowed {
                quote_ident(name)
            } else {
                format!("{}.{}", quote_ident(c.schema_name(ns)), quote_ident(name))
            });
        } else {
            let t = SysTable::by_oid(oid)?;
            return Some(if t.schema() == PG_CATALOG_OID {
                t.name().to_string()
            } else {
                format!("information_schema.{}", t.name())
            });
        };
        Some(c.qualified_name(schema, &name, &self.search_path))
    }

    fn rel_oid(&self, name: &str) -> Result<u32> {
        let parts = parse_qualified(name)?;
        let (schema, rel) = match parts.as_slice() {
            [r] => (None, r.as_str()),
            [s, r] => (Some(s.as_str()), r.as_str()),
            [_, s, r] => (Some(s.as_str()), r.as_str()),
            _ => {
                return Err(Error::new(
                    code::INVALID_NAME,
                    format!("improper relation name (too many dotted names): {name}"),
                ));
            }
        };
        let sch = match schema {
            Some(s) => self.search_path.namespace(&self.catalog, s)?,
            None => None,
        };
        if (schema.is_none() || sch.is_some())
            && let Some(ct) = self.catalog.composite_by_name(sch, rel, &self.search_path)
        {
            return Ok(ct.relid);
        }
        if let Some(r) = self.catalog.find(schema, rel, &self.search_path)? {
            return Ok(self.catalog.rel_oid_edits.shown(true, r.oid()));
        }
        if let Some(t) = SysTable::lookup(schema, rel, &self.search_path) {
            return Ok(t.oid());
        }
        // System indexes and TOAST tables.
        let schemas = match (schema, sch) {
            (None, _) => self.catalog.effective_path(&self.search_path),
            (Some(_), Some(s)) => vec![s],
            (Some(_), None) => Vec::new(),
        };
        let builtin = super::static_rows::rows(SysTable::PgClass);
        for s in &schemas {
            if let Some(r) = builtin.iter().find(|r| {
                super::static_rows::oid_at(r, 2) == *s && super::static_rows::text_at(r, 1) == rel
            }) {
                return Ok(super::static_rows::oid_at(r, 0));
            }
        }
        // TOAST tables of user tables: pg_toast_<table oid>[_index], or as renamed.
        if let Some((t, index)) = self.catalog.toasted().find_map(|t| {
            if !schemas.contains(&self.catalog.toast_schema(t)) {
                return None;
            }
            [false, true]
                .into_iter()
                .find(|&ix| t.toast_relname(ix) == rel)
                .map(|ix| (t, ix))
        }) {
            return Ok(t.toast + index as u32);
        }
        Err(super::no_such_relation(schema, rel))
    }

    fn type_name(&self, oid: u32) -> Option<String> {
        if let Some((schema, name, array)) = self.catalog.user_type_name(oid) {
            let n = self.catalog.qualified_type_name(schema, name, &self.search_path);
            return Some(if array { format!("{n}[]") } else { n });
        }
        if let Some(d) = self.catalog.domains.get(&oid) {
            return Some(
                self.catalog
                    .qualified_type_name(d.schema, &d.name, &self.search_path),
            );
        }
        DataType::from_oid(oid)
            .map(|t| self.catalog.qualified_builtin_type(t.display(), &self.search_path))
            .or_else(|| crate::types::oid::other_pseudo_name(oid).map(str::to_string))
            .or_else(|| super::system::builtin_type_display(oid, &self.search_path))
    }

    fn type_oid(&self, name: &str) -> Result<u32> {
        let lower = name.trim().to_ascii_lowercase();
        let (base, array) = match lower.strip_suffix("[]") {
            Some(b) => (b.trim().to_string(), true),
            None => (lower.clone(), false),
        };
        let base = base
            .strip_prefix("pg_catalog.")
            .unwrap_or(&base)
            .to_string();
        let plain = base.split('(').next().unwrap_or("").trim().to_string();
        // (The path has pg_catalog further on, and a user's type of the name before it: the parser knows which one is meant.)
        // So with a word of the grammar's that `DataType::from_name` doesn't have.
        let parsed = matches!(plain.as_str(), "float" | "dec" | "nchar")
            || !lower.starts_with("pg_catalog.")
                && self.search_path.iter().any(|s| s == "pg_catalog")
                && self.catalog.builtin_type_hidden(&plain, &self.search_path);
        if !base.contains('(')
            && !parsed
            && let Some(t) = DataType::from_name(&plain)
            && !(array && matches!(t, DataType::Array(_)))
        {
            return Ok(if array { t.array_oid() } else { t.oid() });
        }
        if !parsed && let Some(o) = crate::types::oid::other_pseudo_oid(&plain) {
            if array {
                return Err(Error::new(
                    code::UNDEFINED_OBJECT,
                    format!("could not find array type for data type {plain}"),
                ));
            }
            return Ok(o);
        }
        let array_of = |o: u32| match self.catalog.domains.get(&o) {
            Some(d) => d.array_oid,
            None => self
                .catalog
                .user_data_type(o)
                .map(|t| t.array_oid())
                .unwrap_or(0),
        };
        if !parsed && let Some(s) = self.catalog.schema_of_type_named(&plain, &self.search_path) {
            if let Some(o) = self.catalog.type_in(s, &plain) {
                if !array && self.catalog.base_types.get(&o).is_some_and(|b| b.is_shell()) {
                    return Err(Error::new(code::UNDEFINED_OBJECT, format!("type \"{lower}\" is only a shell")));
                }
                return match if array { array_of(o) } else { o } {
                    // (A shell has no array type.)
                    0 => Err(Error::new(code::UNDEFINED_OBJECT, format!("type \"{lower}\" does not exist"))),
                    o => Ok(o),
                };
            }
            let elem = self.catalog.array_in(s, &plain).filter(|_| !array);
            if let Some(o) = elem.map(array_of).filter(|&a| a != 0) {
                return Ok(o);
            }
        }
        // Qualified or quoted names: as a cast would read them (parseTypeString).
        let tn = crate::sql::binder::parse_type_string(name.trim())?;
        let (ty, domain) =
            crate::sql::binder::resolve_type_name(&self.catalog, &self.search_path, &tn)
                .map_err(|mut e| {
                    // The position is in the text parsed here, not the query.
                    e.position = None;
                    e
                })?;
        Ok(domain.unwrap_or_else(|| ty.oid()))
    }

    fn proc_signature(&self, oid: u32) -> Option<String> {
        let sig = super::depend::procedure_description(&self.catalog, oid, &self.search_path)?;
        if let Some((name, _)) = sig.split_once('(')
            && INFORMATION_SCHEMA_FUNCS.contains(&name)
            && self.procedure_oid(&sig).ok() != Some(oid)
        {
            return Some(format!("information_schema.{sig}"));
        }
        // (FunctionIsVisible: a user's function with its arguments may come first.)
        if !self.catalog.functions.contains_key(&oid)
            && let Some((name, args)) = sig.split_once('(')
            && !name.contains('.')
        {
            let path = self.catalog.routine_path(&self.search_path);
            let first = path.iter().find(|s| {
                **s == super::PG_CATALOG_OID
                    || self.catalog.functions_named(name).any(|f| {
                        f.schema == **s && self.catalog.param_type_names(f, &self.search_path).join(",") == args.trim_end_matches(')')
                    })
            });
            if first.is_some_and(|s| *s != super::PG_CATALOG_OID) {
                return Some(format!("pg_catalog.{sig}"));
            }
        }
        Some(sig)
    }

    /// regprocout: the name alone if regprocin would find just this function by it, else
    /// schema-qualified.
    fn proc_name(&self, oid: u32) -> Option<String> {
        let range = self.catalog.ranges.values().find_map(|r| {
            let i = r.fn_oids.iter().position(|o| *o == oid)?;
            let (ctor, multi) = if r.ctors.0.is_empty() {
                (&r.name, &r.multi_name)
            } else {
                (&r.ctors.0, &r.ctors.1)
            };
            Some((r.schema, if i < 2 { ctor.clone() } else { multi.clone() }))
        });
        let (schema, name) = match self.catalog.functions.get(&oid) {
            Some(f) => (f.schema, f.name.clone()),
            None if range.is_some() => range?,
            None => {
                let name = self.builtin_proc_name(oid)?;
                (builtin_schema(&name), name)
            }
        };
        if self.proc_oid(&quote_ident(&name)).ok() == Some(oid) {
            return Some(quote_ident(&name));
        }
        Some(format!(
            "{}.{}",
            quote_ident(self.catalog.schema_name(schema)),
            quote_ident(&name)
        ))
    }

    /// regprocin: a function by name alone, which must be unique.
    fn proc_oid(&self, name: &str) -> Result<u32> {
        let none = || {
            Error::new(
                code::UNDEFINED_FUNCTION,
                format!("function \"{}\" does not exist", name.trim()),
            )
        };
        let parts = parse_qualified(name).map_err(|_| none())?;
        let mut found: Vec<(u32, Vec<u32>)> = Vec::new();
        for (oid, args) in self.visible_procs(&parts)? {
            // A function shadows another of the same signature later in the path.
            if !found.iter().any(|f| f.1 == args) {
                found.push((oid, args));
            }
        }
        match found.as_slice() {
            [] => Err(none()),
            [(oid, _)] => Ok(*oid),
            _ => Err(Error::new(
                code::AMBIGUOUS_FUNCTION,
                format!("more than one function named \"{}\"", name.trim()),
            )),
        }
    }

    /// regprocedurein: `name(argtypes)`, matching the argument types exactly.
    fn procedure_oid(&self, name: &str) -> Result<u32> {
        let (fname, args) = parse_name_and_args(name)?;
        let mut want = Vec::new();
        for a in &args {
            want.push(self.type_oid(a)?);
        }
        let none = || {
            Error::new(
                code::UNDEFINED_FUNCTION,
                format!("function \"{}\" does not exist", name.trim()),
            )
        };
        let parts = parse_qualified(&fname).map_err(|_| none())?;
        self.visible_procs(&parts)?
            .into_iter()
            .find(|(_, a)| *a == want)
            .map(|(oid, _)| oid)
            .ok_or_else(none)
    }

    fn nsp_name(&self, oid: u32) -> Option<String> {
        self.catalog.schemas.get(&oid).map(|s| quote_ident(&s.name))
    }

    fn nsp_oid(&self, name: &str) -> Result<u32> {
        let parts = parse_qualified(name)?;
        if parts.len() != 1 {
            return Err(Error::new(code::INVALID_NAME, "invalid name syntax"));
        }
        // (get_namespace_oid: a schema's name is no secret.)
        self.catalog.schema_unchecked(&parts[0]).map(|s| s.oid).ok_or_else(|| super::no_such_schema(&parts[0]))
    }

    fn role_name(&self, oid: u32) -> Option<String> {
        self.catalog.roles.get(&oid).map(|r| quote_ident(&r.name))
    }

    fn role_oid(&self, name: &str) -> Result<u32> {
        let parts = parse_qualified(name)?;
        if parts.len() != 1 {
            return Err(Error::new(code::INVALID_NAME, "invalid name syntax"));
        }
        self.catalog
            .role_by_name(&parts[0])
            .map(|r| r.oid)
            .ok_or_else(|| {
                Error::new(
                    code::UNDEFINED_OBJECT,
                    format!("role \"{}\" does not exist", parts[0]),
                )
            })
    }

    fn ts_oid(&self, kind: super::tsearch::TsKind, name: &str) -> Result<u32> {
        self.catalog.ts_lookup_text(kind, name, &self.search_path)
    }

    fn ts_name(&self, kind: super::tsearch::TsKind, oid: u32) -> Option<String> {
        self.catalog.ts_display(kind, oid, &self.search_path)
    }

    fn type_order(&self, ty: &crate::types::DataType) -> Option<Arc<crate::types::collation::Collation>> {
        crate::types::collation::for_type(&self.catalog, ty)
    }
    fn enum_labels(&self, oid: u32) -> Option<Vec<String>> {
        self.catalog.enums.get(&oid).map(|e| e.labels.clone())
    }

    fn array_domain_elem(&self, array: u32) -> Option<u32> {
        match self.catalog.domain_type(array)? {
            (d, true) => Some(d.oid),
            _ => None,
        }
    }

    fn field_domain(&self, rowtype: u32, i: usize) -> Option<u32> {
        let cat = &self.catalog;
        if let Some(ct) = cat.composites.get(&rowtype) {
            let (name, _) = ct.fields.get(i)?;
            return cat.composite_domains.get(&rowtype)?.get(name).copied();
        }
        let t = cat.tables.values().find(|t| t.rowtype == rowtype)?;
        t.columns.iter().filter(|c| !c.dropped).nth(i)?.domain
    }
}

#[cfg(test)]
mod over_tests {
    use super::*;

    /// Names over a catalog a command is editing don't follow the transaction's, which others' commits move on.
    #[test]
    fn names_over_an_edited_catalog_stay_with_it() {
        let (mut edited, mut other) = (Catalog::default(), Catalog::default());
        (edited.version, other.version) = (1, 2);
        let (edited, other) = (Arc::new(edited), Arc::new(other));
        let path = SearchPath::engine(Vec::<String>::new());
        let (of, over) = (CatalogNames::new(edited.clone(), path.clone()), CatalogNames::over(edited, path));
        of.follow(&other);
        over.follow(&other);
        assert_eq!((of.catalog_version(), over.catalog_version()), (Some(2), Some(1)));
    }
}
