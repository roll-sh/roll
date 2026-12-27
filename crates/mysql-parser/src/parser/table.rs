//! CREATE TABLE and ALTER TABLE: columns, indexes, keys, options and partitions.

use super::*;

impl Parser<'_> {
    /// After `CREATE [TEMPORARY] TABLE`.
    pub fn create_table(&mut self, temporary: bool) -> Res<StatementKind> {
        let if_not_exists = self.if_not_exists()?;
        let name = self.object_name()?;
        let mut table = CreateTable {
            temporary,
            if_not_exists,
            name,
            like: None,
            elements: Vec::new(),
            options: Vec::new(),
            partitioning: None,
            duplicates: None,
            query: None,
        };
        if self.eat_kw(Kw::LIKE) {
            table.like = Some(self.object_name()?);
            return Ok(StatementKind::CreateTable(Box::new(table)));
        }
        if self.at(Tok::LParen) && self.peek(1) == Tok::Kw(Kw::LIKE) {
            self.advance();
            self.advance();
            table.like = Some(self.object_name()?);
            self.expect(Tok::RParen)?;
            return Ok(StatementKind::CreateTable(Box::new(table)));
        }
        let query = matches!(self.peek(1), Tok::LParen | Tok::Kw(Kw::SELECT | Kw::WITH | Kw::TABLE | Kw::VALUES));
        if self.at(Tok::LParen) && !query {
            table.elements = self.in_parens(|p| p.list(Self::table_element))?;
        }
        table.options = self.table_options()?;
        if self.at_kw(Kw::PARTITION) {
            table.partitioning = Some(self.partitioning()?);
        }
        table.duplicates = self.on_duplicate();
        let announced = table.duplicates.is_some() | self.eat_kw(Kw::AS);
        let query = announced || table.elements.is_empty();
        if query || self.at_query() || self.at(Tok::LParen) {
            if !self.at_query() && !self.at(Tok::LParen) {
                // Without columns or a query it parses: that the table has no columns is the engine's
                // to say.
                if matches!(self.tok.kind, Tok::End | Tok::Semicolon) && !announced {
                    return Ok(StatementKind::CreateTable(Box::new(table)));
                }
                return Err(self.error());
            }
            table.query = Some(self.plain_query()?);
        }
        Ok(StatementKind::CreateTable(Box::new(table)))
    }

    fn table_element(&mut self) -> Res<TableElement> {
        if let Some(element) = self.constraint()? {
            return Ok(element);
        }
        Ok(TableElement::Column(Box::new(self.column_def()?)))
    }

    /// An index, a foreign key or a CHECK, if one begins here.
    fn constraint(&mut self) -> Res<Option<TableElement>> {
        let start = self.tok.start;
        let constrained = self.eat_kw(Kw::CONSTRAINT);
        let constraint = if constrained && self.at_ident() { Some(self.ident()?) } else { None };
        let element = match self.tok.kind {
            Tok::Kw(Kw::PRIMARY) => {
                self.advance();
                self.expect_kw(Kw::KEY)?;
                TableElement::Index(self.index_def(IndexKind::Primary, constraint, start)?)
            }
            Tok::Kw(Kw::UNIQUE) => {
                self.advance();
                let _ = self.eat_any(&[Kw::INDEX, Kw::KEY]);
                TableElement::Index(self.index_def(IndexKind::Unique, constraint, start)?)
            }
            Tok::Kw(Kw::FOREIGN) => {
                self.advance();
                self.expect_kw(Kw::KEY)?;
                let name = if self.at_ident() { Some(self.ident()?) } else { None };
                let columns = self.idents()?;
                self.expect_kw(Kw::REFERENCES)?;
                let references = self.references()?;
                TableElement::ForeignKey(ForeignKey { constraint, name, columns, references, span: self.since(start) })
            }
            Tok::Kw(Kw::CHECK) => {
                self.advance();
                TableElement::Check(self.check(constraint)?)
            }
            _ if constrained => return Err(self.error()),
            Tok::Kw(Kw::INDEX | Kw::KEY) => {
                self.advance();
                TableElement::Index(self.index_def(IndexKind::Plain, None, start)?)
            }
            Tok::Kw(kw @ (Kw::FULLTEXT | Kw::SPATIAL)) => {
                self.advance();
                let _ = self.eat_any(&[Kw::INDEX, Kw::KEY]);
                let kind = if kw == Kw::FULLTEXT { IndexKind::FullText } else { IndexKind::Spatial };
                TableElement::Index(self.index_def(kind, None, start)?)
            }
            _ => return Ok(None),
        };
        Ok(Some(element))
    }

    /// `[name] [USING BTREE] (parts) options`, after the words that say its kind.
    fn index_def(&mut self, kind: IndexKind, constraint: Option<Ident>, start: usize) -> Res<IndexDef> {
        let name = if self.at_ident() { Some(self.ident()?) } else { None };
        self.index_rest(kind, constraint, name, start)
    }

    pub fn index_rest(
        &mut self,
        kind: IndexKind,
        constraint: Option<Ident>,
        name: Option<Ident>,
        start: usize,
    ) -> Res<IndexDef> {
        let special = matches!(kind, IndexKind::FullText | IndexKind::Spatial);
        let using = if special { None } else { self.index_using()? };
        let mut options = IndexOptions { using, ..IndexOptions::default() };
        let parts = self.index_parts()?;
        self.index_options(kind, &mut options)?;
        Ok(IndexDef { kind, constraint, name, parts, options, span: self.since(start) })
    }

    pub fn index_using(&mut self) -> Res<Option<IndexAlgorithm>> {
        if self.eat_any(&[Kw::USING, Kw::TYPE]).is_none() {
            return Ok(None);
        }
        Ok(Some(match self.expect_any(&[Kw::BTREE, Kw::HASH, Kw::RTREE])? {
            Kw::BTREE => IndexAlgorithm::BTree,
            Kw::HASH => IndexAlgorithm::Hash,
            _ => IndexAlgorithm::RTree,
        }))
    }

    pub fn index_parts(&mut self) -> Res<Vec<IndexPart>> {
        self.in_parens(|p| {
            p.list(|p| {
                let key = if p.at(Tok::LParen) {
                    IndexKey::Expr(p.in_parens(Self::expr)?)
                } else {
                    let name = p.ident()?;
                    IndexKey::Column { name, length: p.digits()? }
                };
                Ok(IndexPart { key, desc: p.eat_any(&[Kw::ASC, Kw::DESC]) == Some(Kw::DESC) })
            })
        })
    }

    fn index_options(&mut self, kind: IndexKind, options: &mut IndexOptions) -> Res<()> {
        loop {
            match self.tok.kind {
                Tok::Kw(Kw::USING | Kw::TYPE) if !matches!(kind, IndexKind::FullText | IndexKind::Spatial) => options.using = self.index_using()?,
                Tok::Kw(Kw::KEY_BLOCK_SIZE) => {
                    self.advance();
                    self.eat_eq();
                    options.key_block_size = Some(self.number()?);
                }
                Tok::Kw(Kw::COMMENT) => {
                    self.advance();
                    options.comment = Some(self.string()?);
                }
                Tok::Kw(Kw::WITH) if kind == IndexKind::FullText => {
                    self.advance();
                    self.expect_kw(Kw::PARSER)?;
                    options.parser = Some(self.ident()?);
                }
                Tok::Kw(kw @ (Kw::VISIBLE | Kw::INVISIBLE)) => {
                    self.advance();
                    options.visible = Some(kw == Kw::VISIBLE);
                }
                Tok::Kw(Kw::ENGINE_ATTRIBUTE) => {
                    self.advance();
                    self.eat_eq();
                    options.engine_attribute = Some(self.string()?);
                }
                Tok::Kw(Kw::SECONDARY_ENGINE_ATTRIBUTE) => {
                    self.advance();
                    self.eat_eq();
                    options.secondary_engine_attribute = Some(self.string()?);
                }
                _ => return Ok(()),
            }
        }
    }

    /// `(expr) [NOT ENFORCED]`, after CHECK.
    fn check(&mut self, name: Option<Ident>) -> Res<Check> {
        let expr = self.in_parens(Self::expr)?;
        let enforced = if self.at_kw(Kw::NOT) && self.peek(1) == Tok::Kw(Kw::ENFORCED) {
            self.advance();
            self.advance();
            Some(false)
        } else {
            self.eat_kw(Kw::ENFORCED).then_some(true)
        };
        Ok(Check { name, expr, enforced })
    }

    /// After REFERENCES.
    fn references(&mut self) -> Res<References> {
        let table = self.object_name()?;
        let columns = if self.at(Tok::LParen) { self.idents()? } else { Vec::new() };
        let mut matching = None;
        if self.eat_kw(Kw::MATCH) {
            matching = Some(match self.expect_any(&[Kw::FULL, Kw::PARTIAL, Kw::SIMPLE])? {
                Kw::FULL => FkMatch::Full,
                Kw::PARTIAL => FkMatch::Partial,
                _ => FkMatch::Simple,
            });
        }
        let mut references = References { table, columns, matching, on_delete: None, on_update: None };
        while (references.on_delete.is_none() || references.on_update.is_none()) && self.eat_kw(Kw::ON) {
            let delete = references.on_delete.is_none() && self.eat_kw(Kw::DELETE);
            if !delete && references.on_update.is_some() {
                return Err(self.error());
            }
            if !delete {
                self.expect_kw(Kw::UPDATE)?;
            }
            let action = match self.expect_any(&[Kw::RESTRICT, Kw::CASCADE, Kw::SET, Kw::NO])? {
                Kw::RESTRICT => FkAction::Restrict,
                Kw::CASCADE => FkAction::Cascade,
                Kw::NO => {
                    self.expect_kw(Kw::ACTION)?;
                    FkAction::NoAction
                }
                _ => match self.expect_any(&[Kw::NULL, Kw::DEFAULT])? {
                    Kw::NULL => FkAction::SetNull,
                    _ => FkAction::SetDefault,
                },
            };
            *(if delete { &mut references.on_delete } else { &mut references.on_update }) = Some(action);
        }
        Ok(references)
    }

    fn column_def(&mut self) -> Res<ColumnDef> {
        let name = self.ident()?;
        self.column_rest(name)
    }

    /// A column after its name.
    #[inline(never)]
    fn column_rest(&mut self, name: Ident) -> Res<ColumnDef> {
        let serial = self.at_kw(Kw::SERIAL);
        let ty = self.data_type()?;
        let mut column = ColumnDef {
            name,
            ty,
            nullable: serial.then_some(false),
            default: None,
            on_update: None,
            auto_increment: serial,
            unique: serial,
            primary: false,
            visible: None,
            comment: None,
            generated: None,
            checks: Vec::new(),
            references: None,
            srid: None,
            column_format: None,
            storage: None,
            engine_attribute: None,
            secondary_engine_attribute: None,
        };
        if self.eat_kws(&[Kw::GENERATED, Kw::ALWAYS])? || self.at_kw(Kw::AS) {
            self.expect_kw(Kw::AS)?;
            let expr = self.in_parens(Self::expr)?;
            let stored = self.eat_any(&[Kw::VIRTUAL, Kw::STORED]) == Some(Kw::STORED);
            column.generated = Some(Generated { expr, stored });
        }
        while self.column_attribute(&mut column)? {}
        Ok(column)
    }

    fn column_attribute(&mut self, column: &mut ColumnDef) -> Res<bool> {
        let Tok::Kw(kw) = self.tok.kind else { return Ok(false) };
        // A generated column has fewer attributes.
        let what = match kw {
            Kw::DEFAULT => "DEFAULT",
            Kw::ON => "ON UPDATE",
            Kw::AUTO_INCREMENT => "AUTO_INCREMENT",
            Kw::SERIAL => "SERIAL DEFAULT VALUE",
            _ => "",
        };
        if !what.is_empty() && column.generated.is_some() {
            let message = format!("Incorrect usage of {what} and generated column");
            return Err(ParseError::new(1221, "HY000", message));
        }
        match kw {
            Kw::NULL => {
                self.advance();
                column.nullable = Some(true);
            }
            Kw::NOT => {
                self.advance();
                self.expect_kw(Kw::NULL)?;
                column.nullable = Some(false);
            }
            Kw::DEFAULT => {
                self.advance();
                column.default = Some(self.column_default()?);
            }
            Kw::ON => {
                self.advance();
                self.expect_kw(Kw::UPDATE)?;
                column.on_update = Some(self.now()?);
            }
            Kw::AUTO_INCREMENT => {
                self.advance();
                column.auto_increment = true;
            }
            // `SERIAL DEFAULT VALUE`
            Kw::SERIAL => {
                self.advance();
                self.expect_kws(&[Kw::DEFAULT, Kw::VALUE])?;
                column.nullable = Some(false);
                column.auto_increment = true;
                column.unique = true;
            }
            Kw::UNIQUE => {
                self.advance();
                self.eat_kw(Kw::KEY);
                column.unique = true;
            }
            Kw::PRIMARY | Kw::KEY => {
                self.advance();
                if kw == Kw::PRIMARY {
                    self.expect_kw(Kw::KEY)?;
                }
                column.primary = true;
            }
            Kw::VISIBLE | Kw::INVISIBLE => {
                self.advance();
                column.visible = Some(kw == Kw::VISIBLE);
            }
            Kw::COMMENT => {
                self.advance();
                column.comment = Some(self.string()?);
            }
            Kw::COLLATE => {
                if column.ty.collate.is_some() {
                    return Err(ParseError::near("Multiple COLLATE clauses", self.sql, self.tok.start));
                }
                self.advance();
                column.ty.collate = Some(self.charset_name()?);
            }
            Kw::CONSTRAINT | Kw::CHECK => {
                let mut name = None;
                if self.eat_kw(Kw::CONSTRAINT) && self.at_ident() {
                    name = Some(self.ident()?);
                }
                self.expect_kw(Kw::CHECK)?;
                column.checks.push(self.check(name)?);
            }
            Kw::REFERENCES => {
                self.advance();
                column.references = Some(self.references()?);
                // It is the last.
                return Ok(false);
            }
            Kw::SRID => {
                self.advance();
                column.srid = Some(self.number32()?);
            }
            Kw::COLUMN_FORMAT => {
                self.advance();
                column.column_format = Some(match self.expect_any(&[Kw::FIXED, Kw::DYNAMIC, Kw::DEFAULT])? {
                    Kw::FIXED => ColumnFormat::Fixed,
                    Kw::DYNAMIC => ColumnFormat::Dynamic,
                    _ => ColumnFormat::Default,
                });
            }
            Kw::STORAGE => {
                self.advance();
                column.storage = Some(self.storage()?);
            }
            Kw::ENGINE_ATTRIBUTE => {
                self.advance();
                self.eat_eq();
                column.engine_attribute = Some(self.string()?);
            }
            Kw::SECONDARY_ENGINE_ATTRIBUTE => {
                self.advance();
                self.eat_eq();
                column.secondary_engine_attribute = Some(self.string()?);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn storage(&mut self) -> Res<ColumnStorage> {
        Ok(match self.expect_any(&[Kw::DISK, Kw::MEMORY])? {
            Kw::DISK => ColumnStorage::Disk,
            _ => ColumnStorage::Memory,
        })
    }

    /// `NOW(n)` or one of its other names, as a call of `now`.
    fn now(&mut self) -> Res<Expr> {
        let start = self.tok.start;
        let is_now = self.at_any(&[Kw::CURRENT_TIMESTAMP, Kw::LOCALTIME, Kw::LOCALTIMESTAMP])
            || self.at(Tok::Func) && self.text(self.tok).eq_ignore_ascii_case(b"now");
        if !is_now {
            return Err(self.error());
        }
        let kind = self.clock("now", true)?;
        Ok(Expr { kind, span: self.since(start) })
    }

    /// After DEFAULT.
    fn column_default(&mut self) -> Res<ColumnDefault> {
        match self.tok.kind {
            Tok::LParen => self.in_parens(Self::expr).map(ColumnDefault::Expr),
            Tok::Kw(Kw::CURRENT_TIMESTAMP | Kw::LOCALTIME | Kw::LOCALTIMESTAMP) | Tok::Func => {
                self.now().map(ColumnDefault::Value)
            }
            _ => self.signed_literal().map(ColumnDefault::Value),
        }
    }

    // Options.

    /// Any number of them, with or without commas between.
    fn table_options(&mut self) -> Res<Vec<TableOption>> {
        let mut options = Vec::new();
        let mut comma = false;
        while let Some(option) = self.table_option()? {
            options.push(option);
            comma = self.eat(Tok::Comma);
        }
        if comma { Err(self.error()) } else { Ok(options) }
    }

    #[inline(never)]
    fn table_option(&mut self) -> Res<Option<TableOption>> {
        let Tok::Kw(mut kw) = self.tok.kind else { return Ok(None) };
        if kw == Kw::DEFAULT {
            // `DEFAULT CHARSET`, `DEFAULT COLLATE`, `DEFAULT ENCRYPTION`
            kw = match self.peek(1) {
                Tok::Kw(next @ (Kw::CHARSET | Kw::CHARACTER | Kw::CHAR | Kw::COLLATE | Kw::ENCRYPTION)) => next,
                _ => {
                    self.advance();
                    return Err(self.error());
                }
            };
            self.advance();
        }
        if matches!(kw, Kw::CHARSET | Kw::CHARACTER | Kw::CHAR) {
            if !self.eat_charset()? {
                return Err(self.error());
            }
            self.eat_eq();
            return Ok(Some(TableOption::Charset(self.charset_name()?)));
        }
        if kw == Kw::START {
            self.advance();
            self.expect_kw(Kw::TRANSACTION)?;
            return Ok(Some(TableOption::StartTransaction));
        }
        if matches!(kw, Kw::DATA | Kw::INDEX) {
            self.advance();
            self.expect_kw(Kw::DIRECTORY)?;
            self.eat_eq();
            let path = self.string()?;
            return Ok(Some(if kw == Kw::DATA {
                TableOption::DataDirectory(path)
            } else {
                TableOption::IndexDirectory(path)
            }));
        }
        let known = matches!(
            kw,
            Kw::ENGINE | Kw::SECONDARY_ENGINE | Kw::AUTO_INCREMENT | Kw::AVG_ROW_LENGTH | Kw::AUTOEXTEND_SIZE | Kw::COLLATE
                | Kw::CHECKSUM | Kw::TABLE_CHECKSUM | Kw::COMMENT | Kw::COMPRESSION | Kw::CONNECTION
                | Kw::DELAY_KEY_WRITE | Kw::ENCRYPTION | Kw::ENGINE_ATTRIBUTE | Kw::SECONDARY_ENGINE_ATTRIBUTE
                | Kw::INSERT_METHOD | Kw::KEY_BLOCK_SIZE | Kw::MAX_ROWS | Kw::MIN_ROWS | Kw::PACK_KEYS | Kw::PASSWORD
                | Kw::ROW_FORMAT | Kw::STATS_AUTO_RECALC | Kw::STATS_PERSISTENT | Kw::STATS_SAMPLE_PAGES | Kw::STORAGE
                | Kw::TABLESPACE | Kw::UNION
        );
        if !known {
            return Ok(None);
        }
        self.advance();
        self.eat_eq();
        Ok(Some(match kw {
            Kw::ENGINE => TableOption::Engine(self.ident_or_text()?),
            Kw::SECONDARY_ENGINE => TableOption::SecondaryEngine(if self.eat_kw(Kw::NULL) {
                None
            } else {
                Some(self.ident_or_text()?)
            }),
            Kw::AUTO_INCREMENT => TableOption::AutoIncrement(self.number()?),
            Kw::AVG_ROW_LENGTH => TableOption::AvgRowLength(self.number()?),
            Kw::AUTOEXTEND_SIZE => TableOption::AutoextendSize(self.size()?),
            Kw::COLLATE => TableOption::Collate(self.charset_name()?),
            Kw::CHECKSUM | Kw::TABLE_CHECKSUM => TableOption::Checksum(self.flag()?),
            Kw::COMMENT => TableOption::Comment(self.string()?),
            Kw::COMPRESSION => TableOption::Compression(self.string()?),
            Kw::CONNECTION => TableOption::Connection(self.string()?),
            Kw::DELAY_KEY_WRITE => TableOption::DelayKeyWrite(self.flag()?),
            Kw::ENCRYPTION => TableOption::Encryption(self.string()?),
            Kw::ENGINE_ATTRIBUTE => TableOption::EngineAttribute(self.string()?),
            Kw::SECONDARY_ENGINE_ATTRIBUTE => TableOption::SecondaryEngineAttribute(self.string()?),
            Kw::INSERT_METHOD => {
                TableOption::InsertMethod(match self.expect_any(&[Kw::NO, Kw::FIRST, Kw::LAST])? {
                    Kw::NO => InsertMethod::No,
                    Kw::FIRST => InsertMethod::First,
                    _ => InsertMethod::Last,
                })
            }
            Kw::KEY_BLOCK_SIZE => TableOption::KeyBlockSize(self.number()?),
            Kw::MAX_ROWS => TableOption::MaxRows(self.number()?),
            Kw::MIN_ROWS => TableOption::MinRows(self.number()?),
            Kw::PACK_KEYS => TableOption::PackKeys(self.or_default(Self::flag)?),
            Kw::PASSWORD => TableOption::Password(self.string()?),
            Kw::ROW_FORMAT => {
                let formats =
                    [Kw::DEFAULT, Kw::DYNAMIC, Kw::FIXED, Kw::COMPRESSED, Kw::REDUNDANT, Kw::COMPACT];
                TableOption::RowFormat(match self.expect_any(&formats)? {
                    Kw::DEFAULT => RowFormat::Default,
                    Kw::DYNAMIC => RowFormat::Dynamic,
                    Kw::FIXED => RowFormat::Fixed,
                    Kw::COMPRESSED => RowFormat::Compressed,
                    Kw::REDUNDANT => RowFormat::Redundant,
                    _ => RowFormat::Compact,
                })
            }
            Kw::STATS_AUTO_RECALC => TableOption::StatsAutoRecalc(self.or_default(Self::flag)?),
            Kw::STATS_PERSISTENT => TableOption::StatsPersistent(self.or_default(Self::flag)?),
            Kw::STATS_SAMPLE_PAGES => {
                let start = self.tok.start;
                let pages = self.or_default(Self::number)?;
                if pages.is_some_and(|n| !(1..=65535).contains(&n)) {
                    let what = "The valid range for stats_sample_pages is [1, 65535]. Error";
                    return Err(ParseError::near(what, self.sql, start));
                }
                TableOption::StatsSamplePages(pages)
            }
            Kw::STORAGE => TableOption::Storage(self.storage()?),
            Kw::TABLESPACE => TableOption::Tablespace(self.ident_or_text()?),
            _ => TableOption::Union(self.in_parens(|p| {
                if p.at(Tok::RParen) { Ok(Vec::new()) } else { p.list(Self::object_name) }
            })?),
        }))
    }

    /// A number of bytes, perhaps `4M`.
    fn size(&mut self) -> Res<u64> {
        if self.tok.kind == Tok::Word {
            let text = self.text(self.tok);
            let (digits, unit) = text.split_at(text.len() - 1);
            let shift = match unit[0].to_ascii_uppercase() {
                b'K' => 10,
                b'M' => 20,
                b'G' => 30,
                _ => return Err(self.error()),
            };
            let n = std::str::from_utf8(digits).ok().and_then(|d| d.parse::<u64>().ok());
            let n = n.and_then(|n| n.checked_mul(1 << shift)).ok_or_else(|| self.error())?;
            self.advance();
            return Ok(n);
        }
        self.number()
    }

    // Partitions.

    fn partitioning(&mut self) -> Res<Partitioning> {
        self.expect_kws(&[Kw::PARTITION, Kw::BY])?;
        let by = self.partition_by(false)?;
        let count = if self.eat_kw(Kw::PARTITIONS) { Some(self.number()?) } else { None };
        let mut sub = None;
        if self.eat_kws(&[Kw::SUBPARTITION, Kw::BY])? {
            let by = self.partition_by(true)?;
            sub = Some((by, if self.eat_kw(Kw::SUBPARTITIONS) { Some(self.number()?) } else { None }));
        }
        let partitions = if self.at(Tok::LParen) { self.partition_defs()? } else { Vec::new() };
        Ok(Partitioning { by, count, sub, partitions })
    }

    fn partition_by(&mut self, sub: bool) -> Res<PartitionBy> {
        let linear = self.eat_kw(Kw::LINEAR);
        let kinds: &[Kw] = if linear || sub { &[Kw::HASH, Kw::KEY] } else { &[Kw::HASH, Kw::KEY, Kw::RANGE, Kw::LIST] };
        Ok(match self.expect_any(kinds)? {
            Kw::HASH => PartitionBy::Hash { linear, expr: self.in_parens(Self::bit_expr)? },
            Kw::KEY => {
                let mut algorithm = None;
                if self.eat_kw(Kw::ALGORITHM) {
                    self.eat_eq();
                    let start = self.tok.start;
                    algorithm = Some(self.number32()?);
                    if !matches!(algorithm, Some(1 | 2)) {
                        return Err(self.error_at(start));
                    }
                }
                let columns = self.in_parens(|p| {
                    if p.at(Tok::RParen) && !sub { Ok(Vec::new()) } else { p.list(Self::ident) }
                })?;
                PartitionBy::Key { linear, algorithm, columns }
            }
            kind => {
                if self.eat_kw(Kw::COLUMNS) {
                    let columns = self.idents()?;
                    if kind == Kw::RANGE { PartitionBy::RangeColumns(columns) } else { PartitionBy::ListColumns(columns) }
                } else {
                    let expr = self.in_parens(Self::bit_expr)?;
                    if kind == Kw::RANGE { PartitionBy::Range(expr) } else { PartitionBy::List(expr) }
                }
            }
        })
    }

    fn partition_defs(&mut self) -> Res<Vec<PartitionDef>> {
        self.in_parens(|p| p.list(Self::partition_def))
    }

    fn partition_def(&mut self) -> Res<PartitionDef> {
        self.expect_kw(Kw::PARTITION)?;
        let name = self.ident()?;
        let mut values = None;
        if self.eat_kw(Kw::VALUES) {
            if self.eat_kws(&[Kw::LESS, Kw::THAN])? {
                values = Some(PartitionValues::LessThan(if self.eat_kw(Kw::MAXVALUE) {
                    vec![PartitionBound::MaxValue]
                } else {
                    self.in_parens(|p| p.list(Self::partition_bound))?
                }));
            } else {
                self.expect_kw(Kw::IN)?;
                values = Some(PartitionValues::In(self.in_parens(|p| p.list(Self::partition_row))?));
            }
        }
        let options = self.partition_options()?;
        let mut subpartitions = Vec::new();
        if self.at(Tok::LParen) {
            subpartitions = self.in_parens(|p| {
                p.list(|p| {
                    p.expect_kw(Kw::SUBPARTITION)?;
                    let name = p.ident_or_text()?;
                    Ok((name, p.partition_options()?))
                })
            })?;
        }
        Ok(PartitionDef { name, values, options, subpartitions })
    }

    fn partition_bound(&mut self) -> Res<PartitionBound> {
        if self.eat_kw(Kw::MAXVALUE) {
            return Ok(PartitionBound::MaxValue);
        }
        self.bit_expr().map(PartitionBound::Value)
    }

    /// `1`, or for several columns `(1, 2)`.
    fn partition_row(&mut self) -> Res<Vec<Expr>> {
        let value = self.bit_expr()?;
        Ok(match value.kind {
            ExprKind::Row(values) => values,
            kind => vec![Expr { kind, span: value.span }],
        })
    }

    fn partition_options(&mut self) -> Res<Vec<PartitionOption>> {
        let mut options = Vec::new();
        loop {
            self.eat_kws(&[Kw::STORAGE])?;
            let Some(option) = self.table_option()? else { return Ok(options) };
            options.push(match option {
                TableOption::Engine(name) => PartitionOption::Engine(name),
                TableOption::Comment(text) => PartitionOption::Comment(text),
                TableOption::DataDirectory(path) => PartitionOption::DataDirectory(path),
                TableOption::IndexDirectory(path) => PartitionOption::IndexDirectory(path),
                TableOption::MaxRows(n) => PartitionOption::MaxRows(n),
                TableOption::MinRows(n) => PartitionOption::MinRows(n),
                TableOption::Tablespace(name) => PartitionOption::Tablespace(name),
                _ => return Err(self.error()),
            });
        }
    }

    // ALTER TABLE.

    pub fn alter_table(&mut self) -> Res<StatementKind> {
        let name = self.object_name()?;
        let mut alter = AlterTable { name, actions: Vec::new(), algorithm: None, lock: None, validation: None };
        if !matches!(self.tok.kind, Tok::End | Tok::Semicolon) {
            loop {
                if !self.alter_modifier(&mut alter)? {
                    self.alter_action(&mut alter.actions)?;
                }
                if !self.eat(Tok::Comma) {
                    break;
                }
            }
            // Partitions are changed last, and without a comma before.
            if self.at_kw(Kw::PARTITION) {
                alter.actions.push(AlterAction::PartitionBy(self.partitioning()?));
            } else if self.at_kw(Kw::REMOVE) {
                self.alter_action(&mut alter.actions)?;
            }
        }
        Ok(StatementKind::AlterTable(Box::new(alter)))
    }

    /// `ALGORITHM = …`, `LOCK = …`, `WITH VALIDATION`
    fn alter_modifier(&mut self, alter: &mut AlterTable) -> Res<bool> {
        if self.at_kw(Kw::ALGORITHM) {
            alter.algorithm = self.alter_algorithm()?;
        } else if self.at_kw(Kw::LOCK) {
            alter.lock = self.alter_lock()?;
        } else if let Some(kw) = self.eat_any(&[Kw::WITH, Kw::WITHOUT]) {
            self.expect_kw(Kw::VALIDATION)?;
            alter.validation = Some(kw == Kw::WITH);
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    pub fn alter_algorithm(&mut self) -> Res<Option<AlterAlgorithm>> {
        if !self.eat_kw(Kw::ALGORITHM) {
            return Ok(None);
        }
        self.eat_eq();
        if self.eat_kw(Kw::DEFAULT) {
            return Ok(Some(AlterAlgorithm::Default));
        }
        let name = self.ident()?;
        Ok(Some(match name.name.to_ascii_uppercase().as_str() {
            "INSTANT" => AlterAlgorithm::Instant,
            "INPLACE" => AlterAlgorithm::InPlace,
            "COPY" => AlterAlgorithm::Copy,
            _ => return Err(ParseError::new(1800, "HY000", format!("Unknown ALGORITHM '{}'", name.name))),
        }))
    }

    pub fn alter_lock(&mut self) -> Res<Option<AlterLock>> {
        if !self.eat_kw(Kw::LOCK) {
            return Ok(None);
        }
        self.eat_eq();
        if self.eat_kw(Kw::DEFAULT) {
            return Ok(Some(AlterLock::Default));
        }
        let name = self.ident()?;
        Ok(Some(match name.name.to_ascii_uppercase().as_str() {
            "NONE" => AlterLock::None,
            "SHARED" => AlterLock::Shared,
            "EXCLUSIVE" => AlterLock::Exclusive,
            _ => return Err(ParseError::new(1801, "HY000", format!("Unknown LOCK type '{}'", name.name))),
        }))
    }

    fn position(&mut self) -> Res<Option<ColumnPosition>> {
        if self.eat_kw(Kw::FIRST) {
            return Ok(Some(ColumnPosition::First));
        }
        if self.eat_kw(Kw::AFTER) { Ok(Some(ColumnPosition::After(self.ident()?))) } else { Ok(None) }
    }

    /// `ALL`, as no names, or the partitions' names.
    fn all_or_names(&mut self) -> Res<Vec<Ident>> {
        if self.eat_kw(Kw::ALL) { Ok(Vec::new()) } else { self.list(Self::ident) }
    }

    #[inline(never)]
    fn alter_action(&mut self, actions: &mut Vec<AlterAction>) -> Res<()> {
        let Tok::Kw(kw) = self.tok.kind else { return Err(self.error()) };
        let action = match kw {
            Kw::ADD => {
                self.advance();
                return self.add_action(actions);
            }
            Kw::DROP => {
                self.advance();
                self.drop_action()?
            }
            Kw::ALTER => {
                self.advance();
                self.alter_part()?
            }
            Kw::CHANGE | Kw::MODIFY => {
                self.advance();
                self.eat_kw(Kw::COLUMN);
                let old = self.ident()?;
                let column = Box::new(if kw == Kw::CHANGE { self.column_def()? } else { self.column_rest(old.clone())? });
                AlterAction::ChangeColumn { old, column, position: self.position()? }
            }
            Kw::RENAME => {
                self.advance();
                if self.eat_kw(Kw::COLUMN) {
                    let old = self.ident()?;
                    self.expect_kw(Kw::TO)?;
                    AlterAction::RenameColumn { old, new: self.ident()? }
                } else if self.eat_any(&[Kw::INDEX, Kw::KEY]).is_some() {
                    let old = self.ident()?;
                    self.expect_kw(Kw::TO)?;
                    AlterAction::RenameIndex { old, new: self.ident()? }
                } else {
                    let _ = self.eat_any(&[Kw::TO, Kw::AS]).is_some() || self.eat(Tok::Eq);
                    AlterAction::Rename(self.object_name()?)
                }
            }
            Kw::CONVERT => {
                self.advance();
                self.expect_kw(Kw::TO)?;
                if !self.eat_charset()? {
                    return Err(self.error());
                }
                let charset = self.or_default(Self::charset_name)?;
                let collate = if self.eat_kw(Kw::COLLATE) { self.or_default(Self::charset_name)? } else { None };
                AlterAction::ConvertCharset { charset, collate }
            }
            Kw::ORDER => {
                self.advance();
                self.expect_kw(Kw::BY)?;
                AlterAction::OrderBy(self.list(|p| {
                    let column = p.column_name()?;
                    Ok((column, p.eat_any(&[Kw::ASC, Kw::DESC]) == Some(Kw::DESC)))
                })?)
            }
            Kw::ENABLE | Kw::DISABLE => {
                self.advance();
                self.expect_kw(Kw::KEYS)?;
                if kw == Kw::ENABLE { AlterAction::EnableKeys } else { AlterAction::DisableKeys }
            }
            Kw::FORCE => {
                self.advance();
                AlterAction::Force
            }
            Kw::SECONDARY_LOAD => {
                self.advance();
                AlterAction::SecondaryLoad
            }
            Kw::SECONDARY_UNLOAD => {
                self.advance();
                AlterAction::SecondaryUnload
            }
            Kw::PARTITION => AlterAction::PartitionBy(self.partitioning()?),
            Kw::REMOVE => {
                self.advance();
                self.expect_kw(Kw::PARTITIONING)?;
                AlterAction::RemovePartitioning
            }
            Kw::COALESCE => {
                self.advance();
                self.expect_kw(Kw::PARTITION)?;
                self.eat_kw(Kw::NO_WRITE_TO_BINLOG);
                AlterAction::CoalescePartitions(self.number()?)
            }
            Kw::REORGANIZE => {
                self.advance();
                self.expect_kw(Kw::PARTITION)?;
                self.eat_kw(Kw::NO_WRITE_TO_BINLOG);
                if !self.at_ident() {
                    AlterAction::ReorganizePartitions { names: Vec::new(), into: Vec::new() }
                } else {
                    let names = self.list(Self::ident)?;
                    self.expect_kw(Kw::INTO)?;
                    AlterAction::ReorganizePartitions { names, into: self.partition_defs()? }
                }
            }
            Kw::EXCHANGE => {
                self.advance();
                self.expect_kw(Kw::PARTITION)?;
                let name = self.ident()?;
                self.expect_kws(&[Kw::WITH, Kw::TABLE])?;
                let table = self.object_name()?;
                let validation = self.eat_any(&[Kw::WITH, Kw::WITHOUT]);
                if validation.is_some() {
                    self.expect_kw(Kw::VALIDATION)?;
                }
                AlterAction::ExchangePartition { name, table, validation: validation.map(|kw| kw == Kw::WITH) }
            }
            Kw::TRUNCATE | Kw::DISCARD | Kw::IMPORT | Kw::ANALYZE | Kw::CHECK | Kw::OPTIMIZE | Kw::REBUILD
            | Kw::REPAIR => {
                self.advance();
                self.partition_task(kw)?
            }
            _ => {
                let mut options = Vec::new();
                while let Some(option) = self.table_option()? {
                    options.push(option);
                }
                if options.is_empty() {
                    return Err(self.error());
                }
                AlterAction::Options(options)
            }
        };
        actions.push(action);
        Ok(())
    }

    fn partition_task(&mut self, kw: Kw) -> Res<AlterAction> {
        let import = matches!(kw, Kw::DISCARD | Kw::IMPORT);
        if import && self.eat_kw(Kw::TABLESPACE) {
            return Ok(if kw == Kw::DISCARD { AlterAction::DiscardTablespace } else { AlterAction::ImportTablespace });
        }
        self.expect_kw(Kw::PARTITION)?;
        if matches!(kw, Kw::ANALYZE | Kw::OPTIMIZE | Kw::REBUILD | Kw::REPAIR) {
            let _ = self.eat_any(&[Kw::NO_WRITE_TO_BINLOG, Kw::LOCAL]);
        }
        let names = self.all_or_names()?;
        if import {
            self.expect_kw(Kw::TABLESPACE)?;
        }
        let what = match kw {
            Kw::TRUNCATE => PartitionTask::Truncate,
            Kw::DISCARD => PartitionTask::Discard,
            Kw::IMPORT => PartitionTask::Import,
            Kw::ANALYZE => PartitionTask::Analyze,
            Kw::CHECK => {
                self.check_options()?;
                PartitionTask::Check
            }
            Kw::OPTIMIZE => PartitionTask::Optimize,
            Kw::REBUILD => PartitionTask::Rebuild,
            _ => {
                while self.eat_any(&[Kw::QUICK, Kw::EXTENDED, Kw::USE_FRM]).is_some() {}
                PartitionTask::Repair
            }
        };
        Ok(AlterAction::Partitions { what, names })
    }

    /// After ADD.
    fn add_action(&mut self, actions: &mut Vec<AlterAction>) -> Res<()> {
        if self.eat_kw(Kw::PARTITION) {
            self.eat_kw(Kw::NO_WRITE_TO_BINLOG);
            actions.push(if self.eat_kw(Kw::PARTITIONS) {
                AlterAction::AddPartitionCount(self.number()?)
            } else {
                AlterAction::AddPartitions(self.partition_defs()?)
            });
            return Ok(());
        }
        if let Some(element) = self.constraint()? {
            actions.push(add_element(element));
            return Ok(());
        }
        self.eat_kw(Kw::COLUMN);
        if self.at(Tok::LParen) {
            let elements = self.in_parens(|p| p.list(Self::table_element))?;
            actions.extend(elements.into_iter().map(add_element));
            return Ok(());
        }
        let column = Box::new(self.column_def()?);
        actions.push(AlterAction::AddColumn { column, position: self.position()? });
        Ok(())
    }

    /// After DROP.
    fn drop_action(&mut self) -> Res<AlterAction> {
        Ok(match self.tok.kind {
            Tok::Kw(Kw::PRIMARY) => {
                self.advance();
                self.expect_kw(Kw::KEY)?;
                AlterAction::DropPrimaryKey
            }
            Tok::Kw(Kw::INDEX | Kw::KEY) => {
                self.advance();
                // `DROP INDEX PRIMARY` isn't one: the name must be quoted.
                AlterAction::DropIndex(self.ident()?)
            }
            Tok::Kw(Kw::FOREIGN) => {
                self.advance();
                self.expect_kw(Kw::KEY)?;
                AlterAction::DropForeignKey(self.ident()?)
            }
            Tok::Kw(Kw::CHECK) => {
                self.advance();
                AlterAction::DropCheck(self.ident()?)
            }
            Tok::Kw(Kw::CONSTRAINT) => {
                self.advance();
                AlterAction::DropConstraint(self.ident()?)
            }
            Tok::Kw(Kw::PARTITION) => {
                self.advance();
                AlterAction::DropPartitions(self.list(Self::ident)?)
            }
            _ => {
                self.eat_kw(Kw::COLUMN);
                let name = self.ident()?;
                let _ = self.eat_any(&[Kw::RESTRICT, Kw::CASCADE]);
                AlterAction::DropColumn(name)
            }
        })
    }

    /// After ALTER within ALTER TABLE.
    fn alter_part(&mut self) -> Res<AlterAction> {
        let visible = |p: &mut Self| p.expect_any(&[Kw::VISIBLE, Kw::INVISIBLE]).map(|kw| kw == Kw::VISIBLE);
        if self.eat_kw(Kw::INDEX) {
            let name = self.ident()?;
            return Ok(AlterAction::AlterIndex { name, visible: visible(self)? });
        }
        if self.eat_any(&[Kw::CHECK, Kw::CONSTRAINT]).is_some() {
            let name = self.ident()?;
            let enforced = !self.eat_kw(Kw::NOT);
            self.expect_kw(Kw::ENFORCED)?;
            return Ok(AlterAction::AlterCheck { name, enforced });
        }
        self.eat_kw(Kw::COLUMN);
        let column = self.ident()?;
        if self.eat_kws(&[Kw::DROP, Kw::DEFAULT])? {
            return Ok(AlterAction::DropDefault(column));
        }
        self.expect_kw(Kw::SET)?;
        if self.at_any(&[Kw::VISIBLE, Kw::INVISIBLE]) {
            return Ok(AlterAction::SetVisible { column, visible: visible(self)? });
        }
        self.expect_kw(Kw::DEFAULT)?;
        let default = if self.at(Tok::LParen) {
            ColumnDefault::Expr(self.in_parens(Self::expr)?)
        } else {
            ColumnDefault::Value(self.signed_literal()?)
        };
        Ok(AlterAction::SetDefault { column, default })
    }
}

fn add_element(element: TableElement) -> AlterAction {
    match element {
        TableElement::Column(column) => AlterAction::AddColumn { column, position: None },
        TableElement::Index(index) => AlterAction::AddIndex(index),
        TableElement::ForeignKey(key) => AlterAction::AddForeignKey(key),
        TableElement::Check(check) => AlterAction::AddCheck(check),
    }
}
