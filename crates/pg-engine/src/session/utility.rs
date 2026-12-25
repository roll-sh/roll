//! SET / SHOW / RESET, PREPARE / EXECUTE / DEALLOCATE, EXPLAIN, cursors and DISCARD.

use super::cursor::Cursor;
use super::{Outcome, Prepared, QueryResult, Session, TxnStatus, warning};
use crate::catalog::quote_ident;
use crate::error::{Error, Result, code};
use crate::sql::binder::ast::{const_str, inner};
use crate::sql::binder::{Binder, Clause, resolve_type_name};
use crate::sql::expr::{Expr, eval};
use crate::sql::plan::OutCol;
use crate::txn::Isolation;
use crate::types::{DataType, Value};
use parking_lot::Mutex;
use pg_query::NodeEnum;
use pg_query::protobuf as pb;
use std::sync::Arc;

const CURSOR_OPT_SCROLL: i32 = 0x0002;
const CURSOR_OPT_NO_SCROLL: i32 = 0x0004;
const CURSOR_OPT_HOLD: i32 = 0x0020;

impl Session {
    // ── SET / RESET ──

    /// Whether the current role holds `privilege` (SET, ALTER SYSTEM) on parameter `name`
    /// (pg_parameter_acl).
    fn parameter_granted(&self, name: &str, privilege: u32) -> bool {
        let cat = self
            .txn
            .as_ref()
            .map(|t| t.borrow().catalog())
            .unwrap_or_else(|| self.state.db.catalog());
        let lname = name.to_ascii_lowercase();
        cat.parameters.iter().find(|p| p.1 == lname).is_some_and(|p| {
            let role = self.state.current_role(&cat);
            let db_owner = self.state.db_owner(&cat);
            cat.obj_mask(crate::catalog::acl::ObjKind::Parameter, p.0, role, db_owner).0 & privilege != 0
        })
    }

    /// ALTER SYSTEM SET / RESET / RESET ALL (AlterSystemSetConfigFile): postgresql.auto.conf
    /// rewritten; what it sets takes effect at the next reload (or restart).
    pub(super) fn alter_system(&mut self, s: &pb::AlterSystemStmt) -> Result<QueryResult> {
        use pb::VariableSetKind as K;
        let set = s.setstmt.as_ref().ok_or_else(|| crate::error::internal("ALTER SYSTEM without SET"))?;
        let st = self.state.settings.borrow();
        if !st.bool("allow_alter_system") {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "ALTER SYSTEM is not allowed in this environment",
            ));
        }
        let name = set.name.as_str();
        let (value, reset_all) = match K::try_from(set.kind).unwrap_or(K::VarSetValue) {
            K::VarSetValue => (Some(set_value(name, &set.args)?), false),
            K::VarSetDefault | K::VarReset => (None, false),
            K::VarResetAll => (None, true),
            k => {
                return Err(crate::error::internal(format!(
                    "unrecognized alter system stmt type: {}",
                    k as i32
                )));
            }
        };
        if st.get_str("is_superuser") != Some("on") {
            if reset_all {
                return Err(Error::new(
                    code::INSUFFICIENT_PRIVILEGE,
                    "permission denied to perform ALTER SYSTEM RESET ALL",
                ));
            }
            if !self.parameter_granted(name, crate::catalog::acl::ALTER_SYSTEM) {
                return Err(Error::new(
                    code::INSUFFICIENT_PRIVILEGE,
                    format!("permission denied to set parameter \"{name}\""),
                ));
            }
        }
        if !reset_all {
            st.check_alter_system(name, value.as_deref())?;
        }
        drop(st);
        let conf = self
            .state
            .cluster
            .server_config()
            .ok_or_else(|| crate::error::unsupported("ALTER SYSTEM"))?;
        conf.alter_system((!reset_all).then_some(name), value.as_deref())?;
        Ok(QueryResult::command("ALTER SYSTEM"))
    }

    pub(super) fn set_stmt(&mut self, s: &pb::VariableSetStmt) -> Result<QueryResult> {
        use pb::VariableSetKind as K;
        let kind = K::try_from(s.kind).unwrap_or(K::VarSetValue);
        // An implicit transaction (a multi-statement query, the extended protocol's) counts:
        // a SET in it is undone if it rolls back.
        let mut in_txn = self.guc_in_txn();
        let tag = if matches!(kind, K::VarReset | K::VarResetAll) {
            "RESET"
        } else {
            "SET"
        };
        // Outside any transaction block (an implicit one of several statements counts).
        if s.is_local
            && self.status == TxnStatus::Idle
            && self.txn.is_none()
            && !self.multi_stmt
            && !self.pipelining
        {
            self.raise_notice(warning(
                code::NO_ACTIVE_SQL_TRANSACTION,
                "SET LOCAL can only be used in transaction blocks",
            ));
        }
        if s.is_local && !in_txn {
            // It still holds until the statement's transaction ends.
            self.ensure_txn();
            in_txn = true;
        }
        match kind {
            K::VarSetMulti => {
                match s.name.as_str() {
                    "TRANSACTION" => self.set_transaction(&s.args)?,
                    // ImportSnapshot: one pg_export_snapshot() exported in another session.
                    "TRANSACTION SNAPSHOT" => {
                        let id = s
                            .args
                            .first()
                            .and_then(crate::sql::binder::ast::const_str)
                            .unwrap_or_default();
                        if self.status == TxnStatus::Idle && !self.implicit && !self.multi_stmt && !self.pipelining {
                            self.raise_notice(warning(
                                code::NO_ACTIVE_SQL_TRANSACTION,
                                "SET TRANSACTION can only be used in transaction blocks",
                            ));
                        }
                        if let Some(t) = &self.txn
                            && (t.borrow().in_savepoint()
                                || t.borrow().has_writes()
                                || t.borrow().snapshot_taken()
                                || t.borrow().xid_if_assigned().is_some())
                        {
                            return Err(Error::new(
                                code::ACTIVE_SQL_TRANSACTION,
                                "SET TRANSACTION SNAPSHOT must be called before any query",
                            ));
                        }
                        let iso = match (&self.txn, self.txn_opts) {
                            (Some(t), _) => t.borrow().isolation,
                            (None, Some((iso, _))) => iso,
                            (None, None) => self.default_txn_opts().0,
                        };
                        if !iso.txn_snapshot() {
                            return Err(Error::new(
                                code::FEATURE_NOT_SUPPORTED,
                                "a snapshot-importing transaction must have isolation level SERIALIZABLE or REPEATABLE READ",
                            ));
                        }
                        if !id.chars().all(|ch| ch.is_ascii_digit() || ('A'..='F').contains(&ch) || ch == '-') {
                            return Err(Error::new(
                                code::INVALID_PARAMETER_VALUE,
                                format!("invalid snapshot identifier: \"{id}\""),
                            ));
                        }
                        self.ensure_txn();
                        if let Some(t) = &self.txn {
                            t.borrow_mut().import_snapshot(&id)?;
                        }
                    }
                    "SESSION CHARACTERISTICS" => {
                        let (mut iso, mut ro) = self.default_txn_opts();
                        super::apply_txn_options(&s.args, &mut iso, &mut ro)?;
                        let mut st = self.state.settings.borrow_mut();
                        st.set(
                            "default_transaction_isolation",
                            Some(iso.name()),
                            false,
                            in_txn,
                        )?;
                        st.set(
                            "default_transaction_read_only",
                            Some(if ro { "on" } else { "off" }),
                            false,
                            in_txn,
                        )?;
                    }
                    _ => return Err(crate::error::unsupported(format!("SET {}", s.name))),
                }
                return Ok(QueryResult::command("SET"));
            }
            K::VarResetAll => {
                self.state.settings.borrow_mut().reset_all_in(in_txn);
                return Ok(QueryResult::command("RESET"));
            }
            _ => {}
        }
        let name = s.name.as_str();
        let value: Option<String> = match kind {
            K::VarSetDefault | K::VarReset => None,
            // FROM CURRENT: the value it has (GetConfigOptionByName).
            K::VarSetCurrent => Some(self.state.settings.borrow().show(name)?),
            _ => Some(set_value(name, &s.args)?),
        };
        match name {
            "transaction_isolation" | "transaction_read_only" | "transaction_deferrable" => {
                if value.is_none() {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        format!("parameter \"{name}\" cannot be reset"),
                    ));
                }
                if let Some(v) = &value {
                    let opt = pb::DefElem {
                        defname: name.into(),
                        arg: Some(Box::new(crate::sql::binder::ast::mk(NodeEnum::String(
                            pb::String { sval: v.clone() },
                        )))),
                        ..Default::default()
                    };
                    self.set_transaction(&[crate::sql::binder::ast::mk(NodeEnum::DefElem(
                        Box::new(opt),
                    ))])?;
                }
                return Ok(QueryResult::command(tag));
            }
            "client_encoding" | "names" => {
                // (Settings::client_encoding checks it converts to and from the database's
                // encoding; server.rs converts the session's traffic.)
                self.state.settings.borrow_mut().set(
                    "client_encoding",
                    value.as_deref(),
                    s.is_local,
                    in_txn,
                )?;
                return Ok(QueryResult::command(tag));
            }
            "role" | "session_authorization" => {
                return self.set_role(name, value, s.is_local, in_txn, tag);
            }
            _ => {}
        }
        // check_temp_buffers: fixed once temporary tables have been used.
        if name.eq_ignore_ascii_case("temp_buffers")
            && self.state.temp_ever.get()
            && let Some(v) = &value
        {
            let st = self.state.settings.borrow();
            let mut probe = st.clone();
            drop(st);
            probe.set(name, Some(v), false, false)?;
            let new = probe.get_raw("temp_buffers").unwrap_or_default();
            if Some(&new) != self.state.settings.borrow().get_raw("temp_buffers").as_ref() {
                return Err(Error::new(
                    code::INVALID_PARAMETER_VALUE,
                    format!("invalid value for parameter \"temp_buffers\": {new}"),
                )
                .detail("\"temp_buffers\" cannot be changed after any temporary tables have been accessed in the session."));
            }
        }
        let value = match value {
            Some(v) if name.eq_ignore_ascii_case("default_text_search_config") => {
                let cat = self
                    .txn
                    .as_ref()
                    .map(|t| t.borrow().catalog())
                    .unwrap_or_else(|| self.state.db.catalog());
                Some(crate::catalog::tsearch::check_ts_config_setting(
                    &cat,
                    &v,
                    &self.state.search_path(),
                )?)
            }
            Some(v)
                if name.eq_ignore_ascii_case("default_tablespace")
                    || name.eq_ignore_ascii_case("default_table_access_method") =>
            {
                let cat = self
                    .txn
                    .as_ref()
                    .map(|t| t.borrow().catalog())
                    .unwrap_or_else(|| self.state.db.catalog());
                let canon = name.to_ascii_lowercase();
                let invalid = |detail: String| {
                    Error::new(
                        code::INVALID_PARAMETER_VALUE,
                        format!("invalid value for parameter \"{canon}\": \"{v}\""),
                    )
                    .detail(detail)
                };
                if canon == "default_tablespace" {
                    // check_default_tablespace.
                    if !v.is_empty() && cat.tablespace_oid(&v).is_none() {
                        return Err(invalid(format!("Tablespace \"{v}\" does not exist.")));
                    }
                } else {
                    // check_default_table_access_method.
                    if v.is_empty() {
                        return Err(invalid(format!("\"{canon}\" cannot be empty.")));
                    }
                    if v.len() >= 64 {
                        return Err(invalid(format!(
                            "\"{canon}\" is too long (maximum 63 characters)."
                        )));
                    }
                    match cat.access_method_by_name(&v) {
                        None => {
                            return Err(invalid(format!(
                                "Table access method \"{v}\" does not exist."
                            )));
                        }
                        Some(am) if am.kind != 't' => {
                            return Err(Error::new(
                                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                                format!("access method \"{v}\" is not of type TABLE"),
                            ));
                        }
                        Some(_) => {}
                    }
                }
                Some(v)
            }
            v => v,
        };
        // SET granted on the parameter (GRANT SET ON PARAMETER).
        let granted = self.parameter_granted(name, crate::catalog::acl::SET);
        self.state.settings.borrow_mut().set_granted(
            name,
            value.as_deref(),
            s.is_local,
            in_txn,
            granted,
        )?;
        Ok(QueryResult::command(tag))
    }

    /// SET ROLE / SET SESSION AUTHORIZATION (and their RESETs).
    fn set_role(
        &mut self,
        name: &str,
        value: Option<String>,
        local: bool,
        in_txn: bool,
        tag: &str,
    ) -> Result<QueryResult> {
        let cat = self
            .txn
            .as_ref()
            .map(|t| t.borrow().catalog())
            .unwrap_or_else(|| self.state.db.catalog());
        if !self.state.definer.borrow().is_empty() {
            return Err(Error::new(
                code::INSUFFICIENT_PRIVILEGE,
                format!("cannot set parameter \"{name}\" within security-definer function"),
            ));
        }
        let value = value.filter(|v| !(name == "session_authorization" && v == "default"));
        let target = match value.as_deref() {
            None | Some("none") => None,
            Some(v) => Some(
                cat.role_by_name(v)
                    .ok_or_else(|| {
                        Error::new(
                            code::INVALID_PARAMETER_VALUE,
                            format!("role \"{v}\" does not exist"),
                        )
                    })?
                    .oid,
            ),
        };
        if name == "role" {
            if let Some(r) = target {
                let session = self.state.session_role(&cat);
                if !cat.can_set_role(session, r) {
                    return Err(Error::new(
                        code::INSUFFICIENT_PRIVILEGE,
                        format!(
                            "permission denied to set role \"{}\"",
                            value.as_deref().unwrap_or_default()
                        ),
                    ));
                }
            }
            let v = target.map(|r| cat.roles[&r].name.clone());
            // (RESET ROLE: back to the session's own value, the startup packet's say.)
            let v = match (&value, v) {
                (None, _) => None,
                (_, v) => Some(v.unwrap_or_else(|| "none".into())),
            };
            self.state.settings.borrow_mut().set("role", v.as_deref(), local, in_txn)?;
        } else {
            // Only a superuser login may become someone else.
            if let Some(r) = target
                && r != self.state.user_oid
                && !cat.is_superuser(self.state.user_oid)
            {
                return Err(Error::new(
                    code::INSUFFICIENT_PRIVILEGE,
                    "permission denied to set session authorization",
                ));
            }
            let v = target
                .map(|r| cat.roles[&r].name.clone())
                .unwrap_or_else(|| self.state.user.clone());
            let mut st = self.state.settings.borrow_mut();
            st.set("session_authorization", Some(&v), local, in_txn)?;
            st.set("role", Some("none"), local, in_txn)?;
        }
        self.refresh_superuser(&cat, local, in_txn, name == "session_authorization");
        Ok(QueryResult::command(tag))
    }

    /// The startup packet's `role` (PGC_S_CLIENT, the session's reset value): check_role's
    /// checks, then is_superuser as that role has it (assign_role).
    pub fn apply_startup_role(&self) -> Result<()> {
        let role = self.state.settings.borrow().role().to_string();
        if role.is_empty() || role == "none" {
            return Ok(());
        }
        let cat = self.state.db.catalog();
        let Some(r) = cat.role_by_name(&role) else {
            return Err(Error::new(code::INVALID_PARAMETER_VALUE, format!("role \"{role}\" does not exist")));
        };
        if !cat.can_set_role(self.state.session_role(&cat), r.oid) {
            return Err(Error::new(code::INSUFFICIENT_PRIVILEGE, format!("permission denied to set role \"{role}\""))
                .routine("call_string_check_hook"));
        }
        self.refresh_superuser(&cat, false, false, false);
        Ok(())
    }

    /// is_superuser as the current role has it, set (in the transaction, as `local`) by
    /// role's or session_authorization's assign hook (SetConfigOption): stacked after the
    /// parameter, and marked for its report before session_authorization (whose assignment
    /// marks it last), so the client hears session_authorization first.
    pub(crate) fn refresh_superuser(
        &self,
        cat: &crate::catalog::Catalog,
        local: bool,
        in_txn: bool,
        before_session_authorization: bool,
    ) {
        let me = self.state.current_role(cat);
        let su = if cat.is_superuser(me) { "on" } else { "off" };
        let mut st = self.state.settings.borrow_mut();
        if st.get_raw("is_superuser").as_deref() == Some(su) {
            return;
        }
        st.set_internal_in("is_superuser", su, local, in_txn);
        let at = match before_session_authorization {
            true => st.changed.iter().rposition(|n| n == "session_authorization"),
            false => None,
        };
        match at {
            Some(i) => st.changed.insert(i, "is_superuser".into()),
            None => st.changed.push("is_superuser".into()),
        }
    }

    fn set_transaction(&mut self, opts: &[pb::Node]) -> Result<()> {
        if self.status == TxnStatus::Idle && !self.implicit && !self.multi_stmt && !self.pipelining {
            self.raise_notice(warning(
                code::NO_ACTIVE_SQL_TRANSACTION,
                "SET TRANSACTION can only be used in transaction blocks",
            ));
            return Ok(());
        }
        if self.txn.is_some() {
            return self.set_txn_options(opts);
        }
        super::set_deferrable(&self.state, opts);
        let (mut iso, mut ro) = self.txn_opts.unwrap_or_else(|| self.default_txn_opts());
        super::apply_txn_options(opts, &mut iso, &mut ro)?;
        self.txn_opts = Some((iso, ro));
        Ok(())
    }

    /// Transaction options on the open transaction (SET TRANSACTION, or a BEGIN that turns an
    /// implicit block into an explicit one), each through its parameter's check hook in the
    /// order given: check_transaction_isolation, check_transaction_read_only,
    /// check_transaction_deferrable refuse a change once a statement took a snapshot
    /// (FirstSnapshotSet) or in a subtransaction.
    pub(super) fn set_txn_options(&mut self, opts: &[pb::Node]) -> Result<()> {
        let t = self.txn.as_ref().expect("an open transaction");
        let (cur_iso, cur_ro, snap, sub) = {
            let t = t.borrow();
            (t.isolation, t.read_only, t.first_snapshot, t.in_savepoint())
        };
        let refuse = |m: &str| Err(Error::new(code::ACTIVE_SQL_TRANSACTION, m.to_string()));
        let (mut iso, mut ro) = (cur_iso, cur_ro);
        for o in opts {
            let Some(pg_query::NodeEnum::DefElem(d)) = inner(o) else { continue };
            match d.defname.as_str() {
                "transaction_isolation" => {
                    super::apply_txn_options(std::slice::from_ref(o), &mut iso, &mut ro)?;
                    if iso != cur_iso && snap {
                        return refuse("SET TRANSACTION ISOLATION LEVEL must be called before any query");
                    }
                    if iso != cur_iso && sub {
                        return refuse("SET TRANSACTION ISOLATION LEVEL must not be called in a subtransaction");
                    }
                }
                "transaction_read_only" => {
                    super::apply_txn_options(std::slice::from_ref(o), &mut iso, &mut ro)?;
                    if !ro && cur_ro && sub {
                        return refuse("cannot set transaction read-write mode inside a read-only transaction");
                    }
                    if !ro && cur_ro && snap {
                        return refuse("transaction read-write mode must be set before any query");
                    }
                }
                "transaction_deferrable" if sub => {
                    return refuse("SET TRANSACTION [NOT] DEFERRABLE cannot be called within a subtransaction");
                }
                "transaction_deferrable" if snap => {
                    return refuse("SET TRANSACTION [NOT] DEFERRABLE must be called before any query");
                }
                _ => {}
            }
        }
        super::set_deferrable(&self.state, opts);
        {
            let mut t = t.borrow_mut();
            t.isolation = iso;
            t.read_only = ro;
        }
        let mut st = self.state.settings.borrow_mut();
        if iso != cur_iso {
            let _ = st.set("transaction_isolation", Some(iso.name()), true, true);
        }
        let _ = st.set("transaction_read_only", Some(if ro { "on" } else { "off" }), true, true);
        Ok(())
    }

    // ── SHOW ──

    pub(super) fn show_cols(&self, name: &str) -> Vec<OutCol> {
        match name {
            "all" => vec![
                OutCol::new("name", DataType::Text),
                OutCol::new("setting", DataType::Text),
                OutCol::new("description", DataType::Text),
            ],
            _ => vec![OutCol::new(show_name(name), DataType::Text)],
        }
    }

    pub(super) fn show_stmt(&mut self, name: &str) -> Result<QueryResult> {
        let cols = self.show_cols(name);
        if name != "all" {
            self.state.check_examine(name)?;
        }
        let all_visible = name == "all" && self.state.reads_all_settings();
        let st = self.state.settings.borrow();
        let rows = match name {
            "all" => st
                .all()
                .into_iter()
                .filter(|r| all_visible || super::settings::superuser_only(&r.name).is_none())
                .map(|r| {
                    let shown = if r.name == "session_authorization" {
                        self.state.user.clone()
                    } else {
                        r.shown
                    };
                    vec![
                        Value::Text(r.name.into()),
                        Value::Text(shown.into()),
                        Value::Text(r.short_desc.into()),
                    ]
                })
                .collect(),
            "transaction_isolation" => {
                let iso = match &self.txn {
                    Some(t) => t.borrow().isolation,
                    None => self.txn_opts.map(|o| o.0).unwrap_or_else(|| {
                        st.get_raw("default_transaction_isolation")
                            .and_then(|v| Isolation::parse(&v))
                            .unwrap_or(Isolation::ReadCommitted)
                    }),
                };
                vec![vec![Value::Text(iso.name().into())]]
            }
            // (Of a transaction not started yet: BEGIN's options, else the default's.)
            "transaction_read_only" => {
                let ro = match &self.txn {
                    Some(t) => t.borrow().read_only,
                    None => self
                        .txn_opts
                        .map(|o| o.1)
                        .unwrap_or_else(|| st.bool("default_transaction_read_only")),
                };
                vec![vec![Value::Text(if ro { "on" } else { "off" }.into())]]
            }
            "transaction_deferrable" if self.txn.is_none() && self.status == TxnStatus::Idle => {
                vec![vec![Value::Text(st.show("default_transaction_deferrable")?.into())]]
            }
            "session_authorization" => {
                let cat = self.state.db.catalog();
                vec![vec![Value::Text(
                    cat.roles
                        .get(&self.state.session_role(&cat))
                        .map_or_else(|| self.state.user.clone(), |r| r.name.clone())
                        .into(),
                )]]
            }
            n => vec![vec![Value::Text(st.show(n)?.into())]],
        };
        Ok(QueryResult::rows(cols, rows, "SHOW"))
    }

    // ── PREPARE / EXECUTE / DEALLOCATE ──

    pub(super) fn prepare_stmt(&mut self, s: &pb::PrepareStmt, text: &str) -> Result<QueryResult> {
        if self.prepared.contains_key(&s.name) {
            return Err(Error::new(
                code::DUPLICATE_PREPARED_STATEMENT,
                format!("prepared statement \"{}\" already exists", s.name),
            ));
        }
        let cat = self.state.db.catalog();
        let path = self.state.search_path();
        let mut types = Vec::new();
        // (A parameter declared as a domain (or an array of one) is of that type: its value is
        // checked as EXECUTE coerces it, a bare `$n` reads as the domain, and
        // pg_prepared_statements names it; as a Parse message's parameter oids are kept.)
        let mut domains = Vec::new();
        for a in &s.argtypes {
            let Some(NodeEnum::TypeName(tn)) = inner(a) else {
                continue;
            };
            // (PrepareQuery keeps the type's oid alone: `numeric(5,2)` takes 123.456 whole.)
            let (t, d) = resolve_type_name(&cat, &path, tn)?;
            if let Some(d) = d {
                domains.push((types.len(), d));
            }
            types.push(t.without_typmod());
        }
        let query = s
            .query
            .as_deref()
            .map(|n| crate::sql::binder::ast::select_into_as_ctas(n).unwrap_or_else(|| n.clone()));
        let sql = query
            .as_ref()
            .map(crate::sql::binder::ast::deparse_stmt)
            .transpose()?
            .unwrap_or_default();
        let declared: Vec<_> = types.iter().map(|t| !matches!(t, DataType::Unknown)).collect();
        let mut p = Prepared {
            sql,
            offset: 0,
            stmt: query.into(),
            param_types: types,
            bound: Mutex::new(None),
            plans: Default::default(),
            lit: None,
        };
        p.plans.lock().param_oids = domains.clone();
        // SELECT ... INTO: its parameters are the query's.
        let select_into = match p.stmt.as_ref().and_then(inner) {
            Some(NodeEnum::CreateTableAsStmt(c)) if c.is_select_into => c.query.as_deref().cloned(),
            _ => None,
        };
        // A superuser's DML on a derived system catalog: the query it runs types its
        // parameters (pgjdbc's updatable result sets write pg_class back).
        if let Some(q) = p.stmt.as_ref().and_then(inner).and_then(crate::session::ddl::catalog_dml_query) {
            let types = p.param_types.clone();
            p.param_types = self.with_ctx(&[], |ctx| {
                crate::sql::binder::Binder::new(ctx, types).bind_statement(&q).map(|b| b.params)
            })?;
        } else if p.is_query() || select_into.is_some() {
            let is_select_into = select_into.is_some();
            let stmt = select_into.unwrap_or_else(|| p.stmt.clone().unwrap());
            let q = Prepared {
                sql: String::new(),
                offset: 0,
                stmt: Some(stmt.clone()).into(),
                param_types: p.param_types.clone(),
                bound: Mutex::new(None),
                plans: Default::default(),
                lit: None,
            };
            q.plans.lock().param_oids = domains;
            self.infer_params = true;
            self.defer_procs = true;
            // Parse analysis locks the relations the statement names (as it will run them), until
            // the transaction ends, and reads them as they are then.
            let b = loop {
                match self.bound(&q, &stmt, &[]) {
                    Ok(b) => {
                        let current = self.with_ctx(&[], |ctx| {
                            crate::sql::binder::perms::lock_named_relations(&b.perms, ctx)?;
                            Ok(b.perms.locks.is_empty() || b.perms.current(ctx))
                        });
                        match current {
                            Ok(true) => break Ok(b),
                            Ok(false) => {}
                            Err(e) => {
                                self.infer_params = false;
                                self.defer_procs = false;
                                return Err(e);
                            }
                        }
                    }
                    Err(e) => break Err(e),
                }
            };
            self.infer_params = false;
            self.defer_procs = false;
            p.param_types = match b {
                Ok(b) => {
                    // The result's types are known once it is analyzed (result_types).
                    if !is_select_into && !b.cols.is_empty() {
                        p.plans.lock().cols = Some(super::result_types(&b.cols));
                    }
                    // (PrepareQuery's fixed_result: a later analysis with other result
                    // columns, names included, fails.)
                    if !is_select_into {
                        p.plans.lock().fixed_result = Some(super::result_row(&b.cols));
                    }
                    // (And the domains it gave parameters it typed: `VALUES ($1)` into a
                    // domain column.)
                    let mut plans = p.plans.lock();
                    for d in &b.param_domains {
                        if !plans.param_oids.iter().any(|(j, _)| *j == d.0) {
                            plans.param_oids.push(*d);
                        }
                    }
                    drop(plans);
                    b.params.clone()
                }
                Err(e) => {
                    let (params, cols) = self.analyzed_params(&stmt, &p.param_types, e)?;
                    if !is_select_into && !cols.is_empty() {
                        p.plans.lock().cols = Some(super::result_types(&cols));
                    }
                    if !is_select_into {
                        p.plans.lock().fixed_result = Some(super::result_row(&cols));
                    }
                    params
                }
            };
        }
        if let Some(stmt) = p.stmt.as_ref()
            && (p.param_types.len() > declared.len() || declared.contains(&false))
        {
            let used = super::param_numbers(stmt, text);
            super::check_unused_params(p.param_types.len(), &used, |i| declared.get(i) == Some(&true))?;
        }
        let p = Arc::new(p);
        self.state.prepared_sql.borrow_mut().insert(s.name.clone(), p.clone());
        self.prepared.insert(s.name.clone(), p);
        self.prepared_listed = false;
        self.prepared_meta
            .insert(s.name.clone(), (text.to_string(), self.statement_time(), true));
        Ok(QueryResult::command("PREPARE"))
    }

    pub(super) fn execute_stmt(&mut self, s: &pb::ExecuteStmt) -> Result<Outcome> {
        let (p, values) = self.prepared_args(s)?;
        // (Errors analyzing the statement anew point at its own text, not EXECUTE's.)
        let strip = |mut e: Error| {
            e.position = None;
            e
        };
        // RevalidateCachedQuery: the result's columns can't change under a client.
        let cols = p.plans.lock().cols.clone();
        if let Some(cols) = cols
            && let Some(stmt) = p.stmt.clone()
        {
            // (Analyzed again, not planned: planning's PL/pgSQL calls run with the plan.)
            let defer = std::mem::replace(&mut self.defer_procs, true);
            let b = self.bound(&p, &stmt, &values);
            self.defer_procs = defer;
            let b = b.map_err(strip)?;
            let now = super::result_types(&b.cols);
            if now != cols {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    "cached plan must not change result type",
                )
                .routine("RevalidateCachedQuery"));
            }
        }
        self.sql_execute = true;
        let r = self.execute_with(&p, &values, 0).map_err(strip);
        self.sql_execute = false;
        r
    }

    /// EXECUTE's prepared statement and its argument values.
    pub(super) fn prepared_args(&mut self, s: &pb::ExecuteStmt) -> Result<(Arc<Prepared>, Vec<Value>)> {
        let Some(p) = self.prepared.get(&s.name).cloned() else {
            return Err(Error::new(
                code::INVALID_SQL_STATEMENT_NAME,
                format!("prepared statement \"{}\" does not exist", s.name),
            ));
        };
        if s.params.len() != p.param_types.len() {
            return Err(Error::new(
                code::SYNTAX_ERROR,
                format!(
                    "wrong number of parameters for prepared statement \"{}\"",
                    s.name
                ),
            )
            .detail(format!(
                "Expected {} parameters but got {}.",
                p.param_types.len(),
                s.params.len()
            )));
        }
        let types = p.param_types.clone();
        let domains = p.plans.lock().param_oids.clone();
        let values = self.with_ctx(&[], |ctx| {
            let mut b = Binder::new(ctx, Vec::new());
            let mut out = Vec::new();
            for (i, (n, t)) in s.params.iter().zip(&types).enumerate() {
                let e = b.bind_scalar(n, Clause::ExecuteParam)?;
                let domain = domains.iter().find(|(j, _)| *j == i).map(|(_, d)| *d);
                // (A parameter of a domain: the expression as bound kept, a literal's position
                // found by its text.)
                let (e, lit) = match domain {
                    Some(_) => (e.clone(), Some(e)),
                    None => (e, None),
                };
                let given = e.ty();
                let e = b.coerce_assign(e, t, "parameter").map_err(|err| {
                    if err.code == code::DATATYPE_MISMATCH {
                        crate::sql::binder::ast::with_pos(
                            Error::new(
                                code::DATATYPE_MISMATCH,
                                format!(
                                    "parameter ${} of type {} cannot be coerced to the expected type {}",
                                    i + 1,
                                    given.display(),
                                    t.display()
                                ),
                            )
                            .hint("You will need to rewrite or cast the expression."),
                            crate::sql::binder::ast::location(n),
                        )
                    } else {
                        err
                    }
                })?;
                // (EvaluateParams coerces to the parameter's type: a domain's constraints.)
                // (A string literal for an array of a domain is checked as the array's input
                // reads it, an error pointing at it.)
                let e = match (domain, &lit) {
                    (Some(d), Some(lit)) => match b.literal_domain_check(lit, e, Some(d))? {
                        e @ Expr::CoerceToDomain(..) => e,
                        e => b.domain_check(e, d)?,
                    },
                    _ => e,
                };
                out.push(eval(&e, &[], ctx)?);
            }
            Ok(out)
        })?;
        Ok((p, values))
    }

    pub(super) fn deallocate_stmt(&mut self, s: &pb::DeallocateStmt) -> Result<QueryResult> {
        if s.isall || s.name.is_empty() {
            self.prepared.retain(|n, _| n.is_empty());
            self.prepared_listed = false;
            self.state.prepared_sql.borrow_mut().clear();
            return Ok(QueryResult::command("DEALLOCATE ALL"));
        }
        self.state.prepared_sql.borrow_mut().remove(&s.name);
        self.prepared_listed = false;
        if self.prepared.remove(&s.name).is_none() {
            return Err(Error::new(
                code::INVALID_SQL_STATEMENT_NAME,
                format!("prepared statement \"{}\" does not exist", s.name),
            ));
        }
        Ok(QueryResult::command("DEALLOCATE"))
    }

    // ── EXPLAIN ──

    /// `param_types`: the types of the statement's parameters (`params`), when EXPLAIN came
    /// over the extended protocol with them.
    pub(super) fn explain_stmt(
        &mut self,
        s: &pb::ExplainStmt,
        params: &[Value],
        param_types: &[DataType],
    ) -> Result<QueryResult> {
        use crate::sql::explain::{Format, explain};
        let mut o = crate::sql::explain::options_with(&s.options, self.state.overexplain.get())?;
        let mut q = s.query.as_deref().unwrap().clone();
        let mut prepared = None;
        let mut values = params.to_vec();
        let mut ctas = None;
        let mut ctas_types = Vec::new();
        let mut ctas_domains = Vec::new();
        // EXPLAIN DECLARE: the cursor's plan (`bound_as`).
        let mut declare = false;
        // (Which statement it explains, asked of the tree where it is: only one read as
        // another statement below is copied to take it apart.)
        let rewritten = match inner(&q) {
            Some(NodeEnum::ExecuteStmt(_) | NodeEnum::CreateTableAsStmt(_) | NodeEnum::DeclareCursorStmt(_)) => true,
            Some(NodeEnum::SelectStmt(sel)) => crate::sql::binder::ast::select_into(sel).is_some(),
            _ => false,
        };
        match rewritten.then(|| inner(&q).cloned()).flatten() {
            Some(NodeEnum::ExecuteStmt(e)) => {
                let (p, v) = self.prepared_args(&e)?;
                q = p
                    .stmt
                    .clone()
                    .ok_or_else(|| crate::error::unsupported("EXPLAIN of this statement"))?;
                prepared = Some(p);
                values = v;
            }
            Some(NodeEnum::CreateTableAsStmt(c)) => {
                // The target is checked before the query is planned (CreateTableAsRelExists):
                // IF NOT EXISTS over an existing one explains nothing.
                if self.with_ctx(&values, |ctx| crate::session::ddl::ctas_rel_exists(ctx, &c))? {
                    return Ok(QueryResult::rows(
                        vec![OutCol::new("QUERY PLAN", DataType::Text)],
                        Vec::new(),
                        "EXPLAIN",
                    ));
                }
                q = (**c.query.as_ref().unwrap()).clone();
                // CREATE TABLE AS EXECUTE explains the prepared statement's query, and runs
                // as CREATE TABLE AS over it.
                let mut c = c;
                if let Some(NodeEnum::ExecuteStmt(e)) = inner(&q).cloned() {
                    let (p, v) = self.prepared_args(&e)?;
                    q = p
                        .stmt
                        .clone()
                        .ok_or_else(|| crate::error::unsupported("EXPLAIN of this statement"))?;
                    c.query = Some(Box::new(q.clone()));
                    ctas_types = p.param_types.clone();
                    ctas_domains = p.plans.lock().param_oids.clone();
                    prepared = Some(p);
                    values = v;
                }
                ctas = Some(NodeEnum::CreateTableAsStmt(c));
            }
            Some(NodeEnum::SelectStmt(sel))
                if crate::sql::binder::ast::select_into(&sel).is_some() =>
            {
                let c = crate::sql::binder::ast::select_into_as_ctas(&q)
                    .and_then(|n| n.node)
                    .unwrap();
                if let NodeEnum::CreateTableAsStmt(c) = &c {
                    q = (**c.query.as_ref().unwrap()).clone();
                }
                ctas = Some(c);
            }
            Some(NodeEnum::DeclareCursorStmt(d)) => {
                // CURSOR_OPT_SCROLL
                o.scroll = d.options & 0x0002 != 0;
                declare = true;
                q = (*d.query.unwrap()).clone()
            }
            _ => {}
        }
        // (The statement's tree goes into its Prepared: read from there after, not copied.)
        let p = match &prepared {
            Some(p) => p.clone(),
            None => Arc::new(Prepared {
                sql: String::new(),
                offset: 0,
                stmt: Some(std::mem::take(&mut q)).into(),
                // (Bound parameters make a custom plan below, as BuildCachedPlan's
                // boundParams do: partitions pruned and NULL comparisons folded at planning.)
                param_types: param_types.to_vec(),
                bound: Mutex::new(None),
                plans: Default::default(),
                lit: None,
            }),
        };
        let q = match &*p.stmt {
            Some(tree) if prepared.is_none() => tree,
            _ => &q,
        };
        if !p.is_query() {
            // ExplainOneUtility: EXPLAIN EXECUTE of a prepared utility statement (a CALL
            // prepared over the protocol, as sqlx's query! macro explains it).
            if prepared.is_some() && ctas.is_none() {
                let (ty, out) = match o.format {
                    Format::Text => (DataType::Text, Value::Text("Utility statements have no plan structure".into())),
                    Format::Json => (DataType::Json, Value::Json("[\n  \"Utility Statement\"\n]".into())),
                    Format::Yaml => (DataType::Text, Value::Text("- \"Utility Statement\"".into())),
                    Format::Xml => (
                        DataType::Xml,
                        Value::Text(
                            "<explain xmlns=\"http://www.postgresql.org/2009/explain\">\n  <Utility-Statement />\n</explain>"
                                .into(),
                        ),
                    ),
                };
                return Ok(QueryResult::rows(vec![OutCol::new("QUERY PLAN", ty)], vec![vec![out]], "EXPLAIN"));
            }
            return Err(crate::error::unsupported("EXPLAIN of this statement"));
        }
        if ctas.is_some() && o.analyze {
            self.ensure_txn();
            if self.txn.as_ref().is_some_and(|t| t.borrow().read_only) {
                return Err(Error::new(
                    code::READ_ONLY_SQL_TRANSACTION,
                    "cannot execute CREATE TABLE AS in a read-only transaction",
                ));
            }
        }
        let start = std::time::Instant::now();
        // EXPLAIN EXECUTE takes the plan EXECUTE would (and counts it); otherwise parameter
        // values make a custom plan, unless a generic one is asked for.
        let (bq, generic) = if prepared.is_some() {
            let (bq, custom) = self.locked_planned(&p, q, &values, false)?;
            (bq, !custom)
        } else {
            let generic = o.generic_plan
                || self
                    .state
                    .settings
                    .borrow()
                    .get_raw("plan_cache_mode")
                    .as_deref()
                    == Some("force_generic_plan");
            self.infer_params = o.generic_plan;
            let bind = |me: &mut Self| {
                if !generic && !values.is_empty() && !p.param_types.is_empty() {
                    me.bound_custom(&p, q, &values, false)
                } else {
                    // (`p` is this EXPLAIN's own: nothing else runs the plan bound here.)
                    me.bound_with(&p, q, &values, declare, true)
                }
            };
            let bq = self.locked_plan(&values, bind, |_, _| Ok(()));
            self.infer_params = false;
            (bq?, generic)
        };
        if bq.plan.writes() {
            // (PostgreSQL's reads by that snapshot too, finds the rows CLUSTER moved meanwhile, and
            // follows an updated one to what it is now. Here a rewritten table's rows are new to it.)
            self.utility_snapshot = None;
        }
        let shown: Vec<Value> = if generic { Vec::new() } else { values.clone() };
        let planning = start.elapsed().as_secs_f64();
        let out = self.with_ctx(&values, |ctx| {
            bq.check_perms(ctx)?;
            let _serial = crate::scoped::set(&crate::sql::paths::parallel::SERIAL, declare, "parallel::SERIAL");
            let frac = if declare { crate::sql::explain::cursor_fraction(ctx) } else { 0.0 };
            let _frac = crate::scoped::set(&crate::sql::explain::CURSOR_FRACTION, frac, "explain::CURSOR_FRACTION");
            let mut run = None;
            let mut plan = (bq.plan.clone(), bq.hidden_rtes);
            let mut worker_scans = None;
            if o.analyze {
                // (The join trees whose parallel plans EXPLAIN shows are the ones run.)
                if ctas.is_none()
                    && let Some(p) = crate::sql::explain::analyzed_plan(&bq.plan, bq.hidden_rtes, &o, ctx, &shown)
                {
                    plan.0 = p;
                }
                if ctas.is_none() {
                    let gathers = crate::exec::parallel_part::gathers(&plan.0, &bq.perms.locks, ctx);
                    crate::exec::parallel_part::prepare(&gathers, &[], ctx);
                    // (The workers' scans in pg_stat_*_tables, until the statement ends.)
                    worker_scans = Some(crate::exec::parallel_part::count_scans_planned(&gathers, ctx));
                }
                let instr = std::rc::Rc::new(crate::exec::Instr::default());
                *ctx.instr.borrow_mut() = Some(instr.clone());
                let t = std::time::Instant::now();
                let r = match &ctas {
                    // CREATE TABLE AS runs for real; its own binding of the query is the one
                    // the counters belong to.
                    Some(node) if !ctas_types.is_empty() => {
                        crate::session::ddl::execute_with_params(ctx, node, &ctas_types, &ctas_domains).map(|_| ())
                    }
                    Some(node) => crate::session::ddl::execute(ctx, node, "").map(|_| ()),
                    None => crate::exec::run_discard(&plan.0, ctx),
                };
                drop(worker_scans.take());
                *ctx.instr.borrow_mut() = None;
                r?;
                if let Some(ran) = ctx.explained.borrow_mut().take() {
                    plan = ran;
                }
                run = Some((instr, t.elapsed().as_secs_f64()));
            }
            let instr = run.as_ref().map(|(i, _)| &**i);
            Ok(explain(
                &plan.0,
                plan.1,
                &o,
                ctx,
                &shown,
                instr,
                planning,
                run.as_ref().map_or(0.0, |r| r.1),
            ))
        })?;
        let (ty, rows) = match o.format {
            Format::Text => (
                DataType::Text,
                // Expressions print their literals for the session's
                // standard_conforming_strings.
                out.lines()
                    .map(|l| vec![Value::Text(crate::sql::scs::session_literals(l).into())])
                    .collect(),
            ),
            Format::Json => (DataType::Json, vec![vec![Value::Json(out.into())]]),
            Format::Xml => (DataType::Xml, vec![vec![Value::Text(out.into())]]),
            Format::Yaml => (DataType::Text, vec![vec![Value::Text(out.into())]]),
        };
        Ok(QueryResult::rows(
            vec![OutCol::new("QUERY PLAN", ty)],
            rows,
            "EXPLAIN",
        ))
    }

    // ── CALL ──

    pub(super) fn call_stmt(
        &mut self,
        c: &pb::CallStmt,
        params: &[Value],
        types: &[DataType],
    ) -> Result<QueryResult> {
        let atomic = self.atomic();
        self.with_ctx(params, |ctx| {
            let (f, args) = if types.len() == params.len() {
                bind_call_typed(ctx, c, types)?
            } else {
                bind_call(ctx, c, params)?
            };
            // Only the input arguments are evaluated (ExecuteCallStmt).
            let modes: Vec<char> = f.all_params().into_iter().map(|p| p.2).collect();
            let values = args
                .iter()
                .enumerate()
                .map(|(i, e)| match modes.get(i) {
                    Some('o' | 't') => Ok(Value::Null),
                    _ => eval(e, &[], ctx),
                })
                .collect::<Result<Vec<_>>>()?;
            match crate::plpgsql::call_procedure(ctx, &f, values, atomic)? {
                Some(row) => Ok(QueryResult::rows(
                    f.out_cols
                        .iter()
                        .map(|(n, t)| OutCol::new(n.clone(), t.clone()))
                        .collect::<Vec<_>>(),
                    vec![row],
                    "CALL",
                )),
                None => Ok(QueryResult::command("CALL")),
            }
        })
    }

    // ── cursors ──

    pub(super) fn declare_cursor(
        &mut self,
        s: &pb::DeclareCursorStmt,
        params: &[Value],
        text: &str,
    ) -> Result<QueryResult> {
        let hold = s.options & CURSOR_OPT_HOLD != 0;
        let q = s.query.as_deref().unwrap();
        if !matches!(inner(q), Some(NodeEnum::SelectStmt(_))) {
            return Err(Error::new(
                code::INVALID_CURSOR_DEFINITION,
                "DECLARE CURSOR must be a SELECT statement",
            ));
        }
        let p = Prepared {
            sql: String::new(),
            offset: 0,
            stmt: Some(q.clone()).into(),
            param_types: Vec::new(),
            bound: Mutex::new(None),
            plans: Default::default(),
            lit: None,
        };
        // (As parse analysis and PerformCursorOpen refuse it: before it is planned.)
        let refused = |me: &Self, bq: &crate::sql::binder::BoundQuery| {
            if bq.plan.writes() {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    "DECLARE CURSOR must not contain data-modifying statements in WITH",
                ));
            }
            crate::session::cursor::check_read_only(s)?;
            if !hold && me.status == TxnStatus::Idle {
                return Err(Error::new(
                    code::NO_ACTIVE_SQL_TRANSACTION,
                    "DECLARE CURSOR can only be used in transaction blocks",
                ));
            }
            Ok(())
        };
        let bq = self.locked_plan(params, |me| me.bound_as(&p, q, params, true), refused)?;
        // (CreatePortal: a Bind's portal of the name too.)
        if self.state.cursors.borrow().contains_key(&s.portalname)
            || (!s.portalname.is_empty() && self.portals.contains_key(&s.portalname))
        {
            return Err(Error::new(
                code::DUPLICATE_CURSOR,
                format!("cursor \"{}\" already exists", s.portalname),
            ));
        }
        let keyed = crate::session::cursor::keyed_plan(&bq.plan);
        let row_marks = crate::session::cursor::has_row_marks(&bq.plan);
        // What only the plan PostgreSQL builds for it shows (a sort it reads an index for
        // instead, a join in order, an incremental sort, a merged Append): EXPLAIN's.
        let planned = (!row_marks && crate::session::cursor::plan_decides(&bq.plan)).then(|| {
            self.with_ctx(params, |ctx| {
                Ok(crate::sql::explain::cursor_plan(&bq.plan, bq.hidden_rtes, ctx, params))
            })
        });
        let planned = planned.transpose()?;
        let scroll = if s.options & (CURSOR_OPT_SCROLL | CURSOR_OPT_NO_SCROLL) == 0 {
            !row_marks
                && planned
                    .as_ref()
                    .map_or_else(|| crate::session::cursor::scrollable(&bq.plan), |p| p.backward)
        } else {
            s.options & CURSOR_OPT_SCROLL != 0
        };
        // The query only starts: it runs as FETCH and MOVE pass over its rows.
        let created = self.statement_time();
        let c = self.with_ctx(params, |ctx| {
            bq.check_perms(ctx)?;
            let plan = match &keyed {
                Some((plan, _)) => Arc::new(plan.clone()),
                None => bq.plan.clone(),
            };
            let lazy = crate::session::cursor::Lazy::new(
                ctx,
                plan,
                std::rc::Rc::new(Vec::new()),
                None,
                ctx.child(&[]).keep(),
            )
            .with_params(params.to_vec())
            .for_cursor(ctx, scroll)?;
            Ok(Cursor::new_lazy(
                bq.cols.to_vec(),
                lazy,
                keyed.map(|k| k.1),
                hold,
                scroll,
                text.to_string(),
                created,
            ))
        })?;
        let mut c = c;
        c.subxact = self.txn.as_ref().map_or(0, |t| t.borrow().subtxn_depth());
        c.rels = bq.perms.rels.iter().map(|r| r.oid).collect();
        c.row_marks = row_marks;
        c.simple = planned.map(|p| p.scans);
        self.state
            .cursors
            .borrow_mut()
            .insert(s.portalname.clone(), c);
        Ok(QueryResult::command("DECLARE CURSOR"))
    }

    pub(super) fn fetch_stmt(&mut self, s: &pb::FetchStmt) -> Result<QueryResult> {
        let dir =
            pb::FetchDirection::try_from(s.direction).unwrap_or(pb::FetchDirection::FetchForward);
        let got = self.with_ctx(&[], |ctx| {
            crate::session::cursor::fetch(ctx, &s.portalname, dir, s.how_many, !s.ismove)
        })?;
        let Some((out, cols, n)) = got else {
            if let Some(r) = self.fetch_protocol_portal(s)? {
                return Ok(r);
            }
            return Err(Error::new(
                code::INVALID_CURSOR_NAME,
                format!("cursor \"{}\" does not exist", s.portalname),
            ));
        };
        if s.ismove {
            return Ok(QueryResult::command(format!("MOVE {n}")));
        }
        let tag = format!("FETCH {}", out.len());
        Ok(QueryResult::rows(cols, out, tag))
    }

    pub(super) fn close_cursor(&mut self, s: &pb::ClosePortalStmt) -> Result<QueryResult> {
        if s.portalname.is_empty() {
            // (PortalHashTableDeleteAll: the protocol's portals too.)
            for name in self.portals.names() {
                self.close_portal(&name)?;
            }
            let cursors = std::mem::take(&mut *self.state.cursors.borrow_mut());
            cursors.into_values().try_for_each(super::cursor::Cursor::close)?;
            return Ok(QueryResult::command("CLOSE CURSOR ALL"));
        }
        if self.portals.contains_key(&s.portalname) {
            self.close_portal(&s.portalname)?;
            return Ok(QueryResult::command("CLOSE CURSOR"));
        }
        let cursor = self.state.cursors.borrow_mut().remove(&s.portalname);
        // (Its postgres_fdw scans' remote cursors: EndForeignScan.)
        let declared = !self.state.remote.borrow().fdw.declared.is_empty();
        if declared && let Some(lazy) = cursor.as_ref().and_then(|c| c.lazy.as_ref()) {
            self.with_ctx(&[], |ctx| lazy.end_foreign_scans(ctx))?;
        }
        match cursor {
            Some(c) => c.close()?,
            None => return Err(Error::new(
                code::INVALID_CURSOR_NAME,
                format!("cursor \"{}\" does not exist", s.portalname),
            )
            .routine_at("PerformPortalClose", 250)),
        }
        Ok(QueryResult::command("CLOSE CURSOR"))
    }

    // ── DISCARD ──

    pub(super) fn discard_stmt(&mut self, s: &pb::DiscardStmt) -> Result<QueryResult> {
        use pb::DiscardMode as M;
        match M::try_from(s.target).unwrap_or(M::DiscardAll) {
            M::DiscardAll => {
                if self.in_block() {
                    return Err(Error::new(
                        code::ACTIVE_SQL_TRANSACTION,
                        "DISCARD ALL cannot run inside a transaction block",
                    ));
                }
                // As DiscardAll: back to the login role first (what drops the temporary
                // tables then), then every other setting.
                self.set_role("session_authorization", None, false, false, "RESET")?;
                self.state.settings.borrow_mut().reset_all();
                self.prepared.retain(|n, _| n.is_empty());
                self.prepared_listed = false;
                self.state.prepared_sql.borrow_mut().clear();
                self.portals.clear();
                self.state.cursors.borrow_mut().clear();
                self.state.listen_actions.borrow_mut().clear();
                self.state.db.notify.unlisten(self.state.pid, None);
                self.state.release_advisory();
                self.state.currval.borrow_mut().clear();
                self.state.lastval.set(None);
                self.state.seq_cache.borrow_mut().clear();
                self.drop_temp_tables()?;
                Ok(QueryResult::command("DISCARD ALL"))
            }
            M::DiscardPlans => {
                for p in self.prepared.values() {
                    *p.bound.lock() = None;
                }
                Ok(QueryResult::command("DISCARD PLANS"))
            }
            M::DiscardSequences => {
                self.state.currval.borrow_mut().clear();
                self.state.lastval.set(None);
                self.state.seq_cache.borrow_mut().clear();
                Ok(QueryResult::command("DISCARD SEQUENCES"))
            }
            M::DiscardTemp => {
                self.drop_temp_tables()?;
                Ok(QueryResult::command("DISCARD TEMP"))
            }
            _ => Ok(QueryResult::command("DISCARD")),
        }
    }

    /// Drop this session's temporary tables.
    pub(crate) fn drop_temp_tables(&mut self) -> Result<()> {
        self.drop_temp_objects(false)
    }

    /// Drop the temporary objects of this session's temporary schema, or (`all`) of every
    /// session's (the last session of a database leaving: the others are gone). Quietly, as
    /// RemoveTempRelations deletes (PERFORM_DELETION_QUIETLY): no notices are sent.
    /// A crashed server's temporary objects in this session's pg_temp_N go before the
    /// session uses it (in its startup transaction).
    pub(crate) fn drop_leftover_temp_objects(&mut self) {
        let own = self.state.temp_schema();
        let cat = self.state.db.catalog();
        let left = cat.schema_by_name(&own).is_some_and(|s| cat.tables.values().any(|t| t.temporary && t.schema == s.oid));
        drop(cat);
        if left {
            self.state.definer.borrow_mut().push(crate::catalog::BOOTSTRAP_SUPERUSER_OID);
            let _ = self.drop_temp_objects(false);
            self.state.definer.borrow_mut().pop();
        }
    }

    pub(crate) fn drop_temp_objects(&mut self, all: bool) -> Result<()> {
        let held = self.state.notice_hold.replace(self.state.notice_hold.get() + 1);
        let r = self.drop_temp_objects_quietly(all);
        self.state.notice_hold.set(held);
        r
    }

    fn drop_temp_objects_quietly(&mut self, all: bool) -> Result<()> {
        let own = self.state.temp_schema();
        let in_scope = |name: &str| {
            if all {
                name.starts_with("pg_temp_")
            } else {
                name == own
            }
        };
        let cat = self.state.db.catalog();
        let names: Vec<String> = cat
            .tables
            .values()
            .filter(|t| t.temporary && in_scope(cat.schema_name(t.schema)))
            .map(|t| {
                format!(
                    "{}.{}",
                    quote_ident(cat.schema_name(t.schema)),
                    quote_ident(&t.name)
                )
            })
            .collect();
        drop(cat);
        // (RemoveTempRelations deletes quietly: no "drop cascades to" notices.)
        if !names.is_empty() {
            let before = self.notices.len();
            let sql = format!("DROP TABLE IF EXISTS {} CASCADE", names.join(", "));
            for p in self.parse(&sql)? {
                self.execute_here(&p)?;
            }
            self.end_batch()?;
            self.notices.truncate(before);
        }
        // Then what else is left in the schema (ResetTempTableNamespace empties it): views,
        // sequences, functions and types of their own.
        let cat = self.state.db.catalog();
        let qualified = |schema: u32, name: &str| {
            format!("{}.{}", quote_ident(cat.schema_name(schema)), quote_ident(name))
        };
        let mut stmts: Vec<String> = Vec::new();
        for (mat, kw) in [(true, "MATERIALIZED VIEW"), (false, "VIEW")] {
            let views: Vec<String> = cat
                .views
                .values()
                .filter(|v| v.materialized == mat && in_scope(cat.schema_name(v.schema)))
                .map(|v| qualified(v.schema, &v.name))
                .collect();
            if !views.is_empty() {
                stmts.push(format!("DROP {kw} IF EXISTS {} CASCADE", views.join(", ")));
            }
        }
        let seqs: Vec<String> = cat
            .sequences
            .values()
            .filter(|q| in_scope(cat.schema_name(q.schema)))
            .map(|q| qualified(q.schema, &q.name))
            .collect();
        if !seqs.is_empty() {
            stmts.push(format!("DROP SEQUENCE IF EXISTS {} CASCADE", seqs.join(", ")));
        }
        let path: Vec<String> = Vec::new();
        for f in cat.functions.values().filter(|f| in_scope(cat.schema_name(f.schema))) {
            stmts.push(format!(
                "DROP ROUTINE IF EXISTS {}({}) CASCADE",
                qualified(f.schema, &f.name),
                cat.param_type_names(f, &path).join(", ")
            ));
        }
        let mut types: Vec<String> = Vec::new();
        for d in cat.domains.values().filter(|d| in_scope(cat.schema_name(d.schema))) {
            types.push(format!("DROP DOMAIN IF EXISTS {} CASCADE", qualified(d.schema, &d.name)));
        }
        for e in cat.enums.values().filter(|e| in_scope(cat.schema_name(e.schema))) {
            types.push(format!("DROP TYPE IF EXISTS {} CASCADE", qualified(e.schema, &e.name)));
        }
        stmts.extend(types);
        drop(cat);
        for sql in stmts {
            // (A view's drop may have taken a sequence along: no "skipping" notices.)
            let before = self.notices.len();
            let held = self.state.notice_hold.replace(self.state.notice_hold.get() + 1);
            let r = (|| {
                for p in self.parse(&sql)? {
                    self.execute_here(&p)?;
                }
                self.end_batch()
            })();
            self.state.notice_hold.set(held);
            r?;
            self.notices.truncate(before);
        }
        Ok(())
    }
}

/// The value of `SET name TO ...` as the setting's text.
/// List parameters whose elements are quoted as identifiers (GUC_LIST_QUOTE).
pub(crate) const LIST_QUOTE: &[&str] = &[
    "search_path",
    "temp_tablespaces",
    "local_preload_libraries",
    "session_preload_libraries",
    "shared_preload_libraries",
    "unix_socket_directories",
];

/// A GUC_LIST_QUOTE value's elements (SplitGUCList): comma-separated, each an identifier
/// that may be double-quoted.
pub(crate) fn split_guc_list(v: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = v.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let mut item = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            while let Some(c) = chars.next() {
                if c == '"' {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        item.push('"');
                        continue;
                    }
                    break;
                }
                item.push(c);
            }
            while chars.peek().is_some_and(|c| *c != ',') {
                chars.next();
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ',' {
                    break;
                }
                item.push(c);
                chars.next();
            }
            item = item.trim_end().to_string();
        }
        out.push(item);
        if chars.next() != Some(',') {
            break;
        }
    }
    out
}

pub(crate) fn set_value(name: &str, args: &[pb::Node]) -> Result<String> {
    // Only list parameters take several values (GUC_LIST_INPUT).
    const LISTS: &[&str] = &[
        "search_path",
        "temp_tablespaces",
        "datestyle",
        "local_preload_libraries",
        "session_preload_libraries",
        "shared_preload_libraries",
        "log_destination",
        "listen_addresses",
        "unix_socket_directories",
        "debug_io_direct",
        "createrole_self_grant",
        "restrict_nonsystem_relation_kind",
        "oauth_validator_libraries",
        "synchronized_standby_slots",
        "plpgsql.extra_errors",
        "plpgsql.extra_warnings",
    ];
    if args.len() > 1
        && !LISTS.contains(&name.to_ascii_lowercase().as_str())
        && super::settings::is_builtin(name)
    {
        return Err(Error::new(
            code::INVALID_PARAMETER_VALUE,
            format!("SET {name} takes only one argument"),
        ));
    }
    let mut parts = Vec::new();
    for a in args {
        let v = match inner(a) {
            Some(NodeEnum::AConst(c)) => match &c.val {
                Some(pb::a_const::Val::Sval(s)) => {
                    // GUC_LIST_QUOTE parameters keep each element an identifier.
                    if LIST_QUOTE.contains(&name.to_ascii_lowercase().as_str())
                        && name != "search_path"
                    {
                        quote_ident(&s.sval)
                    } else if name == "search_path" && !s.sval.starts_with('"') {
                        if s.sval == "$user" {
                            "\"$user\"".to_string()
                        } else {
                            quote_ident(&s.sval)
                        }
                    } else {
                        s.sval.clone()
                    }
                }
                Some(pb::a_const::Val::Ival(i)) => i.ival.to_string(),
                Some(pb::a_const::Val::Fval(f)) => f.fval.clone(),
                Some(pb::a_const::Val::Boolval(b)) => {
                    if b.boolval { "on" } else { "off" }.to_string()
                }
                _ => String::new(),
            },
            // SET TIME ZONE INTERVAL '+02:00' HOUR TO MINUTE
            Some(NodeEnum::TypeCast(tc)) => {
                let v = tc.arg.as_deref().and_then(const_str).unwrap_or_default();
                if name == "timezone" {
                    interval_zone(&v)?
                } else {
                    v
                }
            }
            _ => const_str(a).unwrap_or_default(),
        };
        parts.push(v);
    }
    Ok(parts.join(", "))
}

/// `INTERVAL '+02:00'` as a time zone: a fixed offset, written the POSIX way.
fn interval_zone(v: &str) -> Result<String> {
    let t = v.trim();
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let mut it = rest.split(':');
    let h: i32 = it
        .next()
        .and_then(|x| x.trim().parse().ok())
        .ok_or_else(|| {
            Error::new(
                code::INVALID_PARAMETER_VALUE,
                format!("invalid interval value for time zone: \"{v}\""),
            )
        })?;
    let m: i32 = it.next().and_then(|x| x.trim().parse().ok()).unwrap_or(0);
    // POSIX offsets have the opposite sign.
    let sign = if neg { "+" } else { "-" };
    Ok(if m == 0 {
        format!("<{}{:02}>{sign}{h}", if neg { "-" } else { "+" }, h)
    } else {
        format!(
            "<{}{:02}{:02}>{sign}{h}:{m:02}",
            if neg { "-" } else { "+" },
            h,
            m
        )
    })
}

/// Column name of SHOW: the parameter's canonical spelling.
fn show_name(name: &str) -> String {
    match name {
        "timezone" => "TimeZone".into(),
        "transaction_isolation" => "transaction_isolation".into(),
        n => super::settings::canonical_name(n),
    }
}

/// Resolve a CALL's procedure and bind its arguments (one per parameter, OUT ones included).
pub(crate) fn bind_call(
    ctx: &crate::exec::ExecCtx,
    c: &pb::CallStmt,
    params: &[Value],
) -> Result<(Arc<crate::catalog::Function>, Vec<crate::sql::expr::Expr>)> {
    bind_call_typed(
        ctx,
        c,
        &params
            .iter()
            .map(crate::types::cast::value_type)
            .collect::<Vec<_>>(),
    )
}

/// `bind_call` with parameters of the given types.
pub(crate) fn bind_call_typed(
    ctx: &crate::exec::ExecCtx,
    c: &pb::CallStmt,
    params: &[DataType],
) -> Result<(Arc<crate::catalog::Function>, Vec<crate::sql::expr::Expr>)> {
    let fc = c
        .funccall
        .as_deref()
        .ok_or_else(|| Error::new(code::SYNTAX_ERROR, "syntax error in CALL"))?;
    let fname = crate::sql::binder::ast::names(&fc.funcname);
    let (schema, name) = match fname.as_slice() {
        [n] => (None, n.as_str()),
        [s, n] => (Some(s.as_str()), n.as_str()),
        _ => {
            return Err(Error::new(
                code::SYNTAX_ERROR,
                format!(
                    "improper qualified name (too many dotted names): {}",
                    fname.join(".")
                ),
            ));
        }
    };
    let bind = |ctx: &crate::exec::ExecCtx| {
        let mut b = Binder::new(ctx, params.to_vec());
        // The arguments are evaluated when it runs (an output argument's never is).
        b.unplanned = true;
        let r = b
            .resolve_routine(schema, name, &fc.args, fc.func_variadic, fc.location, true)?
            .expect("CALL resolves or fails");
        Ok((r, b.perms))
    };
    let (r, perms) = crate::sql::binder::perms::locked(ctx, bind(ctx)?, |m| &m.1, bind)?;
    crate::sql::binder::perms::check(&perms, ctx)?;
    Ok(r)
}

/// SET / RESET run inside a function (PL/pgSQL): like the statement, in the current
/// (sub)transaction.
pub(crate) fn routine_set(ctx: &crate::exec::ExecCtx, s: &pb::VariableSetStmt) -> Result<()> {
    use pb::VariableSetKind as K;
    let kind = K::try_from(s.kind).unwrap_or(K::VarSetValue);
    let mut st = ctx.sess.settings.borrow_mut();
    match kind {
        K::VarResetAll => {
            st.reset_all_in(true);
            return Ok(());
        }
        K::VarSetMulti | K::VarSetCurrent => {
            return Err(crate::error::unsupported(format!("SET {} inside a function", s.name)));
        }
        _ => {}
    }
    let name = s.name.as_str();
    if matches!(name, "role" | "session_authorization") {
        return Err(crate::error::unsupported(format!("SET {name} inside a function")));
    }
    let value = match kind {
        K::VarSetDefault | K::VarReset => None,
        _ => Some(set_value(name, &s.args)?),
    };
    let value = match value {
        Some(v) if name.eq_ignore_ascii_case("default_text_search_config") => Some(
            crate::catalog::tsearch::check_ts_config_setting(&ctx.catalog(), &v, &ctx.search_path)?,
        ),
        v => v,
    };
    st.set(name, value.as_deref(), s.is_local, true)
}

impl Session {
    /// LOAD 'library': the engine's modules are built in; loading PL/pgSQL reserves its prefix.
    /// The libraries a session starts with (shared_preload_libraries, then
    /// session_preload_libraries and local_preload_libraries, process_session_preload_libraries):
    /// the ones the engine knows define their parameters; others are skipped with a WARNING.
    pub fn preload_libraries(&mut self) {
        let lists: Vec<String> = ["shared_preload_libraries", "session_preload_libraries", "local_preload_libraries"]
            .iter()
            .filter_map(|n| self.state.settings.borrow().get_raw(n))
            .collect();
        for lib in lists.iter().flat_map(|l| super::settings::parse_list(l)).filter(|l| !l.is_empty()) {
            let name = lib.trim_start_matches("$libdir/").trim_start_matches("plugins/");
            let w = self.state.settings.borrow_mut().load_module(name);
            self.notices.extend(w);
        }
    }

    pub(super) fn load_stmt(&mut self, s: &pb::LoadStmt) -> Result<QueryResult> {
        let lib = s.filename.trim_start_matches("$libdir/");
        let lib = lib.strip_suffix(".so").unwrap_or(lib);
        match lib {
            "plpgsql" => {
                let w = self.state.settings.borrow_mut().reserve_prefix("plpgsql");
                self.notices.extend(w);
            }
            // EXPLAIN's DEBUG and RANGE_TABLE options (RegisterExtensionExplainOption).
            "pg_overexplain" => self.state.overexplain.set(true),
            // Libraries whose effect is their parameters (and, passwordcheck, its hook).
            "auto_explain" | "plugins/auto_explain" | "passwordcheck" | "auth_delay" => {
                let l = lib.trim_start_matches("plugins/");
                let w = self.state.settings.borrow_mut().load_module(l);
                self.notices.extend(w);
            }
            // An extension library the engine implements natively: its parameters.
            l if crate::ext::native::has_library(l) || l == "pg_stat_statements" => {
                let w = self.state.settings.borrow_mut().load_module(l);
                self.notices.extend(w);
            }
            _ => {
                return Err(Error::new(
                    code::UNDEFINED_FILE,
                    format!("could not access file \"{}\": No such file or directory", s.filename),
                ));
            }
        }
        Ok(QueryResult::command("LOAD"))
    }
}
