//! CREATE / ALTER / DROP EXTENSION for the extensions whose scripts the engine runs
//! (`crate::ext`), as extension.c does: the version to install and the update path to it,
//! required extensions (CASCADE), the scripts run with PostgreSQL's settings, and the objects
//! they create recorded as the extension's members (pg_depend deptype 'e').

use super::Ddl;
use super::rights::{Checked, Done, Droppable};
use crate::catalog::depend::*;
use crate::catalog::{Catalog, ExtensionInfo, FIRST_USER_OID, PG_CATALOG_OID, quote_ident};
use crate::error::{Error, Frame, Result, code};
use crate::ext::{self, Control};
use crate::sql::binder::ast::{const_str, inner, names};
use pg_query::NodeEnum;
use pg_query::protobuf as pb;
use std::collections::BTreeSet;
use std::sync::Arc;

thread_local! {
    /// The extension whose script is running (`CurrentExtensionObject`), 0 when none.
    static CREATING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The extension whose script is running on this thread (`creating_extension`), if any.
pub(crate) fn creating_extension() -> Option<u32> {
    let e = CREATING.get();
    (e != 0).then_some(e)
}

pub(crate) fn unsettled(out: &mut Vec<&'static str>) {
    if CREATING.get() != 0 {
        out.push("ddl::CREATING_EXTENSION");
    }
}

/// Every object of the catalog that can be an extension's member, by (class, oid): what
/// `recordDependencyOnCurrentExtension` is called for (not array types, a table's row
/// type, indexes, constraints, triggers, rules or defaults).
pub(crate) fn member_candidates(cat: &Catalog) -> BTreeSet<(u32, u32)> {
    let mut out = BTreeSet::new();
    let user = |o: &u32| *o >= FIRST_USER_OID;
    out.extend(cat.functions.keys().filter(|o| user(o)).map(|o| (PROC, *o)));
    for (o, s) in &cat.schemas {
        if user(o) && !s.name.starts_with("pg_temp") && !s.name.starts_with("pg_toast_temp") {
            out.insert((NAMESPACE, *o));
        }
    }
    for set in [
        cat.base_types.keys().copied().collect::<Vec<_>>(),
        cat.enums.keys().copied().collect(),
        cat.domains.keys().copied().collect(),
        cat.composites.keys().copied().collect(),
        cat.ranges.keys().copied().collect(),
    ] {
        out.extend(set.into_iter().filter(user).map(|o| (TYPE, o)));
    }
    // (A base type's implicit array type is a member too: GenerateTypeDependencies records
    // dependent types' membership.)
    out.extend(cat.base_types.values().map(|d| d.ty.array_oid).filter(|o| user(o)).map(|o| (TYPE, o)));
    out.extend(cat.tables.keys().filter(|o| user(o)).map(|o| (REL, *o)));
    out.extend(cat.views.keys().filter(|o| user(o)).map(|o| (REL, *o)));
    out.extend(cat.sequences.keys().filter(|o| user(o)).map(|o| (REL, *o)));
    out.extend(cat.operators.keys().filter(|o| user(o)).map(|o| (OPERATOR, *o)));
    out.extend(cat.opclasses.keys().filter(|o| user(o)).map(|o| (OPCLASS, *o)));
    out.extend(cat.opfamilies.keys().filter(|o| user(o)).map(|o| (OPFAMILY, *o)));
    out.extend(cat.casts.keys().filter(|o| user(o)).map(|o| (CAST, *o)));
    out.extend(cat.access_methods.keys().filter(|o| user(o)).map(|o| (AM, *o)));
    out.extend(cat.collations.keys().filter(|o| user(o)).map(|o| (COLLATION, *o)));
    out.extend(cat.conversions.keys().filter(|o| user(o)).map(|o| (CONVERSION, *o)));
    out.extend(cat.languages.keys().filter(|o| user(o)).map(|o| (LANGUAGE, *o)));
    out.extend(cat.transforms.keys().filter(|o| user(o)).map(|o| (TRANSFORM, *o)));
    out.extend(cat.fdws.keys().filter(|o| user(o)).map(|o| (FDW, *o)));
    out.extend(cat.servers.keys().filter(|o| user(o)).map(|o| (SERVER, *o)));
    out.extend(cat.event_triggers.keys().filter(|o| user(o)).map(|o| (EVENT_TRIGGER, *o)));
    out.extend(cat.ts_dicts.keys().filter(|o| user(o)).map(|o| (TSDICT, *o)));
    out.extend(cat.ts_templates.keys().filter(|o| user(o)).map(|o| (TSTEMPLATE, *o)));
    out.extend(cat.ts_parsers.keys().filter(|o| user(o)).map(|o| (TSPARSER, *o)));
    out.extend(cat.ts_configs.keys().filter(|o| user(o)).map(|o| (TSCONFIG, *o)));
    out
}

/// Whether member `m` still exists, `live` being `member_candidates(cat)`. (A relation's row type is one only by
/// ALTER EXTENSION ... ADD TYPE: a script's relations are members without theirs.)
fn member_exists(cat: &Catalog, live: &BTreeSet<(u32, u32)>, m: &(u32, u32)) -> bool {
    live.contains(m) || m.0 == TYPE && cat.rel_rowtype(m.1).is_some()
}

/// Forget members (and configuration tables) that no longer exist.
pub(crate) fn prune_members(cat: &mut Catalog) {
    if cat.extension_info.is_empty() {
        return;
    }
    let live = member_candidates(cat);
    let exts: BTreeSet<u32> = cat.extensions.iter().map(|e| e.0).collect();
    let mut infos = std::mem::take(&mut cat.extension_info);
    infos.retain(|o, _| exts.contains(o));
    for info in infos.values_mut() {
        info.members.retain(|m| member_exists(cat, &live, m));
        info.config.retain(|(t, _)| live.contains(&(REL, *t)));
    }
    cat.extension_info = infos;
}

/// The extension `(class, oid)` is a member of.
pub(crate) fn owning_extension(cat: &Catalog, obj: (u32, u32)) -> Option<u32> {
    cat.extension_info
        .iter()
        .find(|(_, i)| i.members.contains(&obj))
        .map(|(o, _)| *o)
}

/// The system catalog or view `rv` names: "table" or "view".
fn system_relation(cat: &Catalog, rv: &pb::RangeVar) -> Option<&'static str> {
    use crate::catalog::static_rows::{oid_at, rows, text_at};
    let ns = if rv.schemaname.is_empty() { PG_CATALOG_OID } else { cat.schema_unchecked(&rv.schemaname)?.oid };
    let class = rows(crate::catalog::system::SysTable::PgClass);
    let r = class.iter().find(|r| oid_at(r, 2) == ns && text_at(r, 1) == rv.relname)?;
    Some(if matches!(r.get(17), Some(crate::types::Value::Char(b'v'))) { "view" } else { "table" })
}

/// The text of `defname`'s argument (`defGetString`).
fn def_string(d: &pb::DefElem) -> Option<String> {
    let arg = d.arg.as_deref()?;
    match inner(arg) {
        Some(NodeEnum::String(s)) => Some(s.sval.clone()),
        Some(NodeEnum::TypeName(t)) => Some(names(&t.names).join(".")),
        Some(NodeEnum::Integer(i)) => Some(i.ival.to_string()),
        Some(NodeEnum::Boolean(b)) => Some(if b.boolval { "true" } else { "false" }.into()),
        _ => const_str(arg),
    }
}

impl Ddl<'_, '_> {
    /// The oid of installed extension `name`.
    fn extension_oid(&self, name: &str) -> Option<u32> {
        if name == "plpgsql" {
            return Some(PLPGSQL_EXT);
        }
        self.cat.extensions.iter().find(|e| e.1 == name).map(|e| e.0)
    }

    /// CREATE EXTENSION (`CreateExtension`).
    pub(super) fn create_extension_script(&mut self, s: &pb::CreateExtensionStmt) -> Result<String> {
        let name = s.extname.clone();
        ext::check_extension_name(&name)?;
        if self.extension_oid(&name).is_some() {
            if s.if_not_exists {
                self.notice_code(
                    code::DUPLICATE_OBJECT,
                    format!("extension \"{name}\" already exists, skipping"),
                );
                return Ok("CREATE EXTENSION".into());
            }
            return Err(Error::new(code::DUPLICATE_OBJECT, format!("extension \"{name}\" already exists")));
        }
        if creating_extension().is_some() {
            return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "nested CREATE EXTENSION is not supported"));
        }
        let (mut schema, mut version, mut cascade) = (None, None, None);
        for o in &s.options {
            let Some(NodeEnum::DefElem(d)) = inner(o) else {
                continue;
            };
            let slot = match d.defname.as_str() {
                "schema" => &mut schema,
                "new_version" => &mut version,
                "cascade" => &mut cascade,
                other => return Err(crate::error::internal(format!("unrecognized option: {other}"))),
            };
            if slot.is_some() {
                return Err(crate::sql::binder::ast::with_pos(
                    Error::new(code::SYNTAX_ERROR, "conflicting or redundant options"),
                    d.location,
                ));
            }
            *slot = Some(def_string(d).unwrap_or_default());
        }
        let cascade = cascade.is_some_and(|c| c != "false" && c != "0");
        self.create_extension_internal(&name, schema.as_deref(), version, cascade, &[], true)?;
        Ok("CREATE EXTENSION".into())
    }

    /// `CreateExtensionInternal`: install `name` (and, with `cascade`, what it requires).
    fn create_extension_internal(
        &mut self,
        name: &str,
        schema_name: Option<&str>,
        version: Option<String>,
        cascade: bool,
        parents: &[String],
        is_create: bool,
    ) -> Result<u32> {
        let pcontrol = ext::control(name).ok_or_else(|| ext::not_available(name))?;
        let version = match version.or_else(|| pcontrol.default_version.clone()) {
            Some(v) => v,
            None => {
                return Err(Error::new(code::INVALID_PARAMETER_VALUE, "version to install must be specified"));
            }
        };
        ext::check_version_name(&version)?;
        // The script installing that version, or the best one to start from and the updates
        // after it.
        let (version, updates) = if ext::script(name, None, &version).is_some() {
            (version, Vec::new())
        } else {
            let mut g = ext::version_graph(name);
            let target = ext::version_index(&mut g, &version);
            match ext::install_path(&g, target) {
                Some((start, path)) => (g[start].name.clone(), path),
                None => {
                    return Err(Error::new(
                        code::INVALID_PARAMETER_VALUE,
                        format!(
                            "extension \"{name}\" has no installation script nor update path for version \"{version}\""
                        ),
                    ));
                }
            }
        };
        let control = pcontrol;
        // The schema: as given (it must exist), the control file's (made if missing), or the
        // first of the search path.
        let mut schema_oid = match schema_name {
            Some(s) => Some(self.schema_named(s)?),
            None => None,
        };
        let schema = if let Some(cs) = &control.schema {
            if schema_name.is_some_and(|s| s != cs) && !cascade {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    format!("extension \"{}\" must be installed in schema \"{cs}\"", control.name),
                ));
            }
            schema_oid = match self.cat.schema_unchecked(cs) {
                Some(sc) => Some(sc.oid),
                None => {
                    let stmt = pb::CreateSchemaStmt {
                        schemaname: cs.clone(),
                        ..Default::default()
                    };
                    self.create_schema(&stmt)?;
                    Some(self.schema_named(cs)?)
                }
            };
            cs.clone()
        } else {
            match schema_oid {
                Some(o) => self.cat.schema_name(o).to_string(),
                None => {
                    let o = self.default_schema().map_err(|_| {
                        Error::new(code::UNDEFINED_SCHEMA, "no schema has been selected to create in")
                    })?;
                    schema_oid = Some(o);
                    self.cat.schema_name(o).to_string()
                }
            }
        };
        let schema_oid = schema_oid.unwrap_or(PG_CATALOG_OID);
        // Prerequisites, installed first with CASCADE.
        let mut required = Vec::new();
        let mut required_schemas = Vec::new();
        for req in &control.requires {
            let r = self.required_extension(req, name, schema_name, cascade, parents, is_create)?;
            let rs = self.cat.extensions.iter().find(|e| e.0 == r).map_or(PG_CATALOG_OID, |e| e.2);
            required.push(r);
            required_schemas.push((req.clone(), self.cat.schema_name(rs).to_string()));
        }
        // InsertExtensionTuple, and the control file's comment.
        let oid = self.cat.alloc_oid();
        self.cat
            .extensions
            .push((oid, name.to_string(), schema_oid, version.clone()));
        self.cat.extension_info.insert(
            oid,
            ExtensionInfo {
                owner: self.ctx.current_user(),
                relocatable: control.relocatable,
                config: Vec::new(),
                members: Vec::new(),
                requires: required,
            },
        );
        if let Some(c) = &control.comment {
            self.cat.set_comment(oid, 0, c.clone());
        }
        self.save()?;
        self.execute_extension_script(oid, control, None, &version, &required_schemas, &schema)?;
        self.apply_extension_updates(oid, control, &version, &updates, schema_name, cascade, is_create)?;
        Ok(oid)
    }

    /// `get_required_extension`.
    fn required_extension(
        &mut self,
        req: &str,
        name: &str,
        orig_schema: Option<&str>,
        cascade: bool,
        parents: &[String],
        is_create: bool,
    ) -> Result<u32> {
        if let Some(o) = self.extension_oid(req) {
            return Ok(o);
        }
        if !cascade {
            let mut e = Error::new(code::UNDEFINED_OBJECT, format!("required extension \"{req}\" is not installed"));
            if is_create {
                e = e.hint("Use CREATE EXTENSION ... CASCADE to install required extensions too.");
            }
            return Err(e);
        }
        ext::check_extension_name(req)?;
        if parents.iter().any(|p| p == req) {
            return Err(Error::new(
                code::INVALID_RECURSION,
                format!("cyclic dependency detected between extensions \"{req}\" and \"{name}\""),
            ));
        }
        self.notice(format!("installing required extension \"{req}\""));
        let mut parents = parents.to_vec();
        parents.push(name.to_string());
        self.create_extension_internal(req, orig_schema, None, cascade, &parents, is_create)
    }

    /// `ApplyExtensionUpdates`: run each update script in turn, the pg_extension row moving
    /// to its version first.
    fn apply_extension_updates(
        &mut self,
        oid: u32,
        control: &Control,
        initial: &str,
        updates: &[String],
        orig_schema: Option<&str>,
        cascade: bool,
        is_create: bool,
    ) -> Result<()> {
        let mut old = initial.to_string();
        for v in updates {
            let (schema_oid, name) = {
                let e = self
                    .cat
                    .extensions
                    .iter_mut()
                    .find(|e| e.0 == oid)
                    .ok_or_else(|| crate::error::internal("extension disappeared"))?;
                e.3 = v.clone();
                (e.2, e.1.clone())
            };
            if let Some(info) = self.cat.extension_info.get_mut(&oid) {
                info.relocatable = control.relocatable;
            }
            let mut required = Vec::new();
            let mut required_schemas = Vec::new();
            for req in &control.requires {
                let r = self.required_extension(req, &name, orig_schema, cascade, &[], is_create)?;
                let rs = self.cat.extensions.iter().find(|e| e.0 == r).map_or(PG_CATALOG_OID, |e| e.2);
                required.push(r);
                required_schemas.push((req.clone(), self.cat.schema_name(rs).to_string()));
            }
            if let Some(info) = self.cat.extension_info.get_mut(&oid) {
                info.requires = required;
            }
            self.save()?;
            let schema = self.cat.schema_name(schema_oid).to_string();
            self.execute_extension_script(oid, control, Some(&old), v, &required_schemas, &schema)?;
            old = v.clone();
        }
        Ok(())
    }

    /// `execute_extension_script`: the install script of `version` (or the update from
    /// `from`) with PostgreSQL's substitutions, run statement by statement with
    /// client_min_messages at least WARNING, check_function_bodies off and the search path
    /// set to the extension's schema (and its prerequisites'), the objects it creates
    /// becoming the extension's members.
    fn execute_extension_script(
        &mut self,
        ext_oid: u32,
        control: &Control,
        from: Option<&str>,
        version: &str,
        required_schemas: &[(String, String)],
        schema: &str,
    ) -> Result<()> {
        // A non-superuser runs a trusted extension's script as the bootstrap superuser.
        let mut switch = false;
        if control.superuser && !self.is_superuser() {
            if control.trusted && self.require_database_priv(crate::catalog::acl::CREATE).is_ok() {
                switch = true;
            } else {
                let (what, hint) = if from.is_none() { ("create", "create") } else { ("update", "update") };
                return Err(Error::new(
                    code::INSUFFICIENT_PRIVILEGE,
                    format!("permission denied to {what} extension \"{}\"", control.name),
                )
                .hint(if control.trusted {
                    format!("Must have CREATE privilege on current database to {hint} this extension.")
                } else {
                    format!("Must be superuser to {hint} this extension.")
                }));
            }
        }
        let Some((file, text)) = ext::script(&control.name, from, version) else {
            let f = match from {
                Some(f) => format!("{}--{f}--{version}.sql", control.name),
                None => format!("{}--{version}.sql", control.name),
            };
            return Err(Error::new(
                code::UNDEFINED_FILE,
                format!("could not open file \"/usr/local/share/postgresql/extension/{f}\" for reading: No such file or directory"),
            ));
        };
        let sql = self.script_text(text, control, required_schemas, schema);
        // The settings the script runs with, as a function's SET options hold.
        let settings = &self.ctx.sess.settings;
        let level = settings.borrow_mut().push_nest();
        struct Pop<'a>(&'a std::cell::RefCell<crate::session::settings::Settings>, usize);
        impl Drop for Pop<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().pop_nest(self.1);
            }
        }
        let _pop = Pop(settings, level);
        {
            let mut st = settings.borrow_mut();
            let verbose = !matches!(st.get_str("client_min_messages"), Some("warning" | "error"));
            if verbose {
                st.set_saved("client_min_messages", "warning", false)?;
            }
            if st.get_str("check_function_bodies") != Some("off") {
                st.set_saved("check_function_bodies", "off", false)?;
            }
            let mut path = quote_ident(schema);
            for (_, rs) in required_schemas {
                if rs != "pg_catalog" {
                    path.push_str(", ");
                    path.push_str(&quote_ident(rs));
                }
            }
            path.push_str(", pg_temp");
            st.set_saved("search_path", &path, false)?;
        }
        let definer = &self.ctx.sess.definer;
        if switch {
            definer.borrow_mut().push(crate::catalog::BOOTSTRAP_SUPERUSER_OID);
        }
        struct Undefine<'a>(Option<&'a std::cell::RefCell<Vec<u32>>>);
        impl Drop for Undefine<'_> {
            fn drop(&mut self) {
                if let Some(d) = self.0 {
                    d.borrow_mut().pop();
                }
            }
        }
        let _undefine = Undefine(switch.then_some(definer));
        let _creating = crate::scoped::set(&CREATING, ext_oid, "ddl::CREATING_EXTENSION");
        self.run_script(ext_oid, &file, &sql)?;
        self.reload_catalog();
        Ok(())
    }

    /// The script with `\echo` lines emptied and `@extowner@`, `@extschema@` (of a
    /// non-relocatable extension), `@extschema:name@` and `MODULE_PATHNAME` replaced.
    fn script_text(&self, text: &str, control: &Control, required_schemas: &[(String, String)], schema: &str) -> String {
        let mut sql: String = text
            .split_inclusive('\n')
            .map(|l| if l.starts_with("\\echo") { if l.ends_with('\n') { "\n" } else { "" } } else { l })
            .collect();
        if sql.contains("@extowner@") {
            let me = self.ctx.current_user();
            let owner = self.cat.roles.get(&me).map(|r| r.name.clone()).unwrap_or_default();
            sql = sql.replace("@extowner@", &quote_ident(&owner));
        }
        if !control.relocatable {
            sql = sql.replace("@extschema@", &quote_ident(schema));
        }
        for (req, rs) in required_schemas {
            sql = sql.replace(&format!("@extschema:{req}@"), &quote_ident(rs));
        }
        if let Some(m) = &control.module_pathname {
            sql = sql.replace("MODULE_PATHNAME", m);
        }
        sql
    }

    /// `execute_sql_string`: each statement of a script run in turn (queries' rows thrown
    /// away), what it creates joining extension `ext_oid`. Errors and notices name the
    /// statement and the line it is near.
    fn run_script(&mut self, ext_oid: u32, file: &str, sql: &str) -> Result<()> {
        let stmts = crate::sql::parse::parse(sql)?;
        for raw in &stmts {
            let Some(node) = raw.stmt.as_deref().and_then(|n| n.node.as_ref()) else {
                continue;
            };
            let start = raw.stmt_location.max(0) as usize;
            let end = if raw.stmt_len > 0 {
                (start + raw.stmt_len as usize).min(sql.len())
            } else {
                sql.len()
            };
            let lead = sql[start..end].len() - sql[start..end].trim_start().len();
            let text = sql[start..end].trim();
            let line = 1 + sql[..start + lead].matches('\n').count();
            if let NodeEnum::TransactionStmt(_) = node {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    "transaction control statements are not allowed within an extension script",
                ));
            }
            let state = || {
                let txn = self.ctx.txn.borrow();
                (txn.catalog(), txn.catalog_base())
            };
            let (before, taken_in) = state();
            let before = member_candidates(&before);
            let sess = self.ctx.sess;
            sess.framed(Frame::Text(format!("extension script file \"{file}\", near line {line}")), |_| {
                sess.framed(
                    Frame::Query {
                        kind: "SQL statement",
                        text: text.to_string(),
                        shift: -((start + lead) as isize),
                    },
                    |_| self.run_script_statement(node, sql),
                )
            })?;
            // What the statement created is the extension's: what wasn't there before it and isn't
            // committed. (The transaction's catalog takes in what other sessions commit at every
            // statement and lock, `Txn::follow`: their new objects are in `after` too. They became
            // members, and DROP EXTENSION dropped other sessions' tables. What was taken in is in
            // the base, what this transaction made is not.)
            let (from, base) = state();
            let mut cat = (*from).clone();
            let after = member_candidates(&cat);
            let version = |c: &Option<Arc<Catalog>>| c.as_ref().map(|c| c.version);
            let theirs = match &base {
                Some(b) if version(&base) != version(&taken_in) => member_candidates(b),
                _ => BTreeSet::new(),
            };
            let info = cat.extension_info.entry(ext_oid).or_default();
            for m in after.difference(&before).filter(|m| !theirs.contains(m)) {
                if !info.members.contains(m) {
                    info.members.push(*m);
                }
            }
            info.members.retain(|m| member_exists(&from, &after, m));
            self.ctx.txn.borrow_mut().set_catalog_from(cat, &from)?;
        }
        Ok(())
    }

    fn run_script_statement(&self, node: &NodeEnum, sql: &str) -> Result<()> {
        let ctx = self.ctx.refreshed();
        let r = match node {
            // (Superuser DML on pg_depend, as the session runs it.)
            NodeEnum::UpdateStmt(u) if super::catalog_dml::is_pg_depend_update(u) => {
                super::catalog_dml::pg_depend_dml(&ctx, node).map(|_| ())
            }
            NodeEnum::DeleteStmt(d) if super::catalog_dml::is_pg_depend_delete(d) => {
                super::catalog_dml::pg_depend_dml(&ctx, node).map(|_| ())
            }
            NodeEnum::InsertStmt(i) if super::catalog_dml::is_pg_depend_insert(i) => {
                super::catalog_dml::pg_depend_dml(&ctx, node).map(|_| ())
            }
            NodeEnum::SelectStmt(_)
            | NodeEnum::InsertStmt(_)
            | NodeEnum::UpdateStmt(_)
            | NodeEnum::DeleteStmt(_)
            | NodeEnum::MergeStmt(_)
                if !matches!(node, NodeEnum::UpdateStmt(u) if super::catalog_dml::is_pg_class_update(u)) =>
            {
                let node = pb::Node { node: Some(node.clone()) };
                let bind = |ctx: &crate::exec::ExecCtx| crate::sql::binder::Binder::new(ctx, Vec::new()).bind_statement(&node);
                let bq = crate::sql::binder::perms::locked(&ctx, bind(&ctx)?, |b| &b.perms, bind)?;
                crate::sql::binder::perms::check(&bq.perms, &ctx)?;
                let plan = Arc::new(bq.plan);
                ctx.new_statement(|| crate::exec::collect(&plan, &ctx, None)).map(|_| ())
            }
            // (An update script's DO block: ProcessUtility runs it, atomically.)
            NodeEnum::DoStmt(d) => {
                let body = crate::plpgsql::do_body(d)?;
                crate::plpgsql::run_do(&ctx, &body, true)
            }
            n => super::run_nested(|| super::execute(&ctx, n, sql)).map(|_| ()),
        };
        self.ctx
            .notices
            .borrow_mut()
            .extend(ctx.notices.borrow_mut().drain(..));
        r
    }

    /// ALTER EXTENSION ... UPDATE [TO version] (`ExecAlterExtensionStmt`).
    pub(super) fn alter_extension(&mut self, s: &pb::AlterExtensionStmt) -> Result<String> {
        if creating_extension().is_some() {
            return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "nested ALTER EXTENSION is not supported"));
        }
        let Some((oid, _, _, old)) = self.cat.extensions.iter().find(|e| e.1 == s.extname).cloned() else {
            return Err(Error::new(code::UNDEFINED_OBJECT, format!("extension \"{}\" does not exist", s.extname)));
        };
        let owner = self.cat.extension_info.get(&oid).map_or(crate::catalog::BOOTSTRAP_SUPERUSER_OID, |i| i.owner);
        self.require_owner(owner, "extension", &s.extname)?;
        let control = ext::control(&s.extname).ok_or_else(|| ext::not_available(&s.extname))?;
        let mut new_version = None;
        for o in &s.options {
            let Some(NodeEnum::DefElem(d)) = inner(o) else {
                continue;
            };
            if d.defname != "new_version" {
                return Err(crate::error::internal(format!("unrecognized option: {}", d.defname)));
            }
            if new_version.is_some() {
                return Err(crate::sql::binder::ast::with_pos(
                    Error::new(code::SYNTAX_ERROR, "conflicting or redundant options"),
                    d.location,
                ));
            }
            new_version = Some(def_string(d));
        }
        let version = match new_version.flatten().or_else(|| control.default_version.clone()) {
            Some(v) => v,
            None => {
                return Err(Error::new(code::INVALID_PARAMETER_VALUE, "version to install must be specified"));
            }
        };
        ext::check_version_name(&version)?;
        if version == old {
            self.notice(format!("version \"{version}\" of extension \"{}\" is already installed", s.extname));
            return Ok("ALTER EXTENSION".into());
        }
        let mut g = ext::version_graph(&s.extname);
        let start = ext::version_index(&mut g, &old);
        let target = ext::version_index(&mut g, &version);
        let Some(path) = ext::update_path(&g, start, target, false) else {
            return Err(Error::new(
                code::INVALID_PARAMETER_VALUE,
                format!(
                    "extension \"{}\" has no update path from version \"{old}\" to version \"{version}\"",
                    s.extname
                ),
            ));
        };
        self.apply_extension_updates(oid, control, &old, &path, None, false, false)?;
        Ok("ALTER EXTENSION".into())
    }

    /// ALTER EXTENSION ... SET SCHEMA (`AlterExtensionNamespace`): its members move, each as its own ALTER ... SET SCHEMA moves it
    /// (whose it is and whether its name is free there is asked of each), and all of them or none.
    pub(super) fn extension_set_schema(&mut self, s: &pb::AlterObjectSchemaStmt) -> Result<Done> {
        const TAG: &str = "ALTER EXTENSION";
        let name = s.object.as_deref().and_then(crate::sql::binder::ast::sval).unwrap_or_default().to_string();
        let ext = self.extension_oid(&name).ok_or_else(|| Error::new(code::UNDEFINED_OBJECT, format!("extension \"{name}\" does not exist")))?;
        // (pg_temp may be made for it; its first member that moves is refused.)
        let to = if s.newschema == "pg_temp" { self.schema_to_create_in(&s.newschema)? } else { self.schema_named(&s.newschema)? };
        let may = self.require_owner(self.extension_owner(ext), "extension", &name)?;
        self.require_schema_create(to)?;
        let info = self.cat.extension_info.get(&ext).cloned().unwrap_or_default();
        if info.members.contains(&(NAMESPACE, to)) {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                format!("cannot move extension \"{name}\" into schema \"{}\" because the extension contains the schema", s.newschema),
            ));
        }
        let from = self.cat.extensions.iter().find(|e| e.0 == ext).map_or(PG_CATALOG_OID, |e| e.2);
        if from == to {
            return Ok(Done::unchanged(TAG));
        }
        let refused = || Error::new(code::FEATURE_NOT_SUPPORTED, format!("extension \"{name}\" does not support SET SCHEMA"));
        if !info.relocatable {
            return Err(refused());
        }
        for (other, other_name, ..) in &self.cat.extensions {
            let needs = self.cat.extension_info.get(other).is_some_and(|i| i.requires.contains(&ext));
            if needs && ext::control(other_name).is_some_and(|c| c.no_relocate.contains(&name)) {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    format!("cannot SET SCHEMA of extension \"{name}\" because other extensions prevent it"),
                )
                .detail(format!("Extension \"{other_name}\" requests no relocation of extension \"{name}\".")));
            }
        }
        // (The types last: what refuses another member names them as they were.)
        let (types, others): (Vec<_>, Vec<_>) = info.members.into_iter().partition(|m| m.0 == TYPE);
        for member in others.into_iter().chain(types) {
            let Some((schema, stmt)) = self.member_move(member, &s.newschema)? else { continue };
            if schema != from {
                let what = describe(&self.cat, self.search_path(), (member.0, member.1, 0)).unwrap_or_default();
                return Err(refused().detail(format!("{what} is not in the extension's schema \"{}\"", self.cat.schema_name(from))));
            }
            self.set_schema(&stmt)?;
        }
        for e in self.cat.extensions.iter_mut().filter(|e| e.0 == ext) {
            e.2 = to;
        }
        self.save()?;
        Ok(may.done(TAG))
    }

    /// The schema of an extension's member and the ALTER ... SET SCHEMA `to` of it. None: it is in none (a cast), or goes with
    /// another object (an array type, a table's row type, the sequence of a member's column).
    fn member_move(&self, (class, oid): (u32, u32), to: &str) -> Result<Option<(u32, pb::AlterObjectSchemaStmt)>> {
        use pb::ObjectType as O;
        let cat = &self.cat;
        let string = |s: &str| pb::Node { node: Some(NodeEnum::String(pb::String { sval: s.to_string() })) };
        let list = |parts: &[&str]| pb::Node { node: Some(NodeEnum::List(pb::List { items: parts.iter().map(|p| string(p)).collect() })) };
        // (An argument's type by its name, which the lookup reads back; its schema may be the new one already.)
        let with_args = |schema: u32, name: &str, args: &[Option<String>]| -> Result<pb::Node> {
            let mut objargs = Vec::with_capacity(args.len());
            for a in args {
                let node = a.as_deref().map(crate::sql::binder::parse_type_string).transpose()?.map(NodeEnum::TypeName);
                objargs.push(pb::Node { node });
            }
            let objname = vec![string(cat.schema_name(schema)), string(name)];
            Ok(pb::Node { node: Some(NodeEnum::ObjectWithArgs(pb::ObjectWithArgs { objname, objargs, ..Default::default() })) })
        };
        let method = |am: u32| cat.access_method(am).map(|a| a.name.to_string());
        let mut relation = None;
        let (kind, schema, object) = match class {
            REL => {
                let (schema, name) = if let Some(t) = cat.tables.get(&oid) {
                    (t.schema, t.name.clone())
                } else if let Some(v) = cat.views.get(&oid) {
                    (v.schema, v.name.clone())
                } else if let Some(q) = cat.sequences.get(&oid) {
                    let table = q.owned_by.map(|o| o.0);
                    if table.is_some_and(|t| owning_extension(cat, (REL, t)) == owning_extension(cat, (REL, oid))) {
                        return Ok(None);
                    }
                    (q.schema, q.name.clone())
                } else {
                    return Ok(None);
                };
                relation = Some(pb::RangeVar { schemaname: cat.schema_name(schema).to_string(), relname: name, inh: true, ..Default::default() });
                (O::ObjectTable, schema, None)
            }
            TYPE => {
                let Some((schema, name, false)) = cat.user_type_name(oid) else { return Ok(None) };
                if cat.rowtype_rel(oid).is_some() || cat.ranges.values().any(|r| r.multi_oid == oid) {
                    return Ok(None);
                }
                (O::ObjectType, schema, Some(list(&[cat.schema_name(schema), name])))
            }
            PROC => {
                let Some(f) = cat.functions.get(&oid) else { return Ok(None) };
                let args: Vec<Option<String>> = cat.param_type_names(f, &[]).into_iter().map(Some).collect();
                (O::ObjectRoutine, f.schema, Some(with_args(f.schema, &f.name, &args)?))
            }
            OPERATOR => {
                let Some(o) = cat.operators.get(&oid) else { return Ok(None) };
                let args = [o.left.as_ref().map(|t| cat.format_type(t, None, &[])), Some(cat.format_type(&o.right, None, &[]))];
                (O::ObjectOperator, o.schema, Some(with_args(o.schema, &o.name, &args)?))
            }
            COLLATION => {
                let Some(c) = cat.collations.get(&oid) else { return Ok(None) };
                (O::ObjectCollation, c.namespace, Some(list(&[cat.schema_name(c.namespace), &c.name])))
            }
            CONVERSION => {
                let Some(c) = cat.conversions.get(&oid) else { return Ok(None) };
                (O::ObjectConversion, c.schema, Some(list(&[cat.schema_name(c.schema), &c.name])))
            }
            OPCLASS => {
                let Some(c) = cat.opclasses.get(&oid) else { return Ok(None) };
                let am = method(c.method).unwrap_or_default();
                (O::ObjectOpclass, c.schema, Some(list(&[&am, cat.schema_name(c.schema), &c.name])))
            }
            OPFAMILY => {
                let Some(f) = cat.opfamilies.get(&oid) else { return Ok(None) };
                let am = method(f.method).unwrap_or_default();
                (O::ObjectOpfamily, f.schema, Some(list(&[&am, cat.schema_name(f.schema), &f.name])))
            }
            _ => {
                let Some((kind, (schema, name))) = ts_kind(class).and_then(|k| Some((k, cat.ts_ident(k, oid)?))) else { return Ok(None) };
                use crate::catalog::tsearch::TsKind as K;
                let kind = match kind {
                    K::Config => O::ObjectTsconfiguration,
                    K::Dict => O::ObjectTsdictionary,
                    K::Parser => O::ObjectTsparser,
                    K::Template => O::ObjectTstemplate,
                };
                (kind, schema, Some(list(&[cat.schema_name(schema), &name])))
            }
        };
        let stmt = pb::AlterObjectSchemaStmt {
            object_type: kind as i32,
            relation,
            object: object.map(Box::new),
            newschema: to.to_string(),
            missing_ok: false,
        };
        Ok(Some((schema, stmt)))
    }

    /// ALTER EXTENSION ... ADD / DROP object (`ExecAlterExtensionContentsStmt`): of the extension's owner,
    /// and the object's (else who may CREATE in the database could make another's table a member, and
    /// drop it with the extension).
    pub(super) fn alter_extension_contents(&mut self, s: &pb::AlterExtensionContentsStmt) -> Result<Done> {
        use pb::ObjectType as O;
        let kind = O::try_from(s.objtype).unwrap_or(O::Undefined);
        if matches!(
            kind,
            O::ObjectDatabase | O::ObjectExtension | O::ObjectIndex | O::ObjectPublication | O::ObjectRole | O::ObjectStatisticExt
                | O::ObjectSubscription | O::ObjectTablespace
        ) {
            return Err(Error::new(code::INVALID_OBJECT_DEFINITION, "cannot add an object of this type to an extension"));
        }
        let ext_name = s.extname.clone();
        let gone = || Error::new(code::UNDEFINED_OBJECT, format!("extension \"{ext_name}\" does not exist"));
        let ext_oid = self.extension_oid(&ext_name).ok_or_else(gone)?;
        self.require_owner(self.extension_owner(ext_oid), "extension", &ext_name)?;
        let unsupported = |what: &str| crate::error::unsupported(format!("ALTER EXTENSION ADD / DROP of {what}"));
        if ext_oid == PLPGSQL_EXT {
            return Err(unsupported("an object of plpgsql's"));
        }
        let (class, oid, may) = self.member_address(kind, s.object.as_deref())?;
        // (Its lock may have been waited for.)
        if self.extension_oid(&ext_name) != Some(ext_oid) {
            return Err(gone());
        }
        let cat = Arc::new(self.cat.clone());
        let desc = describe(&cat, self.search_path(), (class, oid, 0)).unwrap_or_default();
        let mut current = owning_extension(&self.cat, (class, oid));
        // (A base type's array type goes with it, `ExecAlterExtensionContentsRecurse`, and a row type's.)
        let mut objects = vec![(class, oid)];
        let row = if class == TYPE { self.cat.rowtype_rel(oid) } else { None };
        if let Some((rel, false)) = row {
            objects.extend(self.cat.tables.get(&rel).map(|t| (TYPE, t.array_type())));
            objects.extend(self.cat.views.get(&rel).map(|v| (TYPE, v.array_type())));
        }
        if class == TYPE && let Some(b) = self.cat.base_types.get(&oid).filter(|b| b.ty.array_oid != 0) {
            objects.push((TYPE, b.ty.array_oid));
        }
        if s.action > 0 {
            // (A relation that is a member has its row type with it there. The other way round, the type is in the way.)
            if let Some((rel, _)) = row {
                current = current.or_else(|| owning_extension(&self.cat, (REL, rel)));
            }
            let mut desc = desc;
            if class == REL && current.is_none() {
                let row = self.cat.tables.get(&oid).map(|t| t.rowtype).or_else(|| self.cat.views.get(&oid).map(|v| v.rowtype));
                if let Some(row) = row.map(|t| (TYPE, t)) && let Some(e) = owning_extension(&self.cat, row) {
                    current = Some(e);
                    desc = describe(&cat, self.search_path(), (TYPE, row.1, 0)).unwrap_or_default();
                }
            }
            if let Some(cur) = current {
                let cur_name = self.cat.extensions.iter().find(|e| e.0 == cur).map(|e| e.1.clone()).unwrap_or_default();
                return Err(Error::new(
                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    format!("{desc} is already a member of extension \"{cur_name}\""),
                ));
            }
            if class == NAMESPACE && self.cat.extensions.iter().any(|e| e.0 == ext_oid && e.2 == oid) {
                return Err(Error::new(
                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    format!("cannot add schema \"{}\" to extension \"{ext_name}\" because the schema contains the extension", self.cat.schema_name(oid)),
                ));
            }
            // (`prune_members` would take it out again, without a word.)
            if !matches!(row, Some((_, false))) && !member_candidates(&self.cat).contains(&(class, oid)) {
                return Err(unsupported("a built-in object or an array type"));
            }
            let members = &mut self.cat.extension_info.entry(ext_oid).or_default().members;
            objects.retain(|o| !members.contains(o));
            members.extend(objects);
        } else {
            if current != Some(ext_oid) {
                return Err(Error::new(
                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    format!("{desc} is not a member of extension \"{ext_name}\""),
                ));
            }
            if let Some(info) = self.cat.extension_info.get_mut(&ext_oid) {
                info.members.retain(|m| !objects.contains(m));
            }
        }
        self.save()?;
        Ok(may.done("ALTER EXTENSION"))
    }

    /// The object ALTER EXTENSION ADD / DROP names (`get_object_address`), and that the role owns it
    /// (`check_object_ownership`): (class, oid, the right).
    fn member_address(&mut self, kind: pb::ObjectType, obj: Option<&pb::Node>) -> Result<(u32, u32, Checked)> {
        use pb::ObjectType as O;
        let unsupported = || crate::error::unsupported("ALTER EXTENSION ADD / DROP of this kind of object");
        let node = obj.ok_or_else(unsupported)?;
        let list = match inner(node) {
            Some(NodeEnum::List(l)) => names(&l.items),
            Some(NodeEnum::String(s)) => vec![s.sval.clone()],
            _ => Vec::new(),
        };
        let shown = list.join(".");
        let name = list.last().map_or("", String::as_str);
        let droppable = |d: Droppable| (d.address().0, d.address().1, d.checked());
        Ok(match kind {
            O::ObjectTable | O::ObjectView | O::ObjectMatview | O::ObjectSequence | O::ObjectForeignTable => {
                let rv = Self::name_rv(&list);
                let Some(r) = self.open_rel_locked(&rv, super::table::lockmode::SHARE_UPDATE_EXCLUSIVE)? else {
                    if let Some(what) = system_relation(&self.cat, &rv) {
                        self.require_owner(crate::catalog::BOOTSTRAP_SUPERUSER_OID, what, name)?;
                        return Err(crate::error::unsupported("ALTER EXTENSION ADD / DROP of a system catalog"));
                    }
                    return Err(crate::catalog::no_such_relation(Self::rv_schema(&rv), &rv.relname));
                };
                super::table::relation_is(&r, kind, name)?;
                (REL, r.oid(), self.object_right(kind, r.oid(), &shown)?)
            }
            O::ObjectSchema => {
                let oid = self.cat.schema_unchecked(name).map(|s| s.oid).ok_or_else(|| {
                    Error::new(code::UNDEFINED_SCHEMA, format!("schema \"{name}\" does not exist"))
                })?;
                (NAMESPACE, oid, self.object_right(kind, oid, &shown)?)
            }
            O::ObjectType | O::ObjectDomain => {
                let Some(NodeEnum::TypeName(tn)) = inner(node) else {
                    return Err(unsupported());
                };
                let oid = self.type_named(tn)?;
                if kind == O::ObjectDomain && !self.cat.domains.contains_key(&oid) {
                    return Err(crate::catalog::wrong_kind(&names(&tn.names).join("."), "domain"));
                }
                (TYPE, oid, self.object_right(kind, oid, &shown)?)
            }
            O::ObjectFunction | O::ObjectProcedure | O::ObjectRoutine | O::ObjectAggregate | O::ObjectOperator => {
                let Some(NodeEnum::ObjectWithArgs(owa)) = inner(node) else {
                    return Err(unsupported());
                };
                let (class, oid) = if kind == O::ObjectOperator {
                    match self.operator_object(owa, false) {
                        Ok(o) => (OPERATOR, o.ok_or_else(unsupported)?.oid),
                        Err(e) => {
                            let owner = self.builtin_operator_owner(owa).ok_or(e)?;
                            self.require_owner(owner, "operator", &names(&owa.objname).join("."))?;
                            return Err(crate::error::unsupported("ALTER EXTENSION ADD / DROP of a built-in operator"));
                        }
                    }
                } else {
                    (PROC, self.routine_address(owa, kind)?)
                };
                (class, oid, self.object_right(kind, oid, &names(&owa.objname).join("."))?)
            }
            O::ObjectOpclass | O::ObjectOpfamily => {
                let (am, parts) = self.opc_object(&list)?;
                if kind == O::ObjectOpfamily {
                    let f = self.opfamily_named(&am, &parts)?;
                    (OPFAMILY, f.oid, self.require_owner(f.owner, "operator family", &shown)?)
                } else {
                    let c = self.opclass_named(&am, &parts)?;
                    (OPCLASS, c.oid, self.require_owner(c.owner, "operator class", &shown)?)
                }
            }
            O::ObjectConversion => {
                // (Its schema's owner may drop it, not this.)
                let c = self.conversion_named(&list)?;
                (CONVERSION, c.oid, self.require_owner(c.owner, "conversion", &shown)?)
            }
            O::ObjectCollation => {
                let c = self.collation_object(&list, false)?.ok_or_else(unsupported)?;
                (COLLATION, c.oid, self.object_right(kind, c.oid, &shown)?)
            }
            O::ObjectTsconfiguration | O::ObjectTsdictionary | O::ObjectTsparser | O::ObjectTstemplate => {
                let k = super::tsearch::ts_kind(kind).ok_or_else(unsupported)?;
                let oid = self.ts_object(k, &list, false)?.ok_or_else(unsupported)?;
                (ts_class(k), oid, self.ts_require_owner(k, oid, &shown)?)
            }
            // (Without a schema: who may drop one may do this.)
            O::ObjectCast => droppable(self.cast_to_drop(node, false)?.ok_or_else(unsupported)?),
            O::ObjectAccessMethod | O::ObjectLanguage | O::ObjectTransform => {
                droppable(self.misc_to_drop(kind, node, false)?.ok_or_else(unsupported)?)
            }
            O::ObjectFdw | O::ObjectForeignServer => {
                droppable(self.fdw_to_drop(kind == O::ObjectForeignServer, name, false)?.ok_or_else(unsupported)?)
            }
            O::ObjectEventTrigger => droppable(self.event_trigger_to_drop(name, false)?.ok_or_else(unsupported)?),
            _ => return Err(unsupported()),
        })
    }

    /// DROP EXTENSION's check (`RemoveExtensionById`): not the one whose script is running.
    pub(super) fn check_extension_drop(&self, oid: u32, name: &str) -> Result<()> {
        if creating_extension() == Some(oid) {
            return Err(Error::new(
                code::OBJECT_IN_USE,
                format!("cannot drop extension \"{name}\" because it is being modified"),
            ));
        }
        Ok(())
    }
}
