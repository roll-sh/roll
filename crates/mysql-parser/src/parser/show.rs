//! SHOW, EXPLAIN and DESCRIBE.

use super::*;

impl Parser<'_> {
    #[inline(never)]
    pub fn show(&mut self) -> Res<StatementKind> {
        self.advance();
        let show = self.what_to_show()?;
        Ok(StatementKind::Show(Box::new(show)))
    }

    fn what_to_show(&mut self) -> Res<Show> {
        let start = self.tok.start;
        let extended = self.eat_kw(Kw::EXTENDED);
        let full = self.eat_kw(Kw::FULL);
        let Tok::Kw(kw) = self.tok.kind else { return self.count_shown() };
        let may_extend = matches!(kw, Kw::TABLES | Kw::COLUMNS | Kw::FIELDS);
        let may_extend_only = matches!(kw, Kw::INDEX | Kw::INDEXES | Kw::KEYS) && !full;
        let may_full_only = matches!(kw, Kw::TRIGGERS | Kw::PROCESSLIST) && !extended;
        if (extended || full) && !may_extend && !may_extend_only && !may_full_only {
            return Err(self.error());
        }
        self.advance();
        Ok(match kw {
            Kw::DATABASES | Kw::SCHEMAS => Show::Databases(self.show_filter()?),
            Kw::TABLES => Show::Tables { extended, full, schema: self.in_schema()?, filter: self.show_filter()? },
            Kw::COLUMNS | Kw::FIELDS => {
                let table = self.of_table()?;
                Show::Columns { extended, full, table, filter: self.show_filter()? }
            }
            Kw::INDEX | Kw::INDEXES | Kw::KEYS => {
                let table = self.of_table()?;
                Show::Index { extended, table, filter: self.filter()? }
            }
            Kw::TABLE => {
                self.expect_kw(Kw::STATUS)?;
                Show::TableStatus { schema: self.in_schema()?, filter: self.show_filter()? }
            }
            Kw::OPEN => {
                self.expect_kw(Kw::TABLES)?;
                Show::OpenTables { schema: self.in_schema()?, filter: self.show_filter()? }
            }
            Kw::TRIGGERS => Show::Triggers { full, schema: self.in_schema()?, filter: self.show_filter()? },
            Kw::EVENTS => Show::Events { schema: self.in_schema()?, filter: self.show_filter()? },
            Kw::PROCEDURE | Kw::FUNCTION => {
                let kind = if kw == Kw::PROCEDURE { RoutineKind::Procedure } else { RoutineKind::Function };
                if self.eat_kw(Kw::CODE) {
                    Show::RoutineCode { kind, name: self.object_name()? }
                } else {
                    self.expect_kw(Kw::STATUS)?;
                    Show::RoutineStatus { kind, filter: self.show_filter()? }
                }
            }
            Kw::CREATE => self.show_create()?,
            Kw::GLOBAL | Kw::SESSION | Kw::LOCAL | Kw::VARIABLES | Kw::STATUS => {
                let scope = match kw {
                    Kw::GLOBAL => Some(Scope::Global),
                    Kw::SESSION | Kw::LOCAL => Some(Scope::Session),
                    _ => None,
                };
                let what = if scope.is_some() { self.expect_any(&[Kw::VARIABLES, Kw::STATUS])? } else { kw };
                let filter = self.show_filter()?;
                if what == Kw::VARIABLES { Show::Variables { scope, filter } } else { Show::Status { scope, filter } }
            }
            Kw::CHARSET => Show::Charsets(self.show_filter()?),
            Kw::CHARACTER | Kw::CHAR => {
                self.expect_kw(Kw::SET)?;
                Show::Charsets(self.show_filter()?)
            }
            Kw::COLLATION => Show::Collations(self.show_filter()?),
            Kw::STORAGE => {
                self.expect_kw(Kw::ENGINES)?;
                Show::Engines
            }
            Kw::ENGINES => Show::Engines,
            Kw::ENGINE => {
                let name = if self.eat_kw(Kw::ALL) { None } else { Some(self.ident_or_text()?) };
                let what = match self.expect_any(&[Kw::STATUS, Kw::MUTEX, Kw::LOGS])? {
                    Kw::STATUS => EngineReport::Status,
                    Kw::MUTEX => EngineReport::Mutex,
                    _ => EngineReport::Logs,
                };
                Show::Engine { name, what }
            }
            Kw::PLUGINS => Show::Plugins,
            Kw::PRIVILEGES => Show::Privileges,
            Kw::PROCESSLIST => Show::ProcessList { full },
            Kw::GRANTS => {
                let mut user = None;
                let mut using = Vec::new();
                if self.eat_kw(Kw::FOR) {
                    user = Some(self.account()?);
                    if self.eat_kw(Kw::USING) {
                        using = self.list(Self::account)?;
                    }
                }
                Show::Grants { user, using }
            }
            Kw::WARNINGS | Kw::ERRORS => {
                let limit = if self.eat_kw(Kw::LIMIT) { Some(self.limit()?) } else { None };
                if kw == Kw::WARNINGS { Show::Warnings(limit) } else { Show::Errors(limit) }
            }
            Kw::PROFILES => Show::Profiles,
            Kw::PROFILE => self.profile()?,
            Kw::BINARY => {
                if self.eat_kw(Kw::LOGS) {
                    Show::BinaryLogs
                } else {
                    // LOG is a function's name too, so the word is a keyword here.
                    self.expect_kws(&[Kw::LOG, Kw::STATUS])?;
                    Show::BinaryLogStatus
                }
            }
            Kw::BINLOG | Kw::RELAYLOG => {
                self.expect_kw(Kw::EVENTS)?;
                let file = if self.eat_kw(Kw::IN) { Some(self.string()?) } else { None };
                let position = if self.eat_kw(Kw::FROM) { Some(self.number()?) } else { None };
                let limit = if self.eat_kw(Kw::LIMIT) { Some(self.limit()?) } else { None };
                let relay = kw == Kw::RELAYLOG;
                Show::BinlogEvents { relay, file, position, limit, channel: if relay { self.channel()? } else { None } }
            }
            Kw::REPLICAS => Show::Replicas,
            Kw::REPLICA => {
                self.expect_kw(Kw::STATUS)?;
                Show::ReplicaStatus { channel: self.channel()? }
            }
            _ => return Err(self.error_at(start)),
        })
    }

    /// `COUNT(*) WARNINGS`
    fn count_shown(&mut self) -> Res<Show> {
        if !(self.at(Tok::Func) && self.text(self.tok).eq_ignore_ascii_case(b"count")) {
            return Err(self.error());
        }
        self.advance();
        self.in_parens(|p| p.expect(Tok::Star))?;
        Ok(match self.expect_any(&[Kw::WARNINGS, Kw::ERRORS])? {
            Kw::WARNINGS => Show::CountWarnings,
            _ => Show::CountErrors,
        })
    }

    /// `FOR CHANNEL 'name'`
    fn channel(&mut self) -> Res<Option<Vec<u8>>> {
        if self.eat_kws(&[Kw::FOR, Kw::CHANNEL])? { self.string().map(Some) } else { Ok(None) }
    }

    /// `FROM db`, `IN db`
    fn in_schema(&mut self) -> Res<Option<Ident>> {
        if self.eat_any(&[Kw::FROM, Kw::IN]).is_some() { self.ident().map(Some) } else { Ok(None) }
    }

    /// `FROM t`, `FROM t FROM db`
    fn of_table(&mut self) -> Res<ObjectName> {
        self.expect_any(&[Kw::FROM, Kw::IN])?;
        let table = self.object_name()?;
        Ok(match self.in_schema()? {
            Some(schema) => ObjectName { schema: Some(schema), name: table.name },
            None => table,
        })
    }

    fn show_filter(&mut self) -> Res<Option<ShowFilter>> {
        if self.eat_kw(Kw::LIKE) {
            return Ok(Some(ShowFilter::Like(self.string()?)));
        }
        Ok(self.filter()?.map(ShowFilter::Where))
    }

    fn show_create(&mut self) -> Res<Show> {
        let kinds = [
            Kw::DATABASE, Kw::SCHEMA, Kw::TABLE, Kw::VIEW, Kw::TRIGGER, Kw::PROCEDURE, Kw::FUNCTION, Kw::EVENT, Kw::USER,
        ];
        Ok(match self.expect_any(&kinds)? {
            Kw::DATABASE | Kw::SCHEMA => {
                Show::CreateDatabase { if_not_exists: self.if_not_exists()?, name: self.ident()? }
            }
            Kw::TABLE => Show::CreateTable(self.object_name()?),
            Kw::VIEW => Show::CreateView(self.object_name()?),
            Kw::TRIGGER => Show::CreateTrigger(self.object_name()?),
            Kw::PROCEDURE => Show::CreateRoutine { kind: RoutineKind::Procedure, name: self.object_name()? },
            Kw::FUNCTION => Show::CreateRoutine { kind: RoutineKind::Function, name: self.object_name()? },
            Kw::EVENT => Show::CreateEvent(self.object_name()?),
            _ => Show::CreateUser(self.account()?),
        })
    }

    fn profile(&mut self) -> Res<Show> {
        let kinds = [
            Kw::ALL, Kw::BLOCK, Kw::CONTEXT, Kw::CPU, Kw::IPC, Kw::MEMORY, Kw::PAGE, Kw::SOURCE, Kw::SWAPS,
        ];
        let mut types = Vec::new();
        if self.at_any(&kinds) {
            types = self.list(|p| {
                Ok(match p.expect_any(&kinds)? {
                    Kw::ALL => ProfileType::All,
                    Kw::BLOCK => {
                        p.expect_kw(Kw::IO)?;
                        ProfileType::BlockIo
                    }
                    Kw::CONTEXT => {
                        p.expect_kw(Kw::SWITCHES)?;
                        ProfileType::ContextSwitches
                    }
                    Kw::CPU => ProfileType::Cpu,
                    Kw::IPC => ProfileType::Ipc,
                    Kw::MEMORY => ProfileType::Memory,
                    Kw::PAGE => {
                        p.expect_kw(Kw::FAULTS)?;
                        ProfileType::PageFaults
                    }
                    Kw::SOURCE => ProfileType::Source,
                    _ => ProfileType::Swaps,
                })
            })?;
        }
        let query = if self.eat_kws(&[Kw::FOR, Kw::QUERY])? { Some(self.number()?) } else { None };
        let limit = if self.eat_kw(Kw::LIMIT) { Some(self.limit()?) } else { None };
        Ok(Show::Profile { types, query, limit })
    }

    /// EXPLAIN, DESCRIBE and DESC: of a statement or of a table.
    pub fn explain(&mut self) -> Res<StatementKind> {
        self.advance();
        let format = self.at_kw(Kw::FORMAT) && self.peek(1) == Tok::Eq;
        if self.at_ident() && !format {
            let table = self.object_name()?;
            let column = if self.at(Tok::String) {
                Some(DescribeColumn::Pattern(self.string()?))
            } else if self.at_ident() {
                Some(DescribeColumn::Name(self.ident()?))
            } else {
                None
            };
            return Ok(StatementKind::Describe { table, column });
        }
        let analyze = self.eat_kw(Kw::ANALYZE);
        let mut explain = Explain { analyze, format: None, into: None, schema: None, what: ExplainWhat::Connection(0) };
        if self.eat_kw(Kw::FORMAT) {
            self.expect(Tok::Eq)?;
            let name = self.ident_or_text()?;
            explain.format = Some(match name.name.to_ascii_uppercase().as_str() {
                "TRADITIONAL" => ExplainFormat::Traditional,
                "JSON" => ExplainFormat::Json,
                "TREE" => ExplainFormat::Tree,
                _ => {
                    let message = format!("Unknown EXPLAIN format name: '{}'", name.name);
                    return Err(ParseError::new(1791, "HY000", message));
                }
            });
        }
        if self.eat_kw(Kw::INTO) {
            explain.into = Some(self.user_var()?);
        }
        if self.at_kw(Kw::FOR) && !analyze && self.peek(1) == Tok::Kw(Kw::CONNECTION) {
            self.advance();
            self.advance();
            explain.what = ExplainWhat::Connection(self.number()?);
            return Ok(StatementKind::Explain(Box::new(explain)));
        }
        if self.eat_kw(Kw::FOR) {
            self.expect_any(&[Kw::SCHEMA, Kw::DATABASE])?;
            explain.schema = Some(self.ident()?);
        }
        let explained =
            [Kw::SELECT, Kw::WITH, Kw::TABLE, Kw::VALUES, Kw::INSERT, Kw::REPLACE, Kw::UPDATE, Kw::DELETE];
        if !self.at_any(&explained) && !self.at(Tok::LParen) {
            return Err(self.error());
        }
        explain.what = ExplainWhat::Statement(Box::new(self.statement()?));
        Ok(StatementKind::Explain(Box::new(explain)))
    }
}
