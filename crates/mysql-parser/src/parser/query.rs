//! SELECT, VALUES, TABLE, their combinations, and the tables they read.

use super::*;

/// A table, or a query that turns out to be a part of a longer one.
enum FromParen {
    Table(TableRef),
    Query(Query),
}

/// One JOIN of a row of them, before it is known what its right side is.
struct PendingJoin {
    kind: JoinKind,
    natural: bool,
    /// Its ON or USING, when it came, and how many tables had been read by then.
    on: Option<(JoinOn, usize)>,
}

impl Parser<'_> {
    pub fn query_statement(&mut self) -> Res<StatementKind> {
        Ok(StatementKind::Query(Box::new(self.query()?)))
    }

    /// A statement that begins with WITH.
    pub fn with_statement(&mut self) -> Res<StatementKind> {
        let start = self.tok.start;
        let with = self.with_clause()?;
        match self.tok.kind {
            Tok::Kw(Kw::UPDATE) => self.update(Some(with)),
            Tok::Kw(Kw::DELETE) => self.delete(Some(with)),
            _ => {
                let mut query = self.nest(|p| p.query_parts(None))?;
                query.with = Some(with);
                query.span = self.since(start);
                Ok(StatementKind::Query(Box::new(query)))
            }
        }
    }

    /// A query begins here, not counting one in parentheses.
    pub fn at_query(&mut self) -> bool {
        match self.tok.kind {
            Tok::Kw(Kw::SELECT | Kw::WITH | Kw::TABLE) => true,
            Tok::Kw(Kw::VALUES) => self.peek(1) == Tok::Kw(Kw::ROW),
            _ => false,
        }
    }

    /// What can follow a query in parentheses that is a part of a longer query.
    pub fn at_query_tail(&self) -> bool {
        self.at_any(&[
            Kw::UNION, Kw::EXCEPT, Kw::INTERSECT, Kw::ORDER, Kw::LIMIT, Kw::FOR, Kw::LOCK, Kw::INTO,
        ])
    }

    pub fn query(&mut self) -> Res<Query> {
        self.nest(|p| p.query_parts(None))
    }

    /// A query within another statement, where an INTO of its own can't be.
    pub fn plain_query(&mut self) -> Res<Box<Query>> {
        let query = self.query()?;
        if query.into.is_some() { Err(misplaced_into()) } else { Ok(Box::new(query)) }
    }

    /// The query whose first part, in parentheses, is `first`.
    pub fn query_after(&mut self, first: Query) -> Res<Query> {
        self.query_parts(Some(first))
    }

    fn query_parts(&mut self, first: Option<Query>) -> Res<Query> {
        let start = first.as_ref().map_or(self.tok.start, |q| q.span.start as usize);
        let with = if first.is_none() && self.at_kw(Kw::WITH) { Some(self.with_clause()?) } else { None };
        let outer_into = self.into.take();
        let body = self.set_operations(first)?;
        let order_by = self.order_by()?;
        let limit = if self.eat_kw(Kw::LIMIT) { Some(self.limit()?) } else { None };
        let mut into = std::mem::replace(&mut self.into, outer_into);
        let mut locking = Vec::new();
        loop {
            if self.at_kw(Kw::INTO) {
                if into.is_some() {
                    return Err(ParseError::new(3953, "42000", "Multiple INTO clauses in one query block."));
                }
                into = Some(self.select_into()?);
            } else if self.at_kw(Kw::FOR) || self.at_kw(Kw::LOCK) {
                locking.push(self.locking()?);
            } else {
                break;
            }
        }
        // A query, its body, a SELECT or a join, and what is in it.
        self.grow()?;
        self.grow()?;
        let query = Query { with, body, order_by, limit, locking, into, span: self.since(start) };
        Ok(match query {
            // Parentheses around all of it.
            Query { with: None, body: QueryBody::Nested(inner), order_by, limit: None, locking, into: None, .. }
                if order_by.is_empty() && locking.is_empty() =>
            {
                *inner
            }
            query => query,
        })
    }

    fn with_clause(&mut self) -> Res<With> {
        self.advance();
        let recursive = self.eat_kw(Kw::RECURSIVE);
        // `WITH ROLLUP` is GROUP BY's.
        if self.at_kw(Kw::ROLLUP) {
            return Err(self.error());
        }
        let tables = self.list(|p| {
            let name = p.ident()?;
            let columns = if p.at(Tok::LParen) { p.idents()? } else { Vec::new() };
            p.expect_kw(Kw::AS)?;
            Ok(CommonTable { name, columns, query: p.subquery()? })
        })?;
        Ok(With { recursive, tables })
    }

    /// UNION and EXCEPT, from left to right.
    fn set_operations(&mut self, first: Option<Query>) -> Res<QueryBody> {
        let mut left = self.intersections(first)?;
        while let Some(kw) = self.eat_any(&[Kw::UNION, Kw::EXCEPT]) {
            let op = if kw == Kw::UNION { SetOp::Union } else { SetOp::Except };
            let all = self.all_or_distinct();
            self.no_into_yet()?;
            let body = self.intersections(None)?;
            left = self.combine(left, SetArm { op, all, body })?;
        }
        Ok(left)
    }

    /// INTERSECT, which binds closer.
    fn intersections(&mut self, first: Option<Query>) -> Res<QueryBody> {
        let mut left = self.query_operand(first)?;
        while self.eat_kw(Kw::INTERSECT) {
            let all = self.all_or_distinct();
            self.no_into_yet()?;
            let body = self.query_operand(None)?;
            left = self.combine(left, SetArm { op: SetOp::Intersect, all, body })?;
        }
        Ok(left)
    }

    fn all_or_distinct(&mut self) -> bool {
        self.eat_any(&[Kw::ALL, Kw::DISTINCT]) == Some(Kw::ALL)
    }

    /// An INTO is for all of a UNION, so it stands in its last part.
    fn no_into_yet(&self) -> Res<()> {
        if self.into.is_some() { Err(misplaced_into()) } else { Ok(()) }
    }

    fn combine(&mut self, left: QueryBody, arm: SetArm) -> Res<QueryBody> {
        match left {
            QueryBody::SetOperation(mut operation)
                if (operation.rest[0].op == SetOp::Intersect) == (arm.op == SetOp::Intersect) =>
            {
                operation.rest.push(arm);
                Ok(QueryBody::SetOperation(operation))
            }
            first => {
                self.grow()?;
                Ok(QueryBody::SetOperation(Box::new(SetOperation { first, rest: vec![arm] })))
            }
        }
    }

    /// One side of a set operation. `parens` is a query that was in parentheses.
    fn query_operand(&mut self, parens: Option<Query>) -> Res<QueryBody> {
        let parens = match parens {
            None if self.eat(Tok::LParen) => {
                if !self.at_query() && !self.at(Tok::LParen) {
                    return Err(self.error());
                }
                let query = self.query()?;
                self.expect(Tok::RParen)?;
                Some(query)
            }
            parens => parens,
        };
        if let Some(query) = parens {
            let alone = query.with.is_none()
                && query.order_by.is_empty()
                && query.limit.is_none()
                && query.locking.is_empty()
                && query.into.is_none();
            return Ok(if alone { query.body } else { QueryBody::Nested(Box::new(query)) });
        }
        match self.tok.kind {
            Tok::Kw(Kw::SELECT) => Ok(QueryBody::Select(Box::new(self.select()?))),
            Tok::Kw(Kw::TABLE) => {
                self.advance();
                Ok(QueryBody::Table(self.object_name()?))
            }
            Tok::Kw(Kw::VALUES) => {
                self.advance();
                Ok(QueryBody::Values(self.list(|p| {
                    p.expect_kw(Kw::ROW)?;
                    p.value_row()
                })?))
            }
            _ => Err(self.error()),
        }
    }

    /// `(1, DEFAULT)`: a row of VALUES. (Outside of INSERT the engine refuses the DEFAULT.)
    pub fn value_row(&mut self) -> Res<Vec<Expr>> {
        self.expect(Tok::LParen)?;
        let mut row = Vec::new();
        if !self.at(Tok::RParen) {
            row = self.list(Self::expr_or_default)?;
        }
        self.expect(Tok::RParen)?;
        Ok(row)
    }

    pub fn expr_or_default(&mut self) -> Res<Expr> {
        if self.at_kw(Kw::DEFAULT) && self.peek(1) != Tok::LParen {
            let span = self.advance().span();
            return Ok(Expr { kind: ExprKind::Default(None), span });
        }
        self.expr()
    }

    #[inline(never)]
    fn select(&mut self) -> Res<Select> {
        let start = self.advance().start;
        let hints = self.hints()?;
        let options = self.select_options()?;
        let items = self.select_items()?;
        if self.at_kw(Kw::INTO) {
            self.into = Some(self.select_into()?);
        }
        let from = if self.eat_kw(Kw::FROM) { self.from()? } else { Vec::new() };
        let filter = self.filter()?;
        let mut group_by = Vec::new();
        let mut rollup = false;
        if self.eat_kws(&[Kw::GROUP, Kw::BY])? {
            if self.at_kw(Kw::ROLLUP) && self.peek(1) == Tok::LParen {
                self.advance();
                group_by = self.in_parens(Self::exprs)?;
                rollup = true;
            } else {
                group_by = self.exprs()?;
                rollup = self.at_kw(Kw::WITH) && self.peek(1) == Tok::Kw(Kw::ROLLUP);
                if rollup {
                    self.advance();
                    self.advance();
                }
            }
        }
        let having = if self.eat_kw(Kw::HAVING) { Some(self.expr()?) } else { None };
        let mut windows = Vec::new();
        if self.eat_kw(Kw::WINDOW) {
            windows = self.list(|p| {
                let name = p.ident()?;
                p.expect_kw(Kw::AS)?;
                Ok((name, p.window_spec()?))
            })?;
        }
        if self.eat_kw(Kw::QUALIFY) {
            self.expr()?;
            let message = "'QUALIFY clause' can be used only if the hypergraph optimizer is enabled.";
            return Err(ParseError::new(6037, "HY000", message));
        }
        let span = self.since(start);
        Ok(Select { hints, options, items, from, filter, group_by, rollup, having, windows, span })
    }

    pub fn filter(&mut self) -> Res<Option<Expr>> {
        if self.eat_kw(Kw::WHERE) { self.expr().map(Some) } else { Ok(None) }
    }

    fn select_options(&mut self) -> Res<SelectOptions> {
        let mut options = SelectOptions::default();
        let mut all = false;
        while let Tok::Kw(kw) = self.tok.kind {
            match kw {
                Kw::ALL => all = true,
                Kw::DISTINCT | Kw::DISTINCTROW => options.distinct = true,
                Kw::HIGH_PRIORITY => options.high_priority = true,
                Kw::STRAIGHT_JOIN => options.straight_join = true,
                Kw::SQL_SMALL_RESULT => options.small_result = true,
                Kw::SQL_BIG_RESULT => options.big_result = true,
                Kw::SQL_BUFFER_RESULT => options.buffer_result = true,
                Kw::SQL_NO_CACHE => options.no_cache = true,
                Kw::SQL_CALC_FOUND_ROWS => options.calc_found_rows = true,
                _ => break,
            }
            self.advance();
        }
        if all && options.distinct {
            return Err(ParseError::new(1221, "HY000", "Incorrect usage of ALL and DISTINCT"));
        }
        Ok(options)
    }

    fn select_items(&mut self) -> Res<Vec<SelectItem>> {
        let mut items = Vec::new();
        if self.at(Tok::Star) {
            let span = self.advance().span();
            items.push(SelectItem::Wildcard { schema: None, table: None, span });
            if !self.eat(Tok::Comma) {
                return Ok(items);
            }
        }
        items.extend(self.list(Self::select_item)?);
        Ok(items)
    }

    fn select_item(&mut self) -> Res<SelectItem> {
        let start = self.tok.start;
        if self.at_ident() && self.peek(1) == Tok::Dot {
            let qualified = self.peek(2) != Tok::Star;
            if !qualified || self.peek(3) == Tok::Dot && self.peek(4) == Tok::Star {
                let first = self.ident()?;
                let (schema, table) = if qualified { (Some(first), self.after_dot()?) } else { (None, first) };
                self.expect(Tok::Dot)?;
                self.expect(Tok::Star)?;
                return Ok(SelectItem::Wildcard { schema, table: Some(table), span: self.since(start) });
            }
        }
        let expr = self.expr()?;
        let end = self.last_end;
        let alias = if self.eat_kw(Kw::AS) || self.at(Tok::String) || self.at_ident() {
            let mut alias = self.ident_or_text()?;
            alias.name = alias.name.trim_start().to_owned();
            Some(alias)
        } else {
            None
        };
        let name = match &alias {
            Some(alias) => alias.name.clone(),
            None => self.name_of(&expr, start, end),
        };
        Ok(SelectItem::Expr { expr, alias, name })
    }

    /// What the server calls a column without an alias, made of the text from `start` to `end`.
    fn name_of(&self, expr: &Expr, start: usize, end: usize) -> String {
        let text = match &expr.kind {
            ExprKind::Column(column) => return column.name.name.clone(),
            ExprKind::Literal(Literal::Null) => return "NULL".to_owned(),
            ExprKind::Param(_) => return "?".to_owned(),
            ExprKind::Literal(Literal::String { value, .. }) => {
                let first = &value[..self.first_piece.min(value.len())];
                let text = first.split(|b| *b == 0).next().unwrap_or_default();
                text[text.iter().take_while(|b| **b <= b' ').count()..].to_vec()
            }
            ExprKind::Literal(Literal::Int(_) | Literal::Decimal(_) | Literal::Float(_)) => {
                expr.span.of(self.sql).to_vec()
            }
            ExprKind::Func { name, args } if name.schema.is_none() && name.name.name == "name_const" => {
                match args.first().map(|a| &a.kind) {
                    Some(ExprKind::Literal(Literal::String { value, .. })) => value.to_vec(),
                    _ => self.sql[start..end].to_vec(),
                }
            }
            _ => {
                // The text without the marks of `/*!80000 … */`, whose contents count.
                let mut text = Vec::with_capacity(end - start);
                let mut from = start;
                let first = self.lexer.markers.partition_point(|(_, mark_end)| *mark_end <= start);
                for (mark, mark_end) in &self.lexer.markers[first..] {
                    if *mark >= end {
                        break;
                    }
                    text.extend_from_slice(&self.sql[from.min(*mark)..*mark]);
                    from = *mark_end;
                }
                text.extend_from_slice(&self.sql[from.min(end)..end]);
                text
            }
        };
        let text = String::from_utf8_lossy(&text);
        text[..text.floor_char_boundary(LONGEST_NAME)].to_string()
    }

    pub fn order_by(&mut self) -> Res<Vec<OrderItem>> {
        if !self.eat_kws(&[Kw::ORDER, Kw::BY])? {
            return Ok(Vec::new());
        }
        self.list(|p| {
            let expr = p.expr()?;
            Ok(OrderItem { expr, desc: p.eat_any(&[Kw::ASC, Kw::DESC]) == Some(Kw::DESC) })
        })
    }

    /// After LIMIT: `n`, `offset, n` or `n OFFSET offset`.
    pub fn limit(&mut self) -> Res<Limit> {
        let first = self.limit_value()?;
        if self.eat(Tok::Comma) {
            return Ok(Limit { offset: Some(first), count: self.limit_value()? });
        }
        let offset = if self.eat_kw(Kw::OFFSET) { Some(self.limit_value()?) } else { None };
        Ok(Limit { offset, count: first })
    }

    /// An integer, a parameter, or a stored program's variable.
    pub fn limit_value(&mut self) -> Res<Expr> {
        let start = self.tok.start;
        let kind = match self.tok.kind {
            Tok::Int => {
                let value = self.number()?;
                ExprKind::Literal(Literal::Int(value))
            }
            Tok::Param => return self.simple_expr(),
            _ if self.at_ident() => {
                let name = self.local_variable()?;
                ExprKind::Column(ColumnName { schema: None, table: None, name })
            }
            _ => return Err(self.error()),
        };
        Ok(Expr { kind, span: self.since(start) })
    }

    /// The name of a stored program's variable: outside of one there are none.
    fn local_variable(&mut self) -> Res<Ident> {
        let name = self.ident()?;
        if self.program.is_none() {
            return Err(ParseError::new(1327, "42000", format!("Undeclared variable: {}", name.name)));
        }
        Ok(name)
    }

    fn locking(&mut self) -> Res<Locking> {
        if self.eat_kws(&[Kw::LOCK, Kw::IN, Kw::SHARE, Kw::MODE])? {
            return Ok(Locking { strength: LockStrength::Share, of: Vec::new(), wait: LockWait::Wait });
        }
        self.expect_kw(Kw::FOR)?;
        let strength = match self.expect_any(&[Kw::UPDATE, Kw::SHARE])? {
            Kw::UPDATE => LockStrength::Update,
            _ => LockStrength::Share,
        };
        let of = if self.eat_kw(Kw::OF) { self.list(Self::object_name)? } else { Vec::new() };
        let wait = if self.eat_kw(Kw::NOWAIT) {
            LockWait::NoWait
        } else if self.eat_kws(&[Kw::SKIP, Kw::LOCKED])? {
            LockWait::SkipLocked
        } else {
            LockWait::Wait
        };
        Ok(Locking { strength, of, wait })
    }

    fn select_into(&mut self) -> Res<SelectInto> {
        if self.depth != self.statement_depth + 1 {
            return Err(misplaced_into());
        }
        self.advance();
        if self.eat_kw(Kw::OUTFILE) {
            let path = self.string()?;
            let charset = if self.eat_charset()? { Some(self.charset_name()?) } else { None };
            return Ok(SelectInto::OutFile { path, charset, format: self.file_format()? });
        }
        if self.eat_kw(Kw::DUMPFILE) {
            return Ok(SelectInto::DumpFile(self.string()?));
        }
        Ok(SelectInto::Vars(self.list(Self::target_var)?))
    }

    /// `@a`, or a stored program's variable.
    pub fn target_var(&mut self) -> Res<IntoVar> {
        if self.at(Tok::UserVar) { self.user_var().map(IntoVar::User) } else { self.local_variable().map(IntoVar::Local) }
    }

    /// `FIELDS … LINES …` of SELECT INTO OUTFILE and LOAD DATA.
    pub fn file_format(&mut self) -> Res<FileFormat> {
        let mut format = FileFormat::default();
        if self.eat_any(&[Kw::FIELDS, Kw::COLUMNS]).is_some() {
            let mut any = false;
            loop {
                if self.eat_kws(&[Kw::TERMINATED, Kw::BY])? {
                    format.fields_terminated = Some(self.file_text()?);
                } else if self.at_any(&[Kw::OPTIONALLY, Kw::ENCLOSED]) {
                    format.optionally_enclosed = self.eat_kw(Kw::OPTIONALLY);
                    self.expect_kws(&[Kw::ENCLOSED, Kw::BY])?;
                    format.enclosed = Some(self.file_text()?);
                } else if self.eat_kws(&[Kw::ESCAPED, Kw::BY])? {
                    format.escaped = Some(self.file_text()?);
                } else {
                    break;
                }
                any = true;
            }
            if !any {
                return Err(self.error());
            }
        }
        if self.eat_kw(Kw::LINES) {
            let mut any = false;
            loop {
                if self.eat_kws(&[Kw::TERMINATED, Kw::BY])? {
                    format.lines_terminated = Some(self.file_text()?);
                } else if self.eat_kws(&[Kw::STARTING, Kw::BY])? {
                    format.lines_starting = Some(self.file_text()?);
                } else {
                    break;
                }
                any = true;
            }
            if !any {
                return Err(self.error());
            }
        }
        Ok(format)
    }

    /// A string, or bytes in hex or bits.
    fn file_text(&mut self) -> Res<Vec<u8>> {
        match self.tok.kind {
            Tok::Hex | Tok::Bit => match self.literal()? {
                Literal::Hex { value, .. } | Literal::Bit { value, .. } => Ok(value.into()),
                _ => Err(self.error()),
            },
            _ => self.string(),
        }
    }

    // Tables.

    /// After FROM.
    fn from(&mut self) -> Res<Vec<TableRef>> {
        if self.eat_kw(Kw::DUAL) {
            return Ok(Vec::new());
        }
        self.table_refs()
    }

    pub fn table_refs(&mut self) -> Res<Vec<TableRef>> {
        self.list(|p| p.table_ref(None))
    }

    /// Tables with their joins. `first` is the first of them, if it was parsed already.
    fn table_ref(&mut self, first: Option<TableRef>) -> Res<TableRef> {
        // As high as it is, it comes under the joins.
        let under = if first.is_some() { self.high } else { 0 };
        self.nest(|p| {
            p.high = under;
            let start = first.as_ref().map_or(p.tok.start, |t| t.span.start as usize);
            let first = match first {
                Some(table) => table,
                None => p.table_factor()?,
            };
            // Which join an ON belongs to shows only when it comes: to the last one without. So the
            // tables and joins are read in a row first, and put together after.
            let mut tables = vec![first];
            let mut joins: Vec<PendingJoin> = Vec::new();
            loop {
                if let Some((kind, natural)) = p.join_operator()? {
                    joins.push(PendingJoin { kind, natural, on: None });
                    tables.push(p.table_factor()?);
                    p.grow()?;
                    continue;
                }
                let on = p.at_kw(Kw::ON);
                if !on && !p.at_kw(Kw::USING) {
                    break;
                }
                // `DELETE FROM a USING b` has no join.
                let Some(join) = joins.iter().rposition(|j| j.on.is_none() && !j.natural) else { break };
                p.advance();
                let on = if on { JoinOn::On(p.expr()?) } else { JoinOn::Using(p.idents()?) };
                joins[join].on = Some((on, tables.len()));
            }
            if joins.iter().any(|j| j.on.is_none() && !j.natural && matches!(j.kind, JoinKind::Left | JoinKind::Right)) {
                return Err(p.error());
            }
            let end = p.last_end;
            let mut tables = tables.into_iter();
            let mut joins = joins.into_iter().peekable();
            Ok(join_up(&mut tables, &mut joins, usize::MAX, &mut 0, Span::new(start, end)))
        })
    }

    /// `[INNER | CROSS] JOIN`, `STRAIGHT_JOIN`, `LEFT [OUTER] JOIN`, `NATURAL …`: its kind, and
    /// whether it is natural.
    fn join_operator(&mut self) -> Res<Option<(JoinKind, bool)>> {
        let natural = self.eat_kw(Kw::NATURAL);
        let kind = match self.tok.kind {
            Tok::Kw(Kw::STRAIGHT_JOIN) if !natural => {
                self.advance();
                return Ok(Some((JoinKind::Straight, false)));
            }
            Tok::Kw(Kw::JOIN) => JoinKind::Inner,
            Tok::Kw(Kw::INNER) => {
                self.advance();
                JoinKind::Inner
            }
            Tok::Kw(Kw::CROSS) if !natural => {
                self.advance();
                JoinKind::Inner
            }
            Tok::Kw(kw @ (Kw::LEFT | Kw::RIGHT)) => {
                self.advance();
                self.eat_kw(Kw::OUTER);
                if kw == Kw::LEFT { JoinKind::Left } else { JoinKind::Right }
            }
            _ if natural => return Err(self.error()),
            _ => return Ok(None),
        };
        self.expect_kw(Kw::JOIN)?;
        Ok(Some((kind, natural)))
    }

    #[inline(never)]
    fn table_factor(&mut self) -> Res<TableRef> {
        let start = self.tok.start;
        let kind = match self.tok.kind {
            Tok::LParen => {
                self.advance();
                match self.table_paren()? {
                    FromParen::Table(table) => return Ok(table),
                    FromParen::Query(query) => return self.derived(false, query, start),
                }
            }
            Tok::Kw(Kw::LATERAL) => {
                self.advance();
                let query = self.subquery()?;
                return self.derived(true, query, start);
            }
            Tok::Kw(Kw::JSON_TABLE) => TableRefKind::JsonTable(Box::new(self.json_table()?)),
            Tok::LBrace => {
                self.advance();
                if !self.at_kw(Kw::OJ) {
                    return Err(self.error());
                }
                self.advance();
                let table = self.table_ref(None)?;
                self.expect(Tok::RBrace)?;
                return Ok(table);
            }
            _ => TableRefKind::Table(self.named_table()?),
        };
        Ok(TableRef { kind, span: self.since(start) })
    }

    fn derived(&mut self, lateral: bool, query: Query, start: usize) -> Res<TableRef> {
        self.eat_kw(Kw::AS);
        if !self.at_ident() {
            // A word that can't be a name is a syntax error; its absence has an error of its own.
            return Err(ParseError::new(1248, "42000", "Every derived table must have its own alias"));
        }
        let alias = self.ident()?;
        let columns = if self.at(Tok::LParen) { self.idents()? } else { Vec::new() };
        let kind = TableRefKind::Derived { lateral, query: Box::new(query), alias, columns };
        Ok(TableRef { kind, span: self.since(start) })
    }

    /// Tables or a query in parentheses, whose `(` was parsed, and their `)`. As in
    /// [`Parser::paren`], what follows an inner query tells what it is.
    fn table_paren(&mut self) -> Res<FromParen> {
        self.nest(|p| {
            let start = p.tok.start;
            if p.at_query() {
                let query = p.query()?;
                p.expect(Tok::RParen)?;
                return Ok(FromParen::Query(query));
            }
            let mut first = None;
            if p.eat(Tok::LParen) {
                first = Some(match p.table_paren()? {
                    FromParen::Table(table) => table,
                    FromParen::Query(query) if p.at_query_tail() => {
                        let query = p.query_after(query)?;
                        p.expect(Tok::RParen)?;
                        return Ok(FromParen::Query(query));
                    }
                    FromParen::Query(query) if p.eat(Tok::RParen) => return Ok(FromParen::Query(query)),
                    FromParen::Query(query) => p.derived(false, query, start)?,
                });
            }
            let mut tables = vec![p.table_ref(first)?];
            while p.eat(Tok::Comma) {
                tables.push(p.table_ref(None)?);
            }
            p.expect(Tok::RParen)?;
            if tables.len() == 1 {
                return Ok(FromParen::Table(tables.remove(0)));
            }
            Ok(FromParen::Table(TableRef { kind: TableRefKind::List(tables), span: p.since(start) }))
        })
    }

    fn named_table(&mut self) -> Res<NamedTable> {
        let name = self.object_name()?;
        let partitions = self.partition_names()?;
        let alias = self.table_alias()?;
        if self.eat_kw(Kw::TABLESAMPLE) {
            self.expect_any(&[Kw::SYSTEM, Kw::BERNOULLI])?;
            self.in_parens(Self::expr)?;
            return Err(ParseError::unsupported("TABLESAMPLE"));
        }
        Ok(NamedTable { name, partitions, alias, index_hints: self.index_hints()? })
    }

    pub fn table_alias(&mut self) -> Res<Option<Ident>> {
        if self.eat_kw(Kw::AS) || self.at_ident() { self.ident().map(Some) } else { Ok(None) }
    }

    /// `PARTITION (p0, p1)`
    pub fn partition_names(&mut self) -> Res<Vec<Ident>> {
        if self.eat_kw(Kw::PARTITION) { self.idents() } else { Ok(Vec::new()) }
    }

    fn index_hints(&mut self) -> Res<Vec<IndexHint>> {
        let mut hints: Vec<IndexHint> = Vec::new();
        while let Some(kw) = self.eat_any(&[Kw::USE, Kw::FORCE, Kw::IGNORE]) {
            let kind = match kw {
                Kw::USE => IndexHintKind::Use,
                Kw::FORCE => IndexHintKind::Force,
                _ => IndexHintKind::Ignore,
            };
            self.expect_any(&[Kw::INDEX, Kw::KEY])?;
            let scope = if !self.eat_kw(Kw::FOR) {
                None
            } else if self.eat_kw(Kw::JOIN) {
                Some(IndexHintScope::Join)
            } else if self.eat_kws(&[Kw::ORDER, Kw::BY])? {
                Some(IndexHintScope::OrderBy)
            } else {
                self.expect_kws(&[Kw::GROUP, Kw::BY])?;
                Some(IndexHintScope::GroupBy)
            };
            let indexes = self.in_parens(|p| {
                if kind == IndexHintKind::Use && p.at(Tok::RParen) {
                    return Ok(Vec::new());
                }
                p.list(|p| if p.at_kw(Kw::PRIMARY) { p.any_word() } else { p.ident() })
            })?;
            hints.push(IndexHint { kind, scope, indexes });
        }
        let has = |kind| hints.iter().any(|h| h.kind == kind);
        if has(IndexHintKind::Use) && has(IndexHintKind::Force) {
            return Err(ParseError::new(1221, "HY000", "Incorrect usage of USE INDEX and FORCE INDEX"));
        }
        Ok(hints)
    }

    fn json_table(&mut self) -> Res<JsonTable> {
        self.advance();
        let (doc, path, columns) = self.in_parens(|p| {
            let doc = p.expr()?;
            p.expect(Tok::Comma)?;
            let path = p.string()?;
            Ok((doc, path, p.json_columns()?))
        })?;
        self.eat_kw(Kw::AS);
        if !self.at_ident() {
            return Err(ParseError::new(3667, "42000", "Every table function must have an alias."));
        }
        Ok(JsonTable { doc, path, columns, alias: self.ident()? })
    }

    fn json_columns(&mut self) -> Res<Vec<JsonTableColumn>> {
        self.expect_kw(Kw::COLUMNS)?;
        let columns = self.nest(|p| p.in_parens(|p| p.list(Self::json_column)))?;
        self.grow()?;
        Ok(columns)
    }

    fn json_column(&mut self) -> Res<JsonTableColumn> {
        if self.at_kw(Kw::NESTED) && matches!(self.peek(1), Tok::Kw(Kw::PATH) | Tok::String) {
            self.advance();
            self.eat_kw(Kw::PATH);
            let path = self.string()?;
            return Ok(JsonTableColumn::Nested { path, columns: self.json_columns()? });
        }
        let name = self.ident()?;
        if self.eat_kws(&[Kw::FOR, Kw::ORDINALITY])? {
            return Ok(JsonTableColumn::Ordinality(name));
        }
        let ty = self.data_type()?;
        if self.eat_kws(&[Kw::EXISTS, Kw::PATH])? {
            return Ok(JsonTableColumn::Exists { name, ty, path: self.string()? });
        }
        self.expect_kw(Kw::PATH)?;
        let path = self.string()?;
        let (on_empty, on_error) = self.on_json(true)?;
        Ok(JsonTableColumn::Path { name, ty, path, on_empty, on_error })
    }

    // Optimizer hints.

    /// `/*+ … */`. What the server only warns about is dropped, with what follows it.
    pub fn hints(&mut self) -> Res<Vec<Hint>> {
        let mut hints = Vec::new();
        while self.at(Tok::Hint) {
            let token = self.advance();
            let mut text = &self.sql[token.start + 3..token.end - 2];
            while let Some(hint) = next_hint(&mut text) {
                hints.push(hint);
            }
        }
        Ok(hints)
    }
}

fn misplaced_into() -> ParseError {
    let message = "Misplaced INTO clause, INTO is not allowed inside subqueries, and must be placed at end of UNION clauses.";
    ParseError::new(3954, "HY000", message)
}

/// How many bytes of an expression's text name its column.
const LONGEST_NAME: usize = 255;

/// Puts tables and joins together: those that come before the `until`th table was read. A join with
/// an ON has on its right all that was read between the two; one without has one table.
fn join_up(
    tables: &mut std::vec::IntoIter<TableRef>,
    joins: &mut std::iter::Peekable<std::vec::IntoIter<PendingJoin>>,
    until: usize,
    read: &mut usize,
    span: Span,
) -> TableRef {
    let take = |tables: &mut std::vec::IntoIter<TableRef>, read: &mut usize| {
        *read += 1;
        // There is one table more than there are joins.
        tables.next().unwrap_or(TableRef { kind: TableRefKind::List(Vec::new()), span })
    };
    let mut left = take(tables, read);
    while *read < until
        && let Some(join) = joins.next()
    {
        let (right, on) = match join.on {
            Some((on, end)) if end > *read + 1 => (crate::deeper(|| join_up(tables, joins, end, read, span)), Some(on)),
            Some((on, _)) => (take(tables, read), Some(on)),
            None => (take(tables, read), None),
        };
        let span = Span { start: left.span.start, end: right.span.end };
        let kind = TableRefKind::Join(Box::new(Join { left, right, kind: join.kind, natural: join.natural, on }));
        left = TableRef { kind, span };
    }
    left
}

/// The hints that name tables, indexes or a strategy: known, and not read further.
const HINTS: &[&str] = &[
    "BKA", "BNL", "DERIVED_CONDITION_PUSHDOWN", "GROUP_INDEX", "HASH_JOIN", "INDEX", "INDEX_MERGE", "JOIN_FIXED_ORDER",
    "JOIN_INDEX", "JOIN_ORDER", "JOIN_PREFIX", "JOIN_SUFFIX", "MERGE", "MRR", "NO_BKA", "NO_BNL",
    "NO_DERIVED_CONDITION_PUSHDOWN", "NO_GROUP_INDEX", "NO_HASH_JOIN", "NO_ICP", "NO_INDEX", "NO_INDEX_MERGE",
    "NO_JOIN_INDEX", "NO_MERGE", "NO_MRR", "NO_ORDER_INDEX", "NO_RANGE_OPTIMIZATION", "NO_SEMIJOIN", "NO_SKIP_SCAN",
    "ORDER_INDEX", "RESOURCE_GROUP", "SEMIJOIN", "SKIP_SCAN", "SUBQUERY",
];

fn next_hint(text: &mut &[u8]) -> Option<Hint> {
    let blank = |b: &u8| b.is_ascii_whitespace() || *b == b',';
    let trimmed = &text[text.iter().take_while(|b| blank(b)).count()..];
    let word = trimmed.iter().take_while(|b| crate::lexer::is_word(**b)).count();
    let name = String::from_utf8_lossy(&trimmed[..word]).to_ascii_uppercase();
    let rest = trimmed[word..].trim_ascii_start().strip_prefix(b"(")?;
    // Up to the parenthesis that closes it, passing those in quotes.
    let mut quote = None;
    let end = rest.iter().position(|b| match quote {
        Some(q) => {
            if *b == q {
                quote = None;
            }
            false
        }
        None if matches!(b, b'\'' | b'"' | b'`') => {
            quote = Some(*b);
            false
        }
        None => *b == b')',
    })?;
    *text = &rest[end + 1..];
    let args = std::str::from_utf8(&rest[..end]).ok()?.trim();
    let ident = |name: &str| Ident { name: name.trim().trim_matches('`').to_owned(), span: Span::default() };
    Some(match name.as_str() {
        "MAX_EXECUTION_TIME" => Hint::MaxExecutionTime(args.parse().ok()?),
        "QB_NAME" => Hint::QueryBlockName(ident(args)),
        "SET_VAR" => {
            let (name, value) = args.split_once('=')?;
            let value = value.trim();
            let value = if let Ok(n) = value.parse() {
                Literal::Int(n)
            } else if value.starts_with(['\'', '"']) {
                Literal::String { value: unquote(value.as_bytes(), true).into(), charset: None }
            } else if value.parse::<f64>().is_ok() {
                Literal::Decimal(value.to_owned())
            } else {
                Literal::String { value: value.as_bytes().to_vec().into(), charset: None }
            };
            Hint::SetVar { name: ident(name), value }
        }
        known if HINTS.contains(&known) => Hint::Other { args: args.to_owned(), name },
        _ => return None,
    })
}
