//! INSERT, REPLACE, UPDATE, DELETE, LOAD, CALL and HANDLER.

use super::*;

/// Rows whose text is longer are an [`InsertSource::Listed`], if they can be.
const LISTED: usize = 64 << 10;

impl Parser<'_> {
    pub fn insert(&mut self) -> Res<StatementKind> {
        let replace = self.advance().kind == Tok::Kw(Kw::REPLACE);
        let hints = self.hints()?;
        let priorities: &[Kw] =
            if replace { &[Kw::LOW_PRIORITY, Kw::DELAYED] } else { &[Kw::LOW_PRIORITY, Kw::DELAYED, Kw::HIGH_PRIORITY] };
        let priority = self.eat_any(priorities).map(|kw| match kw {
            Kw::LOW_PRIORITY => InsertPriority::Low,
            Kw::DELAYED => InsertPriority::Delayed,
            _ => InsertPriority::High,
        });
        let ignore = !replace && self.eat_kw(Kw::IGNORE);
        self.eat_kw(Kw::INTO);
        let table = self.object_name()?;
        let partitions = self.partition_names()?;

        let mut columns = None;
        let source;
        if self.eat_kw(Kw::SET) {
            let set = self.list(Self::assignment)?;
            let (names, values) = set.into_iter().map(|a| (a.column, a.value)).unzip();
            columns = Some(names);
            source = InsertSource::Values(vec![values]);
        } else {
            // `(` begins the columns, or a query.
            if self.at(Tok::LParen) {
                let next = self.peek(1);
                let query = matches!(next, Tok::LParen | Tok::Kw(Kw::SELECT | Kw::WITH | Kw::TABLE | Kw::VALUES));
                if !query {
                    columns = Some(self.in_parens(|p| {
                        if p.at(Tok::RParen) { Ok(Vec::new()) } else { p.list(Self::column_name) }
                    })?);
                }
            }
            let row_constructor = self.at_kw(Kw::VALUES) && self.peek(1) == Tok::Kw(Kw::ROW);
            if !row_constructor && self.eat_any(&[Kw::VALUES, Kw::VALUE]).is_some() {
                source = match self.listed() {
                    Some(listed) => listed,
                    None => InsertSource::Values(self.list(Self::value_row)?),
                };
            } else {
                if !self.at_query() && !self.at(Tok::LParen) {
                    return Err(self.error());
                }
                source = values_of(self.plain_query()?);
            }
        }

        let mut row_alias = None;
        if !replace && !matches!(source, InsertSource::Query(_)) && self.eat_kw(Kw::AS) {
            let name = self.ident()?;
            let columns = if self.at(Tok::LParen) { self.idents()? } else { Vec::new() };
            row_alias = Some(RowAlias { name, columns });
        }
        let on_duplicate = if !replace && self.eat_kws(&[Kw::ON, Kw::DUPLICATE, Kw::KEY, Kw::UPDATE])? {
            self.list(Self::assignment)?
        } else {
            Vec::new()
        };
        Ok(StatementKind::Insert(Box::new(Insert {
            hints,
            replace,
            priority,
            ignore,
            table,
            partitions,
            columns,
            source,
            row_alias,
            on_duplicate,
        })))
    }

    /// The rows after VALUES, if they are long and have only literals: passed, with nothing made of them.
    fn listed(&mut self) -> Option<InsertSource> {
        let start = self.tok.start;
        if self.program.is_some() || self.sql.len() - start <= LISTED || !self.ahead.is_empty() || self.lexer.in_version() {
            return None;
        }
        let mut lexer = Lexer::from(self.sql, self.mode, start);
        let (mut tok, mut rows) = (lexer.next(), 0);
        let end = loop {
            if tok.kind != Tok::LParen {
                return None;
            }
            loop {
                tok = lexer.next();
                self.literals(&mut lexer, &mut tok)?;
                match tok.kind {
                    Tok::Comma => {}
                    Tok::RParen => break,
                    _ => return None,
                }
            }
            rows += 1;
            let end = tok.end;
            tok = lexer.next();
            if tok.kind != Tok::Comma {
                break end;
            }
            tok = lexer.next();
        };
        // One row is read whole however it is read.
        if rows < 2 || end - start <= LISTED || lexer.in_version() {
            return None;
        }
        self.last_end = end;
        (self.lexer, self.tok) = (lexer, tok);
        self.weigh();
        Some(InsertSource::Listed { span: Span::new(start, end), rows })
    }

    /// Passes one value that is a literal: what `mysqldump` and its like write. `None` for all else, and for
    /// what is an error or a warning that says where it stands.
    fn literals(&self, lexer: &mut Lexer, tok: &mut Token) -> Option<()> {
        let signed = matches!(tok.kind, Tok::Minus | Tok::Plus);
        if signed {
            *tok = lexer.next();
        }
        match tok.kind {
            Tok::Int | Tok::Decimal | Tok::Hex | Tok::Bit => {}
            Tok::Float => std::str::from_utf8(self.text(*tok)).ok()?.parse::<f64>().ok().filter(|n| n.is_finite()).map(drop)?,
            _ if signed => return None,
            Tok::Kw(Kw::NULL | Kw::TRUE | Kw::FALSE | Kw::DEFAULT) => {}
            Tok::Introducer(name) if name != "utf8mb3" => {
                *tok = lexer.next();
                if !matches!(tok.kind, Tok::String | Tok::Hex | Tok::Bit) {
                    return None;
                }
            }
            Tok::String => {}
            _ => return None,
        }
        let string = tok.kind == Tok::String;
        *tok = lexer.next();
        while string && tok.kind == Tok::String {
            *tok = lexer.next();
        }
        Some(())
    }

    /// `column = value`, whose value may be DEFAULT.
    pub fn assignment(&mut self) -> Res<Assignment> {
        let column = self.column_name()?;
        if !self.eat(Tok::Assign) {
            self.expect(Tok::Eq)?;
        }
        Ok(Assignment { column, value: self.expr_or_default()? })
    }

    pub fn update(&mut self, with: Option<With>) -> Res<StatementKind> {
        self.advance();
        let hints = self.hints()?;
        let low_priority = self.eat_kw(Kw::LOW_PRIORITY);
        let ignore = self.eat_kw(Kw::IGNORE);
        let tables = self.table_refs()?;
        self.expect_kw(Kw::SET)?;
        let set = self.list(Self::assignment)?;
        let filter = self.filter()?;
        let (order_by, limit) = self.order_and_count()?;
        Ok(StatementKind::Update(Box::new(Update {
            with,
            hints,
            low_priority,
            ignore,
            tables,
            set,
            filter,
            order_by,
            limit,
        })))
    }

    /// `ORDER BY … LIMIT n`, whose limit has no offset.
    fn order_and_count(&mut self) -> Res<(Vec<OrderItem>, Option<Expr>)> {
        let order_by = self.order_by()?;
        let limit = if self.eat_kw(Kw::LIMIT) { Some(self.limit_value()?) } else { None };
        Ok((order_by, limit))
    }

    pub fn delete(&mut self, with: Option<With>) -> Res<StatementKind> {
        self.advance();
        let hints = self.hints()?;
        let (mut low_priority, mut quick, mut ignore) = (false, false, false);
        loop {
            match self.tok.kind {
                Tok::Kw(Kw::LOW_PRIORITY) => low_priority = true,
                Tok::Kw(Kw::QUICK) => quick = true,
                Tok::Kw(Kw::IGNORE) => ignore = true,
                _ => break,
            }
            self.advance();
        }
        let mut delete = Delete {
            with,
            hints,
            low_priority,
            quick,
            ignore,
            targets: Vec::new(),
            from: Vec::new(),
            filter: None,
            order_by: Vec::new(),
            limit: None,
        };
        if !self.eat_kw(Kw::FROM) {
            // `DELETE a, b.* FROM …`
            delete.targets = self.list(|p| p.delete_target().map(|(name, _)| name))?;
            self.expect_kw(Kw::FROM)?;
            delete.from = self.table_refs()?;
            delete.filter = self.filter()?;
            return Ok(StatementKind::Delete(Box::new(delete)));
        }
        let start = self.tok.start;
        let (name, wild) = self.delete_target()?;
        if wild || self.at(Tok::Comma) || self.at_kw(Kw::USING) {
            // `DELETE FROM a, b USING …`
            delete.targets.push(name);
            while self.eat(Tok::Comma) {
                delete.targets.push(self.delete_target()?.0);
            }
            self.expect_kw(Kw::USING)?;
            delete.from = self.table_refs()?;
            delete.filter = self.filter()?;
            return Ok(StatementKind::Delete(Box::new(delete)));
        }
        let alias = self.table_alias()?;
        let partitions = self.partition_names()?;
        let kind = TableRefKind::Table(NamedTable { name, partitions, alias, index_hints: Vec::new() });
        delete.from.push(TableRef { kind, span: self.since(start) });
        delete.filter = self.filter()?;
        (delete.order_by, delete.limit) = self.order_and_count()?;
        Ok(StatementKind::Delete(Box::new(delete)))
    }

    /// `t`, `s.t`, and with a `.*` that changes nothing.
    fn delete_target(&mut self) -> Res<(ObjectName, bool)> {
        let first = self.ident()?;
        let mut name = ObjectName { schema: None, name: first };
        if self.at(Tok::Dot) && self.peek(1) != Tok::Star {
            let table = self.after_dot()?;
            name = ObjectName { schema: Some(name.name), name: table };
        }
        let wild = self.eat(Tok::Dot);
        if wild {
            self.expect(Tok::Star)?;
        }
        Ok((name, wild))
    }

    pub fn load(&mut self) -> Res<StatementKind> {
        self.advance();
        if self.at_kw(Kw::INDEX) {
            return Ok(self.unsupported("LOAD INDEX INTO CACHE"));
        }
        let xml = self.expect_any(&[Kw::DATA, Kw::XML])? == Kw::XML;
        let priority = self.eat_any(&[Kw::LOW_PRIORITY, Kw::CONCURRENT]).map(|kw| match kw {
            Kw::LOW_PRIORITY => LoadPriority::Low,
            _ => LoadPriority::Concurrent,
        });
        let local = self.eat_kw(Kw::LOCAL);
        self.expect_kw(Kw::INFILE)?;
        let path = self.string()?;
        let duplicates = self.on_duplicate();
        self.expect_kws(&[Kw::INTO, Kw::TABLE])?;
        let table = self.object_name()?;
        let partitions = self.partition_names()?;
        let charset = if self.eat_charset()? { Some(self.charset_name()?) } else { None };
        let mut row_tag = None;
        if xml && self.eat_kws(&[Kw::ROWS, Kw::IDENTIFIED, Kw::BY])? {
            row_tag = Some(self.string()?);
        }
        let format = self.file_format()?;
        let mut skip_lines = 0;
        if self.eat_kw(Kw::IGNORE) {
            skip_lines = self.number()?;
            self.expect_any(&[Kw::LINES, Kw::ROWS])?;
        }
        let mut columns = Vec::new();
        if self.at(Tok::LParen) {
            columns = self.in_parens(|p| {
                if p.at(Tok::RParen) {
                    return Ok(Vec::new());
                }
                p.list(|p| {
                    if p.at(Tok::UserVar) {
                        p.user_var().map(LoadTarget::UserVar)
                    } else {
                        p.column_name().map(LoadTarget::Column)
                    }
                })
            })?;
        }
        let set = if self.eat_kw(Kw::SET) { self.list(Self::assignment)? } else { Vec::new() };
        Ok(StatementKind::LoadData(Box::new(LoadData {
            xml,
            local,
            priority,
            path,
            duplicates,
            table,
            partitions,
            charset,
            row_tag,
            format,
            skip_lines,
            columns,
            set,
        })))
    }

    /// `REPLACE` or `IGNORE`, for rows a unique key has already.
    pub fn on_duplicate(&mut self) -> Option<OnDuplicate> {
        self.eat_any(&[Kw::REPLACE, Kw::IGNORE]).map(|kw| match kw {
            Kw::REPLACE => OnDuplicate::Replace,
            _ => OnDuplicate::Ignore,
        })
    }

    pub fn call(&mut self) -> Res<StatementKind> {
        self.advance();
        let name = self.object_name()?;
        let args = if self.at(Tok::LParen) { self.args(0, usize::MAX)? } else { Vec::new() };
        Ok(StatementKind::Call { name, args })
    }

    pub fn handler(&mut self) -> Res<StatementKind> {
        self.advance();
        let table = self.object_name()?;
        let statement = if self.eat_kw(Kw::OPEN) {
            HandlerStatement::Open { table, alias: self.table_alias()? }
        } else if table.schema.is_none() && self.eat_kw(Kw::CLOSE) {
            HandlerStatement::Close(table.name)
        } else {
            self.expect_kw(Kw::READ)?;
            // `READ FIRST` is of the table, `READ i FIRST` of an index; FIRST may name one too.
            let whole = self.at_any(&[Kw::FIRST, Kw::NEXT])
                && !matches!(self.peek(1), Tok::Kw(Kw::FIRST | Kw::NEXT | Kw::PREV | Kw::LAST))
                && !matches!(self.peek(1), Tok::Eq | Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge);
            let index = if whole {
                None
            } else if self.at_kw(Kw::PRIMARY) {
                Some(self.any_word()?)
            } else {
                Some(self.ident()?)
            };
            let what = match self.advance().kind {
                Tok::Kw(Kw::FIRST) => HandlerRead::First,
                Tok::Kw(Kw::NEXT) => HandlerRead::Next,
                Tok::Kw(Kw::PREV) => HandlerRead::Prev,
                Tok::Kw(Kw::LAST) => HandlerRead::Last,
                compare => {
                    let op = match compare {
                        Tok::Eq => BinaryOp::Eq,
                        Tok::Le => BinaryOp::Le,
                        Tok::Ge => BinaryOp::Ge,
                        Tok::Lt => BinaryOp::Lt,
                        Tok::Gt => BinaryOp::Gt,
                        _ => return Err(self.error()),
                    };
                    HandlerRead::Key(op, self.value_row()?)
                }
            };
            let filter = self.filter()?;
            let limit = if self.eat_kw(Kw::LIMIT) { Some(self.limit()?) } else { None };
            HandlerStatement::Read { table, index, what, filter, limit }
        };
        Ok(StatementKind::Handler(Box::new(statement)))
    }
}

/// `VALUES ROW(1), ROW(2)` alone is what `VALUES (1), (2)` is.
fn values_of(query: Box<Query>) -> InsertSource {
    match *query {
        Query { with: None, body: QueryBody::Values(rows), order_by, limit: None, locking, .. }
            if order_by.is_empty() && locking.is_empty() =>
        {
            InsertSource::Values(rows)
        }
        query => InsertSource::Query(Box::new(query)),
    }
}
