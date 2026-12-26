//! CREATE, ALTER, DROP and RENAME of everything but a table's insides.

use super::program::Scope as ProgramScope;
use super::*;

/// What `CREATE` may say before VIEW, TRIGGER, PROCEDURE, FUNCTION or EVENT.
#[derive(Default)]
struct Prefix {
    or_replace: bool,
    algorithm: Option<ViewAlgorithm>,
    definer: Option<Account>,
    security: Option<Security>,
}

impl Prefix {
    fn only_definer(&self) -> bool {
        !self.or_replace && self.algorithm.is_none() && self.security.is_none()
    }

    fn is_empty(&self) -> bool {
        self.only_definer() && self.definer.is_none()
    }
}

impl Parser<'_> {
    /// Passes the rest of a statement that isn't read further.
    pub fn unsupported(&mut self, what: &'static str) -> StatementKind {
        while !matches!(self.tok.kind, Tok::End | Tok::Semicolon | Tok::Bad) {
            self.advance();
        }
        StatementKind::Unsupported(what)
    }

    fn prefix(&mut self) -> Res<Prefix> {
        let mut prefix = Prefix { or_replace: self.eat_kws(&[Kw::OR, Kw::REPLACE])?, ..Prefix::default() };
        if self.eat_kw(Kw::ALGORITHM) {
            self.expect(Tok::Eq)?;
            prefix.algorithm = Some(match self.expect_any(&[Kw::UNDEFINED, Kw::MERGE, Kw::TEMPTABLE])? {
                Kw::UNDEFINED => ViewAlgorithm::Undefined,
                Kw::MERGE => ViewAlgorithm::Merge,
                _ => ViewAlgorithm::TempTable,
            });
        }
        if self.eat_kw(Kw::DEFINER) {
            self.expect(Tok::Eq)?;
            prefix.definer = Some(self.account()?);
        }
        if self.eat_kws(&[Kw::SQL, Kw::SECURITY])? {
            prefix.security = Some(self.security()?);
        }
        Ok(prefix)
    }

    /// After `SQL SECURITY`.
    fn security(&mut self) -> Res<Security> {
        Ok(match self.expect_any(&[Kw::DEFINER, Kw::INVOKER])? {
            Kw::DEFINER => Security::Definer,
            _ => Security::Invoker,
        })
    }

    #[inline(never)]
    pub fn create(&mut self) -> Res<StatementKind> {
        let start = self.advance().start;
        let prefix = self.prefix()?;
        let Tok::Kw(kw) = self.tok.kind else { return Err(self.error()) };
        match kw {
            Kw::VIEW => return self.create_view(prefix).map(|view| StatementKind::CreateView(Box::new(view))),
            Kw::TRIGGER if prefix.only_definer() => return self.create_trigger(prefix.definer),
            Kw::PROCEDURE | Kw::FUNCTION if prefix.only_definer() => return self.create_routine(prefix.definer),
            Kw::EVENT if prefix.only_definer() => return self.create_event(prefix.definer),
            _ if !prefix.is_empty() => {
                // `CREATE OR REPLACE SPATIAL REFERENCE SYSTEM`
                if kw == Kw::SPATIAL && self.peek(1) == Tok::Kw(Kw::REFERENCE) {
                    return Ok(self.unsupported("CREATE SPATIAL REFERENCE SYSTEM"));
                }
                return Err(self.error());
            }
            _ => {}
        }
        self.advance();
        match kw {
            Kw::DATABASE | Kw::SCHEMA => {
                let if_not_exists = self.if_not_exists()?;
                let name = self.ident()?;
                Ok(StatementKind::CreateDatabase { if_not_exists, name, options: self.database_options()? })
            }
            Kw::TABLE => self.create_table(false),
            Kw::TEMPORARY => {
                self.expect_kw(Kw::TABLE)?;
                self.create_table(true)
            }
            Kw::INDEX => self.create_index(IndexKind::Plain, start),
            Kw::UNIQUE | Kw::FULLTEXT => {
                self.expect_kw(Kw::INDEX)?;
                self.create_index(if kw == Kw::UNIQUE { IndexKind::Unique } else { IndexKind::FullText }, start)
            }
            Kw::SPATIAL if self.at_kw(Kw::REFERENCE) => Ok(self.unsupported("CREATE SPATIAL REFERENCE SYSTEM")),
            Kw::SPATIAL => {
                self.expect_kw(Kw::INDEX)?;
                self.create_index(IndexKind::Spatial, start)
            }
            Kw::USER => self.create_user(),
            Kw::ROLE => {
                let if_not_exists = self.if_not_exists()?;
                Ok(StatementKind::CreateRole { if_not_exists, roles: self.list(Self::role)? })
            }
            Kw::AGGREGATE => {
                self.expect_kw(Kw::FUNCTION)?;
                Ok(self.unsupported("CREATE FUNCTION ... SONAME"))
            }
            Kw::TABLESPACE => Ok(self.unsupported("CREATE TABLESPACE")),
            Kw::UNDO => Ok(self.unsupported("CREATE UNDO TABLESPACE")),
            Kw::LOGFILE => Ok(self.unsupported("CREATE LOGFILE GROUP")),
            Kw::SERVER => Ok(self.unsupported("CREATE SERVER")),
            Kw::RESOURCE => Ok(self.unsupported("CREATE RESOURCE GROUP")),
            _ => Err(self.error_at(self.last_start(kw))),
        }
    }

    /// Where the word that was just passed began.
    fn last_start(&self, kw: Kw) -> usize {
        self.last_end - kw.text().len()
    }

    fn database_options(&mut self) -> Res<Vec<DatabaseOption>> {
        let mut options = Vec::new();
        loop {
            let default = self.eat_kw(Kw::DEFAULT);
            options.push(if self.eat_charset()? {
                self.eat_eq();
                DatabaseOption::Charset(self.charset_name()?)
            } else if self.eat_kw(Kw::COLLATE) {
                self.eat_eq();
                DatabaseOption::Collate(self.charset_name()?)
            } else if self.eat_kw(Kw::ENCRYPTION) {
                self.eat_eq();
                DatabaseOption::Encryption(self.string()?)
            } else if !default && self.eat_kws(&[Kw::READ, Kw::ONLY])? {
                self.eat_eq();
                DatabaseOption::ReadOnly(self.or_default(Self::flag)?)
            } else if default {
                return Err(self.error());
            } else {
                return Ok(options);
            });
        }
    }

    fn create_index(&mut self, kind: IndexKind, start: usize) -> Res<StatementKind> {
        let name = self.ident()?;
        let using = self.index_using()?;
        self.expect_kw(Kw::ON)?;
        let table = self.object_name()?;
        let mut index = self.index_rest(kind, None, Some(name), start)?;
        index.options.using = index.options.using.or(using);
        let (algorithm, lock) = self.algorithm_and_lock()?;
        Ok(StatementKind::CreateIndex(Box::new(CreateIndex { table, index, algorithm, lock })))
    }

    /// `ALGORITHM = …` and `LOCK = …`, in either order.
    fn algorithm_and_lock(&mut self) -> Res<(Option<AlterAlgorithm>, Option<AlterLock>)> {
        let first = self.alter_algorithm()?;
        let lock = self.alter_lock()?;
        let algorithm = if first.is_none() { self.alter_algorithm()? } else { first };
        Ok((algorithm, lock))
    }

    /// From VIEW on.
    fn create_view(&mut self, prefix: Prefix) -> Res<CreateView> {
        self.advance();
        let if_not_exists = self.if_not_exists()?;
        let name = self.object_name()?;
        let columns = if self.at(Tok::LParen) { self.idents()? } else { Vec::new() };
        self.expect_kw(Kw::AS)?;
        if !self.at_query() && !self.at(Tok::LParen) {
            return Err(self.error());
        }
        let query = Box::new(self.query()?);
        if query.into.is_some() {
            return Err(ParseError::new(1350, "HY000", "View's SELECT contains a 'INTO' clause"));
        }
        let mut check_option = None;
        if self.eat_kw(Kw::WITH) {
            let local = self.eat_any(&[Kw::CASCADED, Kw::LOCAL]) == Some(Kw::LOCAL);
            self.expect_kws(&[Kw::CHECK, Kw::OPTION])?;
            check_option = Some(if local { CheckOption::Local } else { CheckOption::Cascaded });
        }
        Ok(CreateView {
            or_replace: prefix.or_replace,
            if_not_exists,
            algorithm: prefix.algorithm,
            definer: prefix.definer,
            security: prefix.security,
            name,
            columns,
            query,
            check_option,
        })
    }

    fn create_trigger(&mut self, definer: Option<Account>) -> Res<StatementKind> {
        self.advance();
        let if_not_exists = self.if_not_exists()?;
        let name = self.object_name()?;
        let time = match self.expect_any(&[Kw::BEFORE, Kw::AFTER])? {
            Kw::BEFORE => TriggerTime::Before,
            _ => TriggerTime::After,
        };
        let event = match self.expect_any(&[Kw::INSERT, Kw::UPDATE, Kw::DELETE])? {
            Kw::INSERT => TriggerEvent::Insert,
            Kw::UPDATE => TriggerEvent::Update,
            _ => TriggerEvent::Delete,
        };
        self.expect_kw(Kw::ON)?;
        let table = self.object_name()?;
        self.expect_kws(&[Kw::FOR, Kw::EACH, Kw::ROW])?;
        // `BEGIN` alone after FOLLOWS would be a trigger's name; either word needs one after it.
        let order = match self.eat_any(&[Kw::FOLLOWS, Kw::PRECEDES]) {
            Some(Kw::FOLLOWS) => Some(TriggerOrder::Follows(self.ident_or_text()?)),
            Some(_) => Some(TriggerOrder::Precedes(self.ident_or_text()?)),
            None => None,
        };
        let body = self.body("TRIGGER", ProgramScope::default(), &name)?;
        Ok(StatementKind::CreateTrigger(Box::new(CreateTrigger {
            if_not_exists,
            definer,
            name,
            time,
            event,
            table,
            order,
            body,
        })))
    }

    fn create_routine(&mut self, definer: Option<Account>) -> Res<StatementKind> {
        let function = self.advance().kind == Tok::Kw(Kw::FUNCTION);
        let if_not_exists = self.if_not_exists()?;
        let name = self.object_name()?;
        if function && self.at_kw(Kw::RETURNS) {
            return Ok(self.unsupported("CREATE FUNCTION ... SONAME"));
        }
        let params = self.in_parens(|p| {
            if p.at(Tok::RParen) { Ok(Vec::new()) } else { p.list(|p| p.routine_param(function)) }
        })?;
        let mut returns = None;
        if function {
            self.expect_kw(Kw::RETURNS)?;
            returns = Some(self.data_type()?);
        }
        let characteristics = self.characteristics(true)?;
        let scope = if function { ProgramScope::function() } else { ProgramScope::default() };
        let body = self.body(if function { "FUNCTION" } else { "PROCEDURE" }, scope, &name)?;
        Ok(StatementKind::CreateRoutine(Box::new(CreateRoutine {
            if_not_exists,
            definer,
            name,
            params,
            returns,
            characteristics,
            body,
        })))
    }

    fn routine_param(&mut self, function: bool) -> Res<RoutineParam> {
        let mode = match self.tok.kind {
            Tok::Kw(Kw::IN) if !function => ParamMode::In,
            Tok::Kw(Kw::OUT) if !function => ParamMode::Out,
            Tok::Kw(Kw::INOUT) if !function => ParamMode::InOut,
            _ => {
                let name = self.ident()?;
                return Ok(RoutineParam { mode: ParamMode::In, name, ty: self.data_type()? });
            }
        };
        self.advance();
        let name = self.ident()?;
        Ok(RoutineParam { mode, name, ty: self.data_type()? })
    }

    /// `create`: DETERMINISTIC may be among them.
    fn characteristics(&mut self, create: bool) -> Res<Characteristics> {
        let mut found = Characteristics::default();
        loop {
            match self.tok.kind {
                Tok::Kw(Kw::COMMENT) => {
                    self.advance();
                    found.comment = Some(self.string()?);
                }
                Tok::Kw(Kw::LANGUAGE) => {
                    self.advance();
                    if !self.eat_kw(Kw::SQL) {
                        let name = self.ident()?.name;
                        return Err(ParseError::unsupported(&format!("LANGUAGE {}", name.to_ascii_uppercase())));
                    }
                }
                Tok::Kw(Kw::DETERMINISTIC) if create => {
                    self.advance();
                    found.deterministic = Some(true);
                }
                Tok::Kw(Kw::NOT) if create => {
                    self.advance();
                    self.expect_kw(Kw::DETERMINISTIC)?;
                    found.deterministic = Some(false);
                }
                Tok::Kw(Kw::CONTAINS) => {
                    self.advance();
                    self.expect_kw(Kw::SQL)?;
                    found.data = Some(DataAccess::ContainsSql);
                }
                Tok::Kw(Kw::NO) => {
                    self.advance();
                    self.expect_kw(Kw::SQL)?;
                    found.data = Some(DataAccess::NoSql);
                }
                Tok::Kw(kw @ (Kw::READS | Kw::MODIFIES)) => {
                    self.advance();
                    self.expect_kws(&[Kw::SQL, Kw::DATA])?;
                    found.data =
                        Some(if kw == Kw::READS { DataAccess::ReadsSqlData } else { DataAccess::ModifiesSqlData });
                }
                Tok::Kw(Kw::SQL) => {
                    self.advance();
                    self.expect_kw(Kw::SECURITY)?;
                    found.security = Some(self.security()?);
                }
                _ => return Ok(found),
            }
        }
    }

    fn create_event(&mut self, definer: Option<Account>) -> Res<StatementKind> {
        self.advance();
        let if_not_exists = self.if_not_exists()?;
        let name = self.object_name()?;
        self.expect_kws(&[Kw::ON, Kw::SCHEDULE])?;
        let schedule = self.schedule()?;
        let preserve = self.completion_preserve()?;
        let status = self.event_status()?;
        let comment = if self.eat_kw(Kw::COMMENT) { Some(self.string()?) } else { None };
        self.expect_kw(Kw::DO)?;
        let body = self.body("EVENT", ProgramScope::default(), &name)?;
        Ok(StatementKind::CreateEvent(Box::new(CreateEvent {
            if_not_exists,
            definer,
            name,
            schedule,
            preserve,
            status,
            comment,
            body,
        })))
    }

    /// `ON COMPLETION [NOT] PRESERVE`
    fn completion_preserve(&mut self) -> Res<Option<bool>> {
        if !(self.at_kw(Kw::ON) && self.peek(1) == Tok::Kw(Kw::COMPLETION)) {
            return Ok(None);
        }
        self.expect_kws(&[Kw::ON, Kw::COMPLETION])?;
        let not = self.eat_kw(Kw::NOT);
        self.expect_kw(Kw::PRESERVE)?;
        Ok(Some(!not))
    }

    fn schedule(&mut self) -> Res<Schedule> {
        if self.eat_kw(Kw::AT) {
            return Ok(Schedule::At(self.expr()?));
        }
        self.expect_kw(Kw::EVERY)?;
        let amount = self.expr()?;
        let unit = self.interval_unit()?;
        let starts = if self.eat_kw(Kw::STARTS) { Some(self.expr()?) } else { None };
        let ends = if self.eat_kw(Kw::ENDS) { Some(self.expr()?) } else { None };
        Ok(Schedule::Every { amount, unit, starts, ends })
    }

    fn event_status(&mut self) -> Res<Option<EventStatus>> {
        if self.eat_kw(Kw::ENABLE) {
            return Ok(Some(EventStatus::Enable));
        }
        if !self.eat_kw(Kw::DISABLE) {
            return Ok(None);
        }
        if self.eat_kw(Kw::ON) {
            self.expect_any(&[Kw::REPLICA, Kw::SLAVE])?;
            return Ok(Some(EventStatus::DisableOnReplica));
        }
        Ok(Some(EventStatus::Disable))
    }

    #[inline(never)]
    pub fn alter(&mut self) -> Res<StatementKind> {
        self.advance();
        if self.at_kw(Kw::OR) {
            return Err(self.error());
        }
        let prefix = self.prefix()?;
        let Tok::Kw(kw) = self.tok.kind else { return Err(self.error()) };
        if kw == Kw::VIEW {
            return self.create_view(prefix).map(|view| StatementKind::AlterView(Box::new(view)));
        }
        if kw == Kw::EVENT && prefix.only_definer() {
            return self.alter_event(prefix.definer);
        }
        if !prefix.is_empty() {
            return Err(self.error());
        }
        self.advance();
        match kw {
            Kw::TABLE => self.alter_table(),
            Kw::DATABASE | Kw::SCHEMA => {
                let option = self.at_kw(Kw::ENCRYPTION) && matches!(self.peek(1), Tok::Eq | Tok::String);
                let name = if self.at_ident() && !option && !self.at_kw(Kw::CHARSET) { Some(self.ident()?) } else { None };
                let options = self.database_options()?;
                if options.is_empty() {
                    return Err(self.error());
                }
                Ok(StatementKind::AlterDatabase { name, options })
            }
            Kw::PROCEDURE | Kw::FUNCTION => {
                let kind = if kw == Kw::PROCEDURE { RoutineKind::Procedure } else { RoutineKind::Function };
                let name = self.object_name()?;
                Ok(StatementKind::AlterRoutine { kind, name, characteristics: self.characteristics(false)? })
            }
            Kw::USER => self.alter_user(),
            Kw::TABLESPACE => Ok(self.unsupported("ALTER TABLESPACE")),
            Kw::UNDO => Ok(self.unsupported("ALTER UNDO TABLESPACE")),
            Kw::LOGFILE => Ok(self.unsupported("ALTER LOGFILE GROUP")),
            Kw::SERVER => Ok(self.unsupported("ALTER SERVER")),
            Kw::RESOURCE => Ok(self.unsupported("ALTER RESOURCE GROUP")),
            Kw::INSTANCE => Ok(self.unsupported("ALTER INSTANCE")),
            _ => Err(self.error_at(self.last_start(kw))),
        }
    }

    fn alter_event(&mut self, definer: Option<Account>) -> Res<StatementKind> {
        self.advance();
        let name = self.object_name()?;
        let mut event =
            AlterEvent { definer, name, schedule: None, preserve: None, rename: None, status: None, comment: None, body: None };
        let start = self.tok.start;
        if self.at_kw(Kw::ON) && self.peek(1) == Tok::Kw(Kw::SCHEDULE) {
            self.expect_kws(&[Kw::ON, Kw::SCHEDULE])?;
            event.schedule = Some(self.schedule()?);
        }
        event.preserve = self.completion_preserve()?;
        if self.eat_kws(&[Kw::RENAME, Kw::TO])? {
            event.rename = Some(self.object_name()?);
        }
        event.status = self.event_status()?;
        if self.eat_kw(Kw::COMMENT) {
            event.comment = Some(self.string()?);
        }
        if self.eat_kw(Kw::DO) {
            event.body = Some(self.body("EVENT", ProgramScope::default(), &event.name)?);
        }
        if self.tok.start == start {
            return Err(self.error());
        }
        Ok(StatementKind::AlterEvent(Box::new(event)))
    }

    fn drop_behavior(&mut self) -> Option<DropBehavior> {
        self.eat_any(&[Kw::RESTRICT, Kw::CASCADE]).map(|kw| match kw {
            Kw::RESTRICT => DropBehavior::Restrict,
            _ => DropBehavior::Cascade,
        })
    }

    #[inline(never)]
    pub fn drop(&mut self) -> Res<StatementKind> {
        self.advance();
        let Tok::Kw(kw) = self.tok.kind else { return Err(self.error()) };
        self.advance();
        match kw {
            Kw::DATABASE | Kw::SCHEMA => {
                Ok(StatementKind::DropDatabase { if_exists: self.if_exists()?, name: self.ident()? })
            }
            Kw::TABLE | Kw::TABLES | Kw::TEMPORARY => {
                let temporary = kw == Kw::TEMPORARY;
                if temporary {
                    self.expect_any(&[Kw::TABLE, Kw::TABLES])?;
                }
                let if_exists = self.if_exists()?;
                let names = self.list(Self::object_name)?;
                Ok(StatementKind::DropTable { temporary, if_exists, names, behavior: self.drop_behavior() })
            }
            Kw::VIEW => {
                let if_exists = self.if_exists()?;
                let names = self.list(Self::object_name)?;
                Ok(StatementKind::DropView { if_exists, names, behavior: self.drop_behavior() })
            }
            Kw::INDEX => {
                let name = self.ident()?;
                self.expect_kw(Kw::ON)?;
                let table = self.object_name()?;
                let (algorithm, lock) = self.algorithm_and_lock()?;
                Ok(StatementKind::DropIndex { name, table, algorithm, lock })
            }
            Kw::TRIGGER => {
                Ok(StatementKind::DropTrigger { if_exists: self.if_exists()?, name: self.object_name()? })
            }
            Kw::PROCEDURE | Kw::FUNCTION => {
                let kind = if kw == Kw::PROCEDURE { RoutineKind::Procedure } else { RoutineKind::Function };
                Ok(StatementKind::DropRoutine { kind, if_exists: self.if_exists()?, name: self.object_name()? })
            }
            Kw::EVENT => Ok(StatementKind::DropEvent { if_exists: self.if_exists()?, name: self.object_name()? }),
            Kw::USER => {
                Ok(StatementKind::DropUser { if_exists: self.if_exists()?, users: self.list(Self::account)? })
            }
            Kw::ROLE => Ok(StatementKind::DropRole { if_exists: self.if_exists()?, roles: self.list(Self::role)? }),
            Kw::PREPARE => Ok(StatementKind::Deallocate(self.ident()?)),
            Kw::TABLESPACE => Ok(self.unsupported("DROP TABLESPACE")),
            Kw::UNDO => Ok(self.unsupported("DROP UNDO TABLESPACE")),
            Kw::LOGFILE => Ok(self.unsupported("DROP LOGFILE GROUP")),
            Kw::SERVER => Ok(self.unsupported("DROP SERVER")),
            Kw::RESOURCE => Ok(self.unsupported("DROP RESOURCE GROUP")),
            Kw::SPATIAL => Ok(self.unsupported("DROP SPATIAL REFERENCE SYSTEM")),
            _ => Err(self.error_at(self.last_start(kw))),
        }
    }

    pub fn rename(&mut self) -> Res<StatementKind> {
        self.advance();
        if self.eat_kw(Kw::USER) {
            let pairs = self.list(|p| {
                let from = p.account()?;
                p.expect_kw(Kw::TO)?;
                Ok((from, p.account()?))
            })?;
            return Ok(StatementKind::RenameUser(pairs));
        }
        self.expect_any(&[Kw::TABLE, Kw::TABLES])?;
        let pairs = self.list(|p| {
            let from = p.object_name()?;
            p.expect_kw(Kw::TO)?;
            Ok((from, p.object_name()?))
        })?;
        Ok(StatementKind::RenameTable(pairs))
    }
}
