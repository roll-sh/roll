//! Transactions, locks, SET, prepared statements and upkeep.

use super::*;

const SCOPES: &[Kw] = &[Kw::GLOBAL, Kw::SESSION, Kw::LOCAL, Kw::PERSIST, Kw::PERSIST_ONLY];

impl Parser<'_> {
    /// Statements told by their first word alone.
    #[inline(never)]
    pub fn session_statement(&mut self, kw: Kw) -> Res<StatementKind> {
        let start = self.advance().start;
        let alone = matches!(self.tok.kind, Tok::End | Tok::Semicolon | Tok::Colon);
        match kw {
            Kw::BEGIN => {
                self.eat_kw(Kw::WORK);
                Ok(StatementKind::Begin { snapshot: false, access: None })
            }
            Kw::START => {
                if !self.at_kw(Kw::TRANSACTION) {
                    self.expect_any(&[Kw::REPLICA, Kw::SLAVE, Kw::GROUP_REPLICATION])?;
                    return Ok(self.unsupported("START REPLICA"));
                }
                self.advance();
                self.start_transaction()
            }
            Kw::COMMIT => Ok(StatementKind::Commit(self.completion()?)),
            Kw::ROLLBACK => {
                self.eat_kw(Kw::WORK);
                if self.eat_kw(Kw::TO) {
                    self.eat_kw(Kw::SAVEPOINT);
                    return Ok(StatementKind::RollbackTo(self.ident()?));
                }
                Ok(StatementKind::Rollback(self.completion()?))
            }
            Kw::SAVEPOINT => Ok(StatementKind::Savepoint(self.ident()?)),
            Kw::RELEASE => {
                self.expect_kw(Kw::SAVEPOINT)?;
                Ok(StatementKind::ReleaseSavepoint(self.ident()?))
            }
            Kw::XA => self.xa(),
            Kw::LOCK => {
                if self.eat_kw(Kw::INSTANCE) {
                    self.expect_kw(Kw::FOR)?;
                    self.expect_kw(Kw::BACKUP)?;
                    return Ok(StatementKind::LockInstance);
                }
                self.expect_any(&[Kw::TABLE, Kw::TABLES])?;
                Ok(StatementKind::LockTables(self.list(Self::table_lock)?))
            }
            Kw::UNLOCK => {
                if self.eat_kw(Kw::INSTANCE) {
                    return Ok(StatementKind::UnlockInstance);
                }
                self.expect_any(&[Kw::TABLE, Kw::TABLES])?;
                Ok(StatementKind::UnlockTables)
            }
            Kw::USE => Ok(StatementKind::Use(self.ident()?)),
            Kw::PREPARE => {
                let name = self.ident()?;
                self.expect_kw(Kw::FROM)?;
                let source = if self.at(Tok::UserVar) {
                    PrepareSource::UserVar(self.user_var()?)
                } else {
                    PrepareSource::Text(self.string()?)
                };
                Ok(StatementKind::Prepare { name, source })
            }
            Kw::EXECUTE => {
                let name = self.ident()?;
                let using = if self.eat_kw(Kw::USING) { self.list(Self::user_var)? } else { Vec::new() };
                Ok(StatementKind::Execute { name, using })
            }
            Kw::DEALLOCATE => {
                self.expect_kw(Kw::PREPARE)?;
                Ok(StatementKind::Deallocate(self.ident()?))
            }
            Kw::KILL => {
                let query = self.eat_any(&[Kw::CONNECTION, Kw::QUERY]) == Some(Kw::QUERY);
                Ok(StatementKind::Kill { query, id: Box::new(self.expr()?) })
            }
            Kw::HELP => Ok(StatementKind::Help(self.ident_or_text()?.name.into_bytes())),
            Kw::FLUSH => self.flush(),
            Kw::RESTART if self.at(Tok::End) => Ok(self.unsupported("RESTART")),
            Kw::SHUTDOWN if self.at(Tok::End) => Ok(self.unsupported("SHUTDOWN")),
            // These say more than their first word.
            Kw::RESET | Kw::CHANGE | Kw::STOP | Kw::PURGE | Kw::BINLOG | Kw::INSTALL | Kw::UNINSTALL | Kw::CLONE
            | Kw::CACHE | Kw::IMPORT
                if alone =>
            {
                Err(self.error())
            }
            Kw::RESET => Ok(self.unsupported("RESET")),
            Kw::CHANGE => Ok(self.unsupported("CHANGE REPLICATION SOURCE")),
            Kw::STOP => Ok(self.unsupported("STOP REPLICA")),
            Kw::PURGE => Ok(self.unsupported("PURGE BINARY LOGS")),
            Kw::BINLOG => Ok(self.unsupported("BINLOG")),
            Kw::INSTALL => Ok(self.unsupported("INSTALL")),
            Kw::UNINSTALL => Ok(self.unsupported("UNINSTALL")),
            Kw::CLONE => Ok(self.unsupported("CLONE")),
            Kw::CACHE => Ok(self.unsupported("CACHE INDEX")),
            Kw::IMPORT => Ok(self.unsupported("IMPORT TABLE")),
            _ => Err(self.error_at(start)),
        }
    }

    fn start_transaction(&mut self) -> Res<StatementKind> {
        let mut snapshot = false;
        let mut access = None;
        if self.at_any(&[Kw::WITH, Kw::READ]) {
            loop {
                if self.eat_kws(&[Kw::WITH, Kw::CONSISTENT, Kw::SNAPSHOT])? {
                    snapshot = true;
                } else {
                    let mode = self.access()?;
                    if access.is_some_and(|other| other != mode) {
                        return Err(self.error());
                    }
                    access = Some(mode);
                }
                if !self.eat(Tok::Comma) {
                    break;
                }
            }
        }
        Ok(StatementKind::Begin { snapshot, access })
    }

    /// `READ ONLY`, `READ WRITE`
    fn access(&mut self) -> Res<Access> {
        self.expect_kw(Kw::READ)?;
        Ok(match self.expect_any(&[Kw::ONLY, Kw::WRITE])? {
            Kw::ONLY => Access::ReadOnly,
            _ => Access::ReadWrite,
        })
    }

    /// `[WORK] [AND [NO] CHAIN] [[NO] RELEASE]`
    fn completion(&mut self) -> Res<Completion> {
        self.eat_kw(Kw::WORK);
        let mut completion = Completion::default();
        if self.eat_kw(Kw::AND) {
            let no = self.eat_kw(Kw::NO);
            self.expect_kw(Kw::CHAIN)?;
            completion.chain = Some(!no);
        }
        if self.at_any(&[Kw::NO, Kw::RELEASE]) {
            let start = self.tok.start;
            let no = self.eat_kw(Kw::NO);
            self.expect_kw(Kw::RELEASE)?;
            completion.release = Some(!no);
            if !no && completion.chain == Some(true) {
                return Err(self.error_at(start));
            }
        }
        Ok(completion)
    }

    fn xa(&mut self) -> Res<StatementKind> {
        Ok(StatementKind::Xa(match self.tok.kind {
            Tok::Kw(Kw::START | Kw::BEGIN) => {
                self.advance();
                let xid = self.xid()?;
                let join = self.eat_any(&[Kw::JOIN, Kw::RESUME]).map(|kw| match kw {
                    Kw::JOIN => XaJoin::Join,
                    _ => XaJoin::Resume,
                });
                Xa::Start { xid, join }
            }
            Tok::Kw(Kw::END) => {
                self.advance();
                let xid = self.xid()?;
                let mut suspend = None;
                if self.eat_kw(Kw::SUSPEND) {
                    let migrate = self.eat_kws(&[Kw::FOR, Kw::MIGRATE])?;
                    suspend = Some(if migrate { XaSuspend::SuspendForMigrate } else { XaSuspend::Suspend });
                }
                Xa::End { xid, suspend }
            }
            Tok::Kw(Kw::PREPARE) => {
                self.advance();
                Xa::Prepare(self.xid()?)
            }
            Tok::Kw(Kw::COMMIT) => {
                self.advance();
                Xa::Commit { xid: self.xid()?, one_phase: self.eat_kws(&[Kw::ONE, Kw::PHASE])? }
            }
            Tok::Kw(Kw::ROLLBACK) => {
                self.advance();
                Xa::Rollback(self.xid()?)
            }
            _ => {
                self.expect_kw(Kw::RECOVER)?;
                Xa::Recover { convert_xid: self.eat_kws(&[Kw::CONVERT, Kw::XID])? }
            }
        }))
    }

    fn xid(&mut self) -> Res<Xid> {
        let part = |p: &mut Self| {
            let start = p.tok.start;
            // At most 64 bytes.
            let bytes = if p.at(Tok::String) {
                p.string()?
            } else {
                match p.literal()? {
                    Literal::Hex { value, charset: None } | Literal::Bit { value, charset: None, .. } => value.into(),
                    _ => return Err(p.error_at(start)),
                }
            };
            if bytes.len() > 64 { Err(p.error()) } else { Ok(bytes) }
        };
        let global = part(self)?;
        let branch = if self.eat(Tok::Comma) { part(self)? } else { Vec::new() };
        let format = if self.eat(Tok::Comma) { self.number32()? } else { 1 };
        Ok(Xid { global, branch, format })
    }

    fn table_lock(&mut self) -> Res<TableLock> {
        let table = self.object_name()?;
        let alias = self.table_alias()?;
        let kind = if self.eat_kw(Kw::READ) {
            if self.eat_kw(Kw::LOCAL) { TableLockKind::ReadLocal } else { TableLockKind::Read }
        } else {
            self.expect_kw(Kw::WRITE)?;
            TableLockKind::Write
        };
        Ok(TableLock { table, alias, kind })
    }

    // SET.

    pub fn set(&mut self) -> Res<StatementKind> {
        self.advance();
        let next = self.peek(1);
        // Each of these words is a variable's name too, with an `=` after it.
        let assigned = matches!(next, Tok::Eq | Tok::Assign);
        let after_assigned = matches!(self.peek(2), Tok::Eq | Tok::Assign);
        match self.tok.kind {
            Tok::Kw(Kw::PASSWORD) if next != Tok::Assign => {
                self.advance();
                return self.set_password();
            }
            Tok::Kw(Kw::ROLE) if !assigned => {
                self.advance();
                return Ok(StatementKind::SetRole(self.role_choice(true)?));
            }
            Tok::Kw(Kw::DEFAULT) => {
                self.advance();
                self.expect_kw(Kw::ROLE)?;
                let roles = self.role_choice(false)?;
                self.expect_kw(Kw::TO)?;
                return Ok(StatementKind::SetDefaultRole { roles, users: self.list(Self::account)? });
            }
            Tok::Kw(Kw::RESOURCE) if next == Tok::Kw(Kw::GROUP) => {
                return Ok(self.unsupported("SET RESOURCE GROUP"));
            }
            Tok::Kw(Kw::TRANSACTION) if !assigned => {
                return self.set_transaction(None);
            }
            Tok::Kw(kw @ (Kw::GLOBAL | Kw::SESSION | Kw::LOCAL))
                if next == Tok::Kw(Kw::TRANSACTION) && !after_assigned =>
            {
                self.advance();
                let scope = if kw == Kw::GLOBAL { Scope::Global } else { Scope::Session };
                return self.set_transaction(Some(scope));
            }
            _ => {}
        }
        Ok(StatementKind::Set(self.list(Self::set_item)?))
    }

    /// From TRANSACTION on.
    fn set_transaction(&mut self, scope: Option<Scope>) -> Res<StatementKind> {
        self.advance();
        let (mut isolation, mut access) = (None, None);
        loop {
            if isolation.is_none() && self.eat_kws(&[Kw::ISOLATION, Kw::LEVEL])? {
                isolation = Some(if self.eat_kws(&[Kw::REPEATABLE, Kw::READ])? {
                    Isolation::RepeatableRead
                } else if self.eat_kw(Kw::SERIALIZABLE) {
                    Isolation::Serializable
                } else {
                    self.expect_kw(Kw::READ)?;
                    match self.expect_any(&[Kw::COMMITTED, Kw::UNCOMMITTED])? {
                        Kw::COMMITTED => Isolation::ReadCommitted,
                        _ => Isolation::ReadUncommitted,
                    }
                });
            } else if access.is_none() {
                access = Some(self.access()?);
            } else {
                return Err(self.error());
            }
            if !self.eat(Tok::Comma) {
                return Ok(StatementKind::SetTransaction { scope, isolation, access });
            }
        }
    }

    fn set_item(&mut self) -> Res<SetItem> {
        if self.at(Tok::UserVar) {
            let name = self.user_var()?;
            self.set_equals()?;
            return Ok(SetItem::UserVar { name, value: self.expr()? });
        }
        if self.at_kw(Kw::NAMES) {
            self.advance();
            let charset = self.or_default(Self::charset_name)?;
            let collate = if charset.is_some() && self.eat_kw(Kw::COLLATE) { Some(self.charset_name()?) } else { None };
            return Ok(SetItem::Names { charset, collate });
        }
        // `charset` is a variable's name too.
        let assigned = matches!(self.peek(1), Tok::Eq | Tok::Assign);
        if !assigned && self.eat_charset()? {
            return Ok(SetItem::Charset(self.or_default(Self::charset_name)?));
        }
        let mut scope = None;
        if self.eat(Tok::SystemVar) {
            // `@@x`, `@@global.x`
            scope = Some(Scope::Session);
            if let Some(found) = self.scope_word() {
                scope = Some(found);
                self.expect(Tok::Dot)?;
            }
        } else if let Some(found) = self.scope_word() {
            scope = Some(found);
            if self.at_any(SCOPES) {
                return Err(self.error());
            }
        }
        // After a dot the lexer gives no keywords.
        let first = self.ident()?;
        let (base, name) = if self.at(Tok::Dot) { (Some(first), self.after_dot()?) } else { (None, first) };
        self.set_equals()?;
        let value = self.set_value()?;
        Ok(SetItem::Variable { scope, base, name, value })
    }

    fn scope_word(&mut self) -> Option<Scope> {
        self.eat_any(SCOPES).map(|kw| match kw {
            Kw::GLOBAL => Scope::Global,
            Kw::PERSIST => Scope::Persist,
            Kw::PERSIST_ONLY => Scope::PersistOnly,
            _ => Scope::Session,
        })
    }

    fn set_equals(&mut self) -> Res<()> {
        if self.eat(Tok::Assign) { Ok(()) } else { self.expect(Tok::Eq) }
    }

    /// A variable's value: `None` is DEFAULT, and a bare word a string. In a stored program a word may
    /// be a variable, so it stays a column there.
    fn set_value(&mut self) -> Res<Option<Expr>> {
        let start = self.tok.start;
        if self.at_kw(Kw::DEFAULT) && self.peek(1) != Tok::LParen {
            self.advance();
            return Ok(None);
        }
        let alone = matches!(self.peek(1), Tok::Comma | Tok::Semicolon | Tok::End);
        if self.at_any(&[Kw::ON, Kw::ALL, Kw::BINARY, Kw::ROW, Kw::SYSTEM]) && alone {
            let value = self.any_word()?.name.into_bytes();
            let kind = ExprKind::Literal(Literal::String { value: value.into(), charset: None });
            return Ok(Some(Expr { kind, span: self.since(start) }));
        }
        let mut expr = self.expr()?;
        if self.program.is_none()
            && let ExprKind::Column(ColumnName { schema: None, table: None, name }) = expr.kind
        {
            expr.kind = ExprKind::Literal(Literal::String { value: name.name.into_bytes().into(), charset: None });
        }
        Ok(Some(expr))
    }

    // Upkeep.

    pub fn maintenance(&mut self) -> Res<StatementKind> {
        let kw = self.advance().kind;
        let logged = matches!(kw, Tok::Kw(Kw::ANALYZE | Kw::OPTIMIZE | Kw::REPAIR));
        let local = logged && self.eat_any(&[Kw::NO_WRITE_TO_BINLOG, Kw::LOCAL]).is_some();
        self.expect_any(&[Kw::TABLE, Kw::TABLES])?;
        let tables = self.list(Self::object_name)?;
        let task = match kw {
            Tok::Kw(Kw::ANALYZE) => self.analyze_task()?,
            Tok::Kw(Kw::OPTIMIZE) => MaintenanceTask::Optimize,
            Tok::Kw(Kw::CHECK) => MaintenanceTask::Check(self.check_options()?),
            Tok::Kw(Kw::REPAIR) => {
                let (mut quick, mut extended, mut use_frm) = (false, false, false);
                while let Some(kw) = self.eat_any(&[Kw::QUICK, Kw::EXTENDED, Kw::USE_FRM]) {
                    match kw {
                        Kw::QUICK => quick = true,
                        Kw::EXTENDED => extended = true,
                        _ => use_frm = true,
                    }
                }
                MaintenanceTask::Repair { quick, extended, use_frm }
            }
            _ => {
                let option = self.eat_any(&[Kw::QUICK, Kw::EXTENDED]);
                MaintenanceTask::Checksum {
                    quick: option == Some(Kw::QUICK),
                    extended: option == Some(Kw::EXTENDED),
                }
            }
        };
        Ok(StatementKind::TableMaintenance(Box::new(TableMaintenance { task, local, tables })))
    }

    fn analyze_task(&mut self) -> Res<MaintenanceTask> {
        if self.eat_kws(&[Kw::DROP, Kw::HISTOGRAM, Kw::ON])? {
            return Ok(MaintenanceTask::DropHistogram { columns: self.list(Self::ident)? });
        }
        if !self.eat_kws(&[Kw::UPDATE, Kw::HISTOGRAM, Kw::ON])? {
            return Ok(MaintenanceTask::Analyze);
        }
        let columns = self.list(Self::ident)?;
        let mut data = None;
        let mut buckets = None;
        if self.eat_kws(&[Kw::USING, Kw::DATA])? {
            data = Some(self.string()?);
        } else if self.eat_kw(Kw::WITH) {
            buckets = Some(self.number()?);
            self.expect_kw(Kw::BUCKETS)?;
        }
        let auto_update = self.eat_any(&[Kw::AUTO, Kw::MANUAL]).map(|kw| kw == Kw::AUTO);
        if auto_update.is_some() {
            self.expect_kw(Kw::UPDATE)?;
        }
        Ok(MaintenanceTask::UpdateHistogram { columns, buckets, auto_update, data })
    }

    pub fn check_options(&mut self) -> Res<Vec<CheckOptionKind>> {
        let mut options = Vec::new();
        loop {
            options.push(match self.tok.kind {
                Tok::Kw(Kw::FOR) => {
                    self.advance();
                    if !self.at_kw(Kw::UPGRADE) {
                        return Err(self.error());
                    }
                    CheckOptionKind::ForUpgrade
                }
                Tok::Kw(Kw::QUICK) => CheckOptionKind::Quick,
                Tok::Kw(Kw::FAST) => CheckOptionKind::Fast,
                Tok::Kw(Kw::MEDIUM) => CheckOptionKind::Medium,
                Tok::Kw(Kw::EXTENDED) => CheckOptionKind::Extended,
                Tok::Kw(Kw::CHANGED) => CheckOptionKind::Changed,
                _ => return Ok(options),
            });
            self.advance();
        }
    }

    fn flush(&mut self) -> Res<StatementKind> {
        let local = self.eat_any(&[Kw::NO_WRITE_TO_BINLOG, Kw::LOCAL]).is_some();
        if self.at_any(&[Kw::TABLE, Kw::TABLES]) {
            self.advance();
            let mut tables = Vec::new();
            if self.at_ident() {
                tables = self.list(Self::object_name)?;
            }
            if tables.is_empty() && self.at_kw(Kw::FOR) {
                return Err(ParseError::near("No tables used", self.sql, self.tok.start));
            }
            let lock = if self.eat_kws(&[Kw::WITH, Kw::READ, Kw::LOCK])? {
                Some(FlushLock::ReadLock)
            } else if self.eat_kws(&[Kw::FOR, Kw::EXPORT])? {
                Some(FlushLock::ForExport)
            } else {
                None
            };
            return Ok(StatementKind::Flush { local, what: vec![Flush::Tables { tables, lock }] });
        }
        let what = self.list(|p| {
            let kinds = [
                Kw::PRIVILEGES, Kw::STATUS, Kw::USER_RESOURCES, Kw::OPTIMIZER_COSTS, Kw::LOGS, Kw::BINARY, Kw::ENGINE,
                Kw::ERROR, Kw::GENERAL, Kw::RELAY, Kw::SLOW,
            ];
            Ok(match p.expect_any(&kinds)? {
                Kw::PRIVILEGES => Flush::Privileges,
                Kw::STATUS => Flush::Status,
                Kw::USER_RESOURCES => Flush::UserResources,
                Kw::OPTIMIZER_COSTS => Flush::OptimizerCosts,
                Kw::LOGS => Flush::Logs(None),
                kind => {
                    p.expect_kw(Kw::LOGS)?;
                    Flush::Logs(Some(kind.text()))
                }
            })
        })?;
        Ok(StatementKind::Flush { local, what })
    }
}
