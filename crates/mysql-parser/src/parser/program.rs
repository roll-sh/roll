//! The bodies of procedures, functions, triggers and events.

use std::collections::HashSet;

use super::*;

/// The names a block has declared so far, in lower case.
#[derive(Default)]
struct Declared {
    variables: HashSet<String>,
    conditions: HashSet<String>,
    cursors: HashSet<String>,
}

/// What holds in the body being parsed.
#[derive(Default)]
pub struct Scope {
    function: bool,
    /// The labels around the statement being parsed, and whether each is of a loop.
    labels: Vec<(String, bool)>,
    /// The blocks around it.
    blocks: Vec<Declared>,
    /// A function has a RETURN somewhere.
    returns: bool,
}

impl Scope {
    pub fn function() -> Scope {
        Scope { function: true, ..Scope::default() }
    }
}

/// Words that begin a statement or an option and so are no labels, though they can be names.
const NO_LABELS: &[Kw] = &[
    Kw::ASCII, Kw::BEGIN, Kw::BYTE, Kw::CACHE, Kw::CHARSET, Kw::CHECKSUM, Kw::CLONE, Kw::COMMENT, Kw::COMMIT,
    Kw::CONTAINS, Kw::DEALLOCATE, Kw::DO, Kw::END, Kw::EXECUTE, Kw::FLUSH, Kw::FOLLOWS, Kw::HANDLER, Kw::IMPORT,
    Kw::INSTALL, Kw::LANGUAGE, Kw::NO, Kw::PRECEDES, Kw::PREPARE, Kw::REPAIR, Kw::RESET, Kw::RESTART, Kw::ROLLBACK,
    Kw::SAVEPOINT, Kw::SHUTDOWN, Kw::SIGNED, Kw::SLAVE, Kw::START, Kw::STOP, Kw::TRUNCATE, Kw::UNICODE,
    Kw::UNINSTALL, Kw::XA,
];

impl Parser<'_> {
    /// The one statement of a stored program: a `PROCEDURE`, `FUNCTION`, `TRIGGER` or `EVENT`.
    pub fn body(&mut self, kind: &str, scope: Scope, name: &ObjectName) -> Res<Box<Statement>> {
        if self.program.is_some() {
            let message = format!("Can't create a {kind} from within another stored routine");
            return Err(ParseError::new(1303, "2F003", message));
        }
        self.program = Some(scope);
        let body = self.nest(Self::program_statement)?;
        let scope = self.program.take().unwrap_or_default();
        if scope.function && !scope.returns {
            let schema = name.schema.as_ref().map_or(String::new(), |s| format!("{}.", s.name));
            let message = format!("No RETURN found in FUNCTION {schema}{}", name.name.name);
            return Err(ParseError::new(1320, "42000", message));
        }
        Ok(Box::new(body))
    }

    fn scope(&mut self) -> &mut Scope {
        self.program.get_or_insert_default()
    }

    /// What the innermost block has declared.
    fn declared(&mut self) -> &mut Declared {
        // `block` pushed it.
        let blocks = &mut self.scope().blocks;
        let last = blocks.len() - 1;
        &mut blocks[last]
    }

    /// `statement; statement; …` up to a word that ends them.
    fn statements(&mut self, until: &[Kw]) -> Res<Vec<Statement>> {
        let mut statements = Vec::new();
        while !self.at_any(until) {
            statements.push(self.nest(Self::program_statement)?);
            self.expect(Tok::Semicolon)?;
        }
        Ok(statements)
    }

    /// At least one statement, as the parts of IF, CASE and the loops need.
    fn some_statements(&mut self, until: &[Kw]) -> Res<Vec<Statement>> {
        if !self.at_any(until) {
            return self.statements(until);
        }
        // UNTIL might have been a label.
        if self.at_kw(Kw::UNTIL) {
            self.advance();
        }
        Err(self.error())
    }

    fn program_statement(&mut self) -> Res<Statement> {
        let start = self.tok.start;
        let labelled = self.at_ident() && self.peek(1) == Tok::Colon;
        if labelled && !self.at_any(NO_LABELS) {
            let label = self.ident()?;
            self.advance();
            let kind = self.compound(Some(label))?.ok_or_else(|| self.error())?;
            self.grow()?;
            return Ok(Statement { kind: StatementKind::Program(Box::new(kind)), span: self.since(start) });
        }
        // Any other name could only have been a label.
        if self.at_ident() && !self.at_any(NO_LABELS) && !self.at_any(&[Kw::OPEN, Kw::CLOSE, Kw::HELP]) {
            self.advance();
            return Err(self.error());
        }
        let kind = match self.compound(None)? {
            Some(kind) => StatementKind::Program(Box::new(kind)),
            None => return self.statement(),
        };
        self.grow()?;
        Ok(Statement { kind, span: self.since(start) })
    }

    /// A statement that only a program has. With a label it must be a block or a loop.
    #[inline(never)]
    fn compound(&mut self, label: Option<Ident>) -> Res<Option<ProgramStatement>> {
        let Tok::Kw(kw) = self.tok.kind else { return Ok(None) };
        let labelled = label.is_some();
        Ok(Some(match kw {
            Kw::BEGIN => self.in_label(label, false, |p, label| {
                p.advance();
                let block = p.block(label)?;
                p.expect_kw(Kw::END)?;
                Ok(ProgramStatement::Block(block))
            })?,
            Kw::LOOP => self.in_label(label, true, |p, label| {
                p.advance();
                let body = p.some_statements(&[Kw::END])?;
                p.expect_kws(&[Kw::END, Kw::LOOP])?;
                Ok(ProgramStatement::Loop { label, body })
            })?,
            Kw::WHILE => self.in_label(label, true, |p, label| {
                p.advance();
                let condition = p.expr()?;
                p.expect_kw(Kw::DO)?;
                let body = p.some_statements(&[Kw::END])?;
                p.expect_kws(&[Kw::END, Kw::WHILE])?;
                Ok(ProgramStatement::While { label, condition, body })
            })?,
            Kw::REPEAT => self.in_label(label, true, |p, label| {
                p.advance();
                let body = p.some_statements(&[Kw::UNTIL])?;
                p.advance();
                let until = p.expr()?;
                p.expect_kws(&[Kw::END, Kw::REPEAT])?;
                Ok(ProgramStatement::Repeat { label, body, until })
            })?,
            _ if labelled => return Ok(None),
            Kw::IF => {
                self.advance();
                let mut branches = Vec::new();
                loop {
                    let condition = self.expr()?;
                    self.expect_kw(Kw::THEN)?;
                    branches.push((condition, self.some_statements(&[Kw::ELSEIF, Kw::ELSE, Kw::END])?));
                    if !self.eat_kw(Kw::ELSEIF) {
                        break;
                    }
                }
                let otherwise = if self.eat_kw(Kw::ELSE) { Some(self.some_statements(&[Kw::END])?) } else { None };
                self.expect_kws(&[Kw::END, Kw::IF])?;
                ProgramStatement::If { branches, otherwise }
            }
            Kw::CASE => {
                self.advance();
                let operand = if self.at_kw(Kw::WHEN) { None } else { Some(self.expr()?) };
                let mut branches = Vec::new();
                while branches.is_empty() || self.at_kw(Kw::WHEN) {
                    self.expect_kw(Kw::WHEN)?;
                    let when = self.expr()?;
                    self.expect_kw(Kw::THEN)?;
                    branches.push((when, self.some_statements(&[Kw::WHEN, Kw::ELSE, Kw::END])?));
                }
                let otherwise = if self.eat_kw(Kw::ELSE) { Some(self.some_statements(&[Kw::END])?) } else { None };
                self.expect_kws(&[Kw::END, Kw::CASE])?;
                ProgramStatement::Case { operand, branches, otherwise }
            }
            Kw::LEAVE | Kw::ITERATE => {
                self.advance();
                let label = self.ident()?;
                let iterate = kw == Kw::ITERATE;
                let known = self
                    .scope()
                    .labels
                    .iter()
                    .any(|(name, of_loop)| name.eq_ignore_ascii_case(&label.name) && (*of_loop || !iterate));
                if !known {
                    let message = format!("{} with no matching label: {}", kw.text(), label.name);
                    return Err(ParseError::new(1308, "42000", message));
                }
                if iterate { ProgramStatement::Iterate(label) } else { ProgramStatement::Leave(label) }
            }
            Kw::RETURN => {
                self.advance();
                let value = self.expr()?;
                if !self.scope().function {
                    return Err(ParseError::new(1313, "42000", "RETURN is only allowed in a FUNCTION"));
                }
                self.scope().returns = true;
                ProgramStatement::Return(value)
            }
            Kw::OPEN => {
                self.advance();
                ProgramStatement::Open(self.ident()?)
            }
            Kw::CLOSE => {
                self.advance();
                ProgramStatement::Close(self.ident()?)
            }
            Kw::FETCH => {
                self.advance();
                if self.eat_kw(Kw::NEXT) {
                    self.expect_kw(Kw::FROM)?;
                } else {
                    self.eat_kw(Kw::FROM);
                }
                let cursor = self.ident()?;
                self.expect_kw(Kw::INTO)?;
                ProgramStatement::Fetch { cursor, into: self.list(Self::ident)? }
            }
            _ => return Ok(None),
        }))
    }

    /// A block or a loop with its label, which may be repeated after its end.
    fn in_label(
        &mut self,
        label: Option<Ident>,
        of_loop: bool,
        f: impl FnOnce(&mut Self, Option<Ident>) -> Res<ProgramStatement>,
    ) -> Res<ProgramStatement> {
        let Some(name) = label.as_ref().map(|l| l.name.clone()) else { return f(self, None) };
        if self.scope().labels.iter().any(|(other, _)| other.eq_ignore_ascii_case(&name)) {
            return Err(ParseError::new(1309, "42000", format!("Redefining label {name}")));
        }
        self.scope().labels.push((name.clone(), of_loop));
        let statement = f(self, label)?;
        self.scope().labels.pop();
        if self.at_ident() {
            let end = self.ident()?;
            if !end.name.eq_ignore_ascii_case(&name) {
                return Err(ParseError::new(1310, "42000", format!("End-label {} without match", end.name)));
            }
        }
        Ok(statement)
    }

    /// After BEGIN, up to its END.
    fn block(&mut self, label: Option<Ident>) -> Res<Block> {
        let mut block = Block {
            label,
            variables: Vec::new(),
            conditions: Vec::new(),
            cursors: Vec::new(),
            handlers: Vec::new(),
            body: Vec::new(),
        };
        self.scope().blocks.push(Declared::default());
        while self.eat_kw(Kw::DECLARE) {
            self.declare(&mut block)?;
            self.expect(Tok::Semicolon)?;
        }
        block.body = self.statements(&[Kw::END])?;
        self.scope().blocks.pop();
        Ok(block)
    }

    /// After DECLARE.
    fn declare(&mut self, block: &mut Block) -> Res<()> {
        if self.at_any(&[Kw::CONTINUE, Kw::EXIT, Kw::UNDO]) {
            if self.at_kw(Kw::UNDO) {
                return Err(self.error());
            }
            let exit = self.advance().kind == Tok::Kw(Kw::EXIT);
            self.expect_kws(&[Kw::HANDLER, Kw::FOR])?;
            let conditions = self.list(|p| p.condition(true))?;
            // A handler can't leave the labels around it.
            let labels = std::mem::take(&mut self.scope().labels);
            let body = self.nest(Self::program_statement)?;
            self.scope().labels = labels;
            block.handlers.push(DeclareHandler { exit, conditions, body });
            return Ok(());
        }
        let first = self.ident()?;
        let after_cursors =
            || ParseError::new(1337, "42000", "Variable or condition declaration after cursor or handler declaration");
        if self.eat_kws(&[Kw::CONDITION, Kw::FOR])? {
            if !block.cursors.is_empty() || !block.handlers.is_empty() {
                return Err(after_cursors());
            }
            if !self.declared().conditions.insert(first.name.to_lowercase()) {
                return Err(ParseError::new(1332, "42000", format!("Duplicate condition: {}", first.name)));
            }
            let value = self.condition(false)?;
            block.conditions.push((first, value));
            return Ok(());
        }
        if self.eat_kws(&[Kw::CURSOR, Kw::FOR])? {
            if !block.handlers.is_empty() {
                return Err(ParseError::new(1338, "42000", "Cursor declaration after handler declaration"));
            }
            if !self.declared().cursors.insert(first.name.to_lowercase()) {
                return Err(ParseError::new(1333, "42000", format!("Duplicate cursor: {}", first.name)));
            }
            if !self.at_query() && !self.at(Tok::LParen) {
                return Err(self.error());
            }
            let outer = std::mem::replace(&mut self.statement_depth, self.depth);
            let query = Box::new(self.query()?);
            self.statement_depth = outer;
            if query.into.is_some() {
                return Err(ParseError::new(1323, "42000", "Cursor SELECT must not have INTO"));
            }
            block.cursors.push(DeclareCursor { name: first, query });
            return Ok(());
        }
        let mut names = vec![first];
        while self.eat(Tok::Comma) {
            names.push(self.ident()?);
        }
        if !block.cursors.is_empty() || !block.handlers.is_empty() {
            return Err(after_cursors());
        }
        for name in &names {
            if !self.declared().variables.insert(name.name.to_lowercase()) {
                return Err(ParseError::new(1331, "42000", format!("Duplicate variable: {}", name.name)));
            }
        }
        let ty = self.data_type()?;
        let default = if self.eat_kw(Kw::DEFAULT) { Some(self.expr()?) } else { None };
        block.variables.push(DeclareVariables { names, ty, default });
        Ok(())
    }

    /// `SQLSTATE '45000'`, a code or a name; a handler has classes of them too.
    fn condition(&mut self, handler: bool) -> Res<ConditionValue> {
        match self.tok.kind {
            Tok::Kw(Kw::SQLSTATE) => {
                self.advance();
                self.eat_kw(Kw::VALUE);
                let state = self.string()?;
                let bad = || {
                    let state = String::from_utf8_lossy(&state).into_owned();
                    ParseError::new(1407, "42000", format!("Bad SQLSTATE: '{state}'"))
                };
                let code: [u8; 5] = state.as_slice().try_into().map_err(|_| bad())?;
                let valid = code.iter().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase()) && &code[..2] != b"00";
                if valid { Ok(ConditionValue::SqlState(code)) } else { Err(bad()) }
            }
            Tok::Int | Tok::Hex => {
                let code = self.number32()?;
                if code == 0 {
                    return Err(ParseError::new(1525, "HY000", "Incorrect CONDITION value: '0'"));
                }
                Ok(ConditionValue::ErrorCode(code))
            }
            Tok::Kw(Kw::SQLWARNING) if handler => {
                self.advance();
                Ok(ConditionValue::SqlWarning)
            }
            Tok::Kw(Kw::SQLEXCEPTION) if handler => {
                self.advance();
                Ok(ConditionValue::SqlException)
            }
            Tok::Kw(Kw::NOT) if handler => {
                self.advance();
                self.expect_kw(Kw::FOUND)?;
                Ok(ConditionValue::NotFound)
            }
            _ if handler => self.named_condition(),
            _ => Err(self.error()),
        }
    }

    /// The name of a condition some block around declared.
    fn named_condition(&mut self) -> Res<ConditionValue> {
        let name = self.ident()?;
        let lower = name.name.to_lowercase();
        let known = self.program.iter().flat_map(|p| &p.blocks).any(|b| b.conditions.contains(&lower));
        if !known {
            return Err(ParseError::new(1319, "42000", format!("Undefined CONDITION: {}", name.name)));
        }
        Ok(ConditionValue::Named(name))
    }

    pub fn signal(&mut self) -> Res<StatementKind> {
        let resignal = self.advance().kind == Tok::Kw(Kw::RESIGNAL);
        let condition = if self.at_kw(Kw::SQLSTATE) {
            Some(self.condition(false)?)
        } else if self.at_ident() {
            Some(self.named_condition()?)
        } else if resignal {
            None
        } else {
            return Err(self.error());
        };
        let mut items: Vec<(SignalItem, Expr)> = Vec::new();
        if self.eat_kw(Kw::SET) {
            items = self.list(|p| {
                let item = p.signal_item()?.ok_or_else(|| p.error())?;
                p.expect(Tok::Eq)?;
                Ok((item, p.expr()?))
            })?;
            for (i, (item, _)) in items.iter().enumerate() {
                if items[..i].iter().any(|(other, _)| other == item) {
                    let message = format!("Duplicate condition information item '{}'", signal_item_text(*item));
                    return Err(ParseError::new(1641, "42000", message));
                }
            }
        }
        Ok(StatementKind::Signal { resignal, condition, items })
    }

    fn signal_item(&mut self) -> Res<Option<SignalItem>> {
        let found = SIGNAL_ITEMS.iter().find(|(kw, _)| self.at_kw(*kw)).map(|(_, item)| *item);
        if found.is_some() {
            self.advance();
        }
        Ok(found)
    }

    pub fn get_diagnostics(&mut self) -> Res<StatementKind> {
        self.advance();
        let stacked = self.eat_any(&[Kw::CURRENT, Kw::STACKED]) == Some(Kw::STACKED);
        self.expect_kw(Kw::DIAGNOSTICS)?;
        let target = |p: &mut Self| {
            let var = p.target_var()?;
            p.expect(Tok::Eq)?;
            Ok(var)
        };
        let what = if self.eat_kw(Kw::CONDITION) {
            let number = self.simple_expr()?;
            let items = self.list(|p| {
                let var = target(p)?;
                if p.eat_kw(Kw::RETURNED_SQLSTATE) {
                    return Ok((var, ConditionItem::ReturnedSqlState));
                }
                let item = p.signal_item()?.ok_or_else(|| p.error())?;
                Ok((var, ConditionItem::Signal(item)))
            })?;
            DiagnosticsItems::Condition { number, items }
        } else {
            DiagnosticsItems::Statement(self.list(|p| {
                let var = target(p)?;
                let item = match p.expect_any(&[Kw::NUMBER, Kw::ROW_COUNT])? {
                    Kw::NUMBER => StatementItem::Number,
                    _ => StatementItem::RowCount,
                };
                Ok((var, item))
            })?)
        };
        Ok(StatementKind::GetDiagnostics(Box::new(GetDiagnostics { stacked, what })))
    }
}

const SIGNAL_ITEMS: &[(Kw, SignalItem)] = &[
    (Kw::CLASS_ORIGIN, SignalItem::ClassOrigin),
    (Kw::SUBCLASS_ORIGIN, SignalItem::SubclassOrigin),
    (Kw::CONSTRAINT_CATALOG, SignalItem::ConstraintCatalog),
    (Kw::CONSTRAINT_SCHEMA, SignalItem::ConstraintSchema),
    (Kw::CONSTRAINT_NAME, SignalItem::ConstraintName),
    (Kw::CATALOG_NAME, SignalItem::CatalogName),
    (Kw::SCHEMA_NAME, SignalItem::SchemaName),
    (Kw::TABLE_NAME, SignalItem::TableName),
    (Kw::COLUMN_NAME, SignalItem::ColumnName),
    (Kw::CURSOR_NAME, SignalItem::CursorName),
    (Kw::MESSAGE_TEXT, SignalItem::MessageText),
    (Kw::MYSQL_ERRNO, SignalItem::MysqlErrno),
];

pub fn signal_item_text(item: SignalItem) -> &'static str {
    SIGNAL_ITEMS.iter().find(|(_, other)| *other == item).map_or("", |(kw, _)| kw.text())
}
