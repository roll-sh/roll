//! information_schema, and what applications read of `mysql` and `performance_schema`: tables whose
//! rows are made from the catalog and the session when a statement names them.

mod wanted;

use crate::access::named::canonical;
use crate::access::rights::Rights;
use crate::catalog::{DefaultValue, Index, IndexKind, Relation, Schema, Table, keys};
use crate::ddl;
use crate::error::from_store;
use crate::names::{Mode, Name};
use crate::processes::Process;
use crate::session::Session;
use crate::show;
use kv_store::{KeyRange, Span};
use mysql_parser::ast::{self, StatementKind};
use wanted::Wanted;
use mysql_types::{Charset, Collation, Env, Error, Kind, Result, Row, Type, Value, cast};
use std::sync::{Arc, LazyLock};

/// information_schema's tables.
static TABLES: LazyLock<Vec<Table>> = LazyLock::new(|| definitions(include_bytes!("tables.sql")));

/// The other schemas'.
static SYSTEM: LazyLock<Vec<Table>> = LazyLock::new(|| definitions(include_bytes!("system.sql")));

fn definitions(sql: &[u8]) -> Vec<Table> {
    let mode = mysql_parser::Mode::default();
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        let parsed = mysql_parser::parse(&sql[at..], &mode).expect("the file is ours");
        let StatementKind::CreateTable(c) = &parsed.statement.kind else { unreachable!("only tables") };
        let mut env = Env::default();
        let collation = Collation::by_name("utf8mb3_general_ci").expect("a collation there is");
        let schema = c.name.schema.as_ref().map_or("information_schema", |s| &s.name);
        let mut t = ddl::create_table(schema, c, &mut ddl::Context { env: &mut env, collation, now_ms: 0 }).expect("the file is ours");
        // The texts of these have defaults that a client is told of.
        let told = schema == "mysql" || t.name.ends_with("_PRIVILEGES");
        for c in t.columns.iter_mut().filter(|c| told && !c.nullable && c.default.is_none()) {
            let text = match c.ty.kind.as_str() {
                "char" | "varchar" | "set" => "",
                "enum" if c.ty.members.first().is_some_and(|m| m == b"N") => "N",
                _ => continue,
            };
            c.default = Some(DefaultValue::Text { text: text.into(), literal: false });
        }
        out.push(t);
        match parsed.next {
            Some(next) => at += next,
            None => return out,
        }
    }
}

/// A schema of the server's own, whose tables are made here.
pub fn is_system(schema: &str) -> bool {
    ["information_schema", "mysql", "performance_schema"].contains(&canonical(schema))
}

/// Those that are among the databases a client is shown. `mysql` isn't: a dump of all databases would
/// have the accounts, and what it is loaded into would lose its own.
pub const LISTED: [&str; 2] = ["information_schema", "performance_schema"];

/// The tables of a schema of the server's own and their kind, by name; none of any other.
pub fn tables_of(schema: &str) -> Vec<(String, &'static str)> {
    let kind = |t: &Table| if t.schema == "information_schema" { "SYSTEM VIEW" } else { "BASE TABLE" };
    let mut all: Vec<_> = TABLES.iter().chain(SYSTEM.iter()).filter(|t| t.schema.eq_ignore_ascii_case(schema)).map(|t| (t.name.clone(), kind(t))).collect();
    all.sort();
    all
}

/// Whether there is such a table of the server's own.
pub fn exists(name: &Name) -> bool {
    TABLES.iter().chain(SYSTEM.iter()).any(|t| t.schema.eq_ignore_ascii_case(&name.schema) && t.name.eq_ignore_ascii_case(&name.name))
}

/// As much as pages of 16 KB hold, and one when there is nothing: tools take an index of 0 bytes for
/// one that is missing.
fn pages(bytes: u64) -> u64 {
    bytes.div_ceil(16 << 10).max(1) * (16 << 10)
}

/// What a row is made of before its columns' types are known.
fn s(v: impl AsRef<str>) -> Value {
    Value::str(v.as_ref())
}

fn n(v: u64) -> Value {
    Value::UInt(v)
}

fn opt(v: Option<Value>) -> Value {
    v.unwrap_or(Value::Null)
}

fn yes(b: bool) -> Value {
    s(if b { "YES" } else { "NO" })
}

/// 1970 for what has no time: `ms` in the session's zone.
fn time(ms: i64) -> Value {
    Value::Timestamp(ms / 1000 * 1_000_000)
}

pub(crate) const OLD_PROCESSLIST: &str = "'INFORMATION_SCHEMA.PROCESSLIST' is deprecated and will be removed in a future release. Please use performance_schema.processlist instead";

/// Id, user, host, database, command, time, state and statement (at most `chars` of it).
pub(crate) fn process_row(p: &Process, chars: usize) -> Row {
    let info = p.info.as_ref().map(|i| s(i.chars().take(chars).collect::<String>()));
    vec![n(p.id as u64), s(&p.user), s(&p.host), opt(p.database.as_ref().map(s)), s(p.command), n(p.seconds), s(p.state), opt(info)]
}

pub(crate) fn process_rows(all: &[Process], chars: usize) -> Vec<Row> {
    all.iter().map(|p| process_row(p, chars)).collect()
}

fn definition(name: &Name) -> Result<&'static Table> {
    let own = name.schema.eq_ignore_ascii_case("information_schema");
    let all = if own { &TABLES } else { &SYSTEM };
    all.iter().find(|t| t.schema.eq_ignore_ascii_case(&name.schema) && t.name.eq_ignore_ascii_case(&name.name)).ok_or_else(|| {
        match own {
            true => Error::new(1109, format!("Unknown table '{}' in information_schema", name.name.to_uppercase())),
            false => Error::unsupported(format!("the table {}.{}", name.schema, name.name)),
        }
    })
}

/// A system table without its rows.
pub fn shape(name: &Name) -> Result<Relation> {
    Ok(Relation::Made(Arc::new(definition(name)?.clone()), Arc::new(Vec::new())))
}

impl Session {
    /// A system table with its rows. 1109 for a name information_schema hasn't got.
    pub(crate) async fn information(&mut self, name: &Name, asks: Option<(&ast::Query, &[(Value, Type)])>) -> Result<Relation> {
        let own = name.schema.eq_ignore_ascii_case("information_schema");
        let t = definition(name)?;
        let wanted = match asks.filter(|_| own) {
            Some((q, params)) => Wanted::of(q, &t.name, self.database(), params, |c| t.columns.iter().any(|x| x.name == c)),
            None => Wanted::default(),
        };
        let mut made = match crate::access::table(&self.accounts, &self.rights, t) {
            Some(rows) => rows,
            None if own => self.rows_of(&t.name, &wanted).await?,
            None => self.system_rows(t),
        };
        let place = |n: &str| t.columns.iter().position(|c| c.name == n);
        let (schema, table) = (place("TABLE_SCHEMA"), place("TABLE_NAME"));
        let text = |r: &Row, at: Option<usize>| match at.map(|at| &r[at]) {
            Some(Value::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
            _ => String::new(),
        };
        made.retain(|r| wanted.has(&text(r, schema), &text(r, table)));
        let types = t.columns.iter().map(|c| c.ty.to_type()).collect::<Result<Vec<_>>>()?;
        let mut env = self.env();
        let mut rows = Vec::with_capacity(made.len());
        for r in made {
            debug_assert_eq!(r.len(), types.len(), "{}", t.name);
            let row = r.into_iter().zip(&types).zip(&t.columns).map(|((v, ty), c)| {
                let from = match &v {
                    Value::Bytes(b) => Type::varchar(b.len() as u32, Collation::DEFAULT),
                    Value::Timestamp(_) => Type::new(Kind::Timestamp),
                    Value::Int(_) => Type::int(Kind::BigInt, false),
                    _ => Type::int(Kind::BigInt, true),
                };
                cast::store(&v, &from, ty, &c.name, &mut env)
            }).collect::<Result<Row>>()?;
            rows.push(row);
        }
        Ok(Relation::Made(Arc::new(t.clone()), Arc::new(rows)))
    }

    /// The rows of `mysql`'s and `performance_schema`'s tables. Most are empty: nothing is
    /// instrumented.
    fn system_rows(&self, t: &Table) -> Vec<Row> {
        let pairs = |list: Vec<(&'static str, String)>| list.into_iter().map(|(name, v)| vec![s(name), s(v)]).collect();
        let login = self.login();
        match (t.schema.as_str(), t.name.as_str()) {
            ("performance_schema", "session_variables") => pairs(self.variables(false)),
            ("performance_schema", "global_variables") => pairs(self.variables(true)),
            ("performance_schema", "session_status") => self.status_values(false).iter().map(|(name, v)| vec![s(name), s(v)]).collect(),
            ("performance_schema", "global_status") => self.status_values(true).iter().map(|(name, v)| vec![s(name), s(v)]).collect(),
            ("performance_schema", name @ ("session_connect_attrs" | "session_account_connect_attrs")) => {
                let mut all = self.processes();
                if name == "session_account_connect_attrs" {
                    all.retain(|p| p.user == login.user);
                }
                all.iter().flat_map(|p| p.attributes.iter().enumerate().map(|(at, (name, v))| vec![n(p.id as u64), s(name), s(v), n(at as u64)])).collect()
            }
            ("performance_schema", "processlist") => {
                let mut rows = process_rows(&self.processes(), usize::MAX);
                rows.iter_mut().for_each(|r| r.push(s("PRIMARY")));
                rows
            }
            ("performance_schema", "threads") => self.processes().iter().map(|p| {
                // A connection is its own thread here, by the same number.
                let mut row = vec![n(p.id as u64), s("thread/sql/one_connection"), s("FOREGROUND")];
                row.extend(process_row(p, usize::MAX));
                let connection = if p.id == login.connection_id && login.tls.is_some() { s("SSL/TLS") } else { Value::Null };
                row.extend([Value::Null, Value::Null, s("YES"), s("YES"), connection, Value::Null, s("USR_default"), s("PRIMARY"), n(0), n(0), n(0), n(0), s("NO")]);
                row
            }).collect(),
            ("performance_schema", "metadata_locks") => {
                let row = |kind: &str, schema: Value, name: Value, lock: &str, duration: &str, granted: bool, owner: u32| {
                    let status = if granted { "GRANTED" } else { "PENDING" };
                    vec![s(kind), schema, name, Value::Null, Value::Null, s(lock), s(duration), s(status), Value::Null, n(owner as u64), Value::Null]
                };
                let tables = self.engine.names.all().into_iter().map(|(name, owner, mode, granted)| {
                    let lock = match mode {
                        Mode::Use => "SHARED_READ",
                        Mode::Read => "SHARED_READ_ONLY",
                        Mode::Write => "SHARED_WRITE",
                        Mode::Alone => "EXCLUSIVE",
                    };
                    let (kind, schema, table) = match (name.schema.is_empty(), name.name.is_empty()) {
                        (true, _) => ("GLOBAL", Value::Null, Value::Null),
                        (false, true) => ("SCHEMA", s(&name.schema), Value::Null),
                        (false, false) => ("TABLE", s(&name.schema), s(&name.name)),
                    };
                    row(kind, schema, table, lock, "TRANSACTION", granted, owner)
                });
                let users = self.engine.user_locks.all().into_iter()
                    .map(|(name, owner, _, granted)| row("USER LEVEL LOCK", Value::Null, s(&name.name), "EXCLUSIVE", "EXPLICIT", granted, owner));
                let mut rows: Vec<Row> = tables.chain(users).collect();
                // Where the lock is in memory, there: here just a number of its own.
                rows.iter_mut().zip(1..).for_each(|(r, at)| r[4] = n(at));
                rows
            }
            _ => vec![],
        }
    }

    /// The relations of every schema that the session may know of, with the schemas.
    async fn everything(&self, wanted: &Wanted) -> Result<Vec<(Schema, Vec<Relation>)>> {
        let mut out = Vec::new();
        for schema in self.engine.catalog.schemas().await? {
            if !self.rights.enters(&schema.name) || !wanted.has_schema(&schema.name) {
                continue;
            }
            let mut relations = self.engine.catalog.relations(&schema.name).await?;
            relations.retain(|r| wanted.has(&schema.name, r.name()) && self.rights.sees_table(&Name { schema: schema.name.clone(), name: r.name().into() }));
            for r in &mut relations {
                if let Relation::Table(t) = r && t.partitioning.is_some() {
                    *t = Arc::new(t.as_written().into_owned());
                }
            }
            out.push((schema, relations));
        }
        Ok(out)
    }

    async fn rows_of(&mut self, table: &str, wanted: &Wanted) -> Result<Vec<Row>> {
        let mut out = Vec::new();
        match table {
            "SCHEMATA" => {
                out.push(vec![s("def"), s("information_schema"), s("utf8mb3"), s("utf8mb3_general_ci"), Value::Null, s("NO")]);
                out.push(vec![s("def"), s("performance_schema"), s("utf8mb4"), s("utf8mb4_0900_ai_ci"), Value::Null, s("NO")]);
                for schema in self.engine.catalog.schemas().await?.into_iter().filter(|s| self.rights.sees_schema(&s.name)) {
                    let c = Collation::by_id(schema.collation).unwrap_or(Collation::DEFAULT);
                    out.push(vec![s("def"), s(&schema.name), s(c.charset().name()), s(c.name()), Value::Null, s("NO")]);
                }
            }
            "TABLES" => {
                for t in TABLES.iter() {
                    let mut row = vec![s("def"), s("information_schema"), s(&t.name), s("SYSTEM VIEW"), Value::Null, n(10), Value::Null, n(0), n(0), n(0), n(0), n(0), n(0)];
                    row.extend([Value::Null, time(0), Value::Null, Value::Null, Value::Null, Value::Null, s(""), s("")]);
                    out.push(row);
                }
                for (schema, relations) in self.everything(wanted).await? {
                    for r in &relations {
                        out.push(match r {
                            Relation::Table(t) => self.table_row(t).await?,
                            _ => {
                                let mut row = vec![s("def"), s(&schema.name), s(r.name()), s("VIEW")];
                                row.resize(20, Value::Null);
                                row[14] = time(0);
                                row.push(s("VIEW"));
                                row
                            }
                        });
                    }
                }
            }
            "COLUMNS" => {
                let rights = self.rights.clone();
                for t in TABLES.iter().filter(|t| wanted.has(&t.schema, &t.name)) {
                    columns(t, &rights, &mut out)?;
                }
                let mut views = Vec::new();
                for (_, relations) in self.everything(wanted).await? {
                    for r in relations {
                        match r {
                            Relation::Table(t) => columns(&t, &rights, &mut out)?,
                            Relation::View(v) => views.push(v),
                            Relation::Made(..) => {}
                        }
                    }
                }
                for t in self.all_view_tables(views).await? {
                    columns(&t, &rights, &mut out)?;
                }
            }
            "STATISTICS" => self.each_index(wanted, &mut out, |t, i, out| {
                for (at, p) in i.parts.iter().enumerate() {
                    let c = t.column_by_id(p.column);
                    out.push(vec![
                        s("def"), s(&t.schema), s(&t.name), n(!i.is_unique() as u64), s(&t.schema), s(&i.name), n(at as u64 + 1),
                        opt(c.filter(|c| !c.is_part()).map(|c| s(&c.name))), opt((i.kind != IndexKind::FullText).then(|| s(if p.desc { "D" } else { "A" }))), n(t.distinct(i.id, at + 1).unwrap_or(0.0) as u64),
                        opt(p.prefix.map(|p| n(p as u64))), Value::Null, s(if c.is_some_and(|c| c.nullable) { "YES" } else { "" }),
                        s(if i.kind == IndexKind::FullText { "FULLTEXT" } else { "BTREE" }), s(""), s(&i.comment), yes(!i.invisible), opt(c.and_then(|c| c.part()).map(s)),
                    ]);
                }
            }).await?,
            "KEY_COLUMN_USAGE" => {
                let rights = self.rights.clone();
                let shown = |t: &Table, c: Option<&crate::catalog::Column>| {
                    c.is_some_and(|c| !rights.column_shown(&Name { schema: t.schema.clone(), name: t.name.clone() }, &c.name).is_empty())
                };
                self.each_index(wanted, &mut out, |t, i, out| {
                    if !i.is_unique() {
                        return;
                    }
                    for (at, p) in i.parts.iter().enumerate().filter(|(_, p)| shown(t, t.column_by_id(p.column))) {
                        let mut row = vec![s("def"), s(&t.schema), s(&i.name), s("def"), s(&t.schema), s(&t.name), opt(t.column_by_id(p.column).map(|c| s(&c.name))), n(at as u64 + 1)];
                        row.resize(12, Value::Null);
                        out.push(row);
                    }
                }).await?;
                self.each_table(&mut out, |t, out| {
                    for f in &t.foreign_keys {
                        for (at, (c, parent)) in f.columns.iter().zip(&f.parent_columns).enumerate().filter(|(_, (c, _))| shown(t, t.column_by_id(**c))) {
                            let place = n(at as u64 + 1);
                            out.push(vec![
                                s("def"), s(&t.schema), s(&f.name), s("def"), s(&t.schema), s(&t.name), opt(t.column_by_id(*c).map(|c| s(&c.name))),
                                place.clone(), place, s(&f.parent_schema), s(&f.parent_table), s(parent),
                            ]);
                        }
                    }
                }).await?;
            }
            "TABLE_CONSTRAINTS" => self.each_table(&mut out, |t, out| {
                let mut one = |name: &str, kind: &str, enforced: bool| {
                    out.push(vec![s("def"), s(&t.schema), s(name), s(&t.schema), s(&t.name), s(kind), yes(enforced)]);
                };
                for i in &t.indexes {
                    match i.kind {
                        IndexKind::Primary => one(&i.name, "PRIMARY KEY", true),
                        IndexKind::Unique => one(&i.name, "UNIQUE", true),
                        _ => {}
                    }
                }
                t.foreign_keys.iter().for_each(|f| one(&f.name, "FOREIGN KEY", true));
                t.checks.iter().for_each(|c| one(&c.name, "CHECK", c.enforced));
            }).await?,
            "REFERENTIAL_CONSTRAINTS" => {
                let all = self.everything(wanted).await?;
                let tables = || all.iter().flat_map(|(_, r)| r).filter_map(|r| match r {
                    Relation::Table(t) => Some(t),
                    _ => None,
                });
                for t in tables() {
                    for f in &t.foreign_keys {
                        let parent = tables().find(|p| p.schema == f.parent_schema && p.name == f.parent_table);
                        let key = parent.and_then(|p| p.indexes.iter().find(|i| {
                            i.is_unique() && i.parts.iter().map(|x| x.column).eq(f.parent_columns.iter().filter_map(|c| p.column(c)).map(|c| c.id))
                        }));
                        out.push(vec![
                            s("def"), s(&t.schema), s(&f.name), s("def"), s(&f.parent_schema), opt(key.map(|k| s(&k.name))), s("NONE"),
                            s(f.on_update.sql()), s(f.on_delete.sql()), s(&t.name), s(&f.parent_table),
                        ]);
                    }
                }
            }
            "CHECK_CONSTRAINTS" => self.each_table(&mut out, |t, out| {
                out.extend(t.checks.iter().map(|c| vec![s("def"), s(&t.schema), s(&c.name), s(&c.expr)]));
            }).await?,
            "VIEWS" => {
                for (_, relations) in self.everything(wanted).await? {
                    for r in &relations {
                        if let Relation::View(v) = r {
                            let shown = self.rights.sees_view(&Name { schema: v.schema.clone(), name: v.name.clone() });
                            out.push(crate::views::row(v, shown)?);
                        }
                    }
                }
            }
            "CHARACTER_SETS" => out.extend(Charset::all().map(|c| vec![s(c.name()), s(Collation::default_of(c).name()), s(show::description(c)), n(c.max_len() as u64)])),
            "COLLATIONS" => out.extend(Collation::all().iter().map(|c| vec![
                s(c.name()), s(c.charset().name()), n(c.id() as u64), s(if c.is_default() { "Yes" } else { "" }), s("Yes"),
                n(c.pads() as u64), s(if c.pads() { "PAD SPACE" } else { "NO PAD" }),
            ])),
            "COLLATION_CHARACTER_SET_APPLICABILITY" => out.extend(Collation::all().iter().map(|c| vec![s(c.name()), s(c.charset().name())])),
            "ENGINES" => out.push(["InnoDB", "DEFAULT", "Supports transactions, row-level locking, and foreign keys", "YES", "NO", "YES"].map(s).to_vec()),
            "INNODB_FT_DEFAULT_STOPWORD" => out.extend(crate::fulltext::STOPWORDS.map(|w| vec![s(w)])),
            "PARTITIONS" => {
                for (_, relations) in self.everything(wanted).await? {
                    for r in &relations {
                        if let Relation::Table(t) = r {
                            if let Some(p) = &t.partitioning {
                                self.partition_rows(t, p, &mut out).await?;
                                continue;
                            }
                            let whole = self.table_row(t).await?;
                            let mut row = vec![s("def"), s(&t.schema), s(&t.name)];
                            row.resize(12, Value::Null);
                            row.extend(whole[7..13].iter().cloned());
                            row.extend([time(t.created_ms), Value::Null, Value::Null, Value::Null, s(""), s(""), Value::Null]);
                            out.push(row);
                        }
                    }
                }
            }
            "PROCESSLIST" => {
                self.warnings.push(mysql_types::error::Level::Warning, 1287, OLD_PROCESSLIST);
                out = process_rows(&self.processes(), usize::MAX);
            }
            "ROUTINES" | "PARAMETERS" | "TRIGGERS" | "EVENTS" => out = self.program_rows(table).await?,
            // Statistics and files are roll's own matter.
            "FILES" | "PLUGINS" | "COLUMN_STATISTICS" => {}
            other => return Err(Error::unsupported(format!("information_schema.{other}"))),
        }
        Ok(out)
    }

    async fn each_table(&self, out: &mut Vec<Row>, f: impl Fn(&Table, &mut Vec<Row>) + Send) -> Result<()> {
        for (_, relations) in self.everything(&Wanted::default()).await? {
            for r in &relations {
                if let Relation::Table(t) = r {
                    f(t, out);
                }
            }
        }
        Ok(())
    }

    async fn each_index(&self, wanted: &Wanted, out: &mut Vec<Row>, f: impl Fn(&Table, &Index, &mut Vec<Row>) + Send) -> Result<()> {
        for (_, relations) in self.everything(wanted).await? {
            for r in &relations {
                if let Relation::Table(t) = r {
                    t.indexes.iter().filter(|i| i.kind != IndexKind::Hidden).for_each(|i| f(t, i, out));
                }
            }
        }
        Ok(())
    }

    /// `information_schema.partitions`' rows of a partitioned table, one for each part of its rows.
    async fn partition_rows(&self, t: &Table, p: &crate::partitions::Partitioning, out: &mut Vec<Row>) -> Result<()> {
        for (at, whole) in p.partitions.iter().enumerate() {
            for (within, part) in whole.parts.iter().enumerate() {
                let sub = p.sub.as_ref();
                let size = |index: &Index| KeyRange::from(Span::prefix(crate::partitions::prefix(t.id, index.id, part.id)));
                let own = self.engine.db.estimate(&size(t.clustered())).await.map_err(from_store)?;
                let mut others = 0;
                for i in &t.indexes[1..] {
                    others += pages(self.engine.db.estimate(&size(i)).await.map_err(from_store)?.bytes);
                }
                let comment = if sub.is_some() { &part.said.comment } else { &whole.said.comment };
                out.push(vec![
                    s("def"), s(&t.schema), s(&t.name), s(&whole.name), opt(sub.map(|_| s(&part.name))), n(at as u64 + 1), opt(sub.map(|_| n(within as u64 + 1))),
                    s(p.by.method()), opt(sub.map(|b| s(b.method()))), opt(p.by.expression().map(s)), opt(sub.and_then(|b| b.expression()).map(s)),
                    opt(whole.description(&p.by).map(s)), n(own.rows), n(own.bytes.checked_div(own.rows).unwrap_or(0)), n(pages(own.bytes)), n(0), n(others), n(0),
                    time(t.created_ms), Value::Null, Value::Null, Value::Null, s(comment), s("default"), Value::Null,
                ]);
            }
        }
        Ok(())
    }

    /// `information_schema.tables`' row, and SHOW TABLE STATUS's.
    pub(crate) async fn table_row(&self, t: &Table) -> Result<Row> {
        let size = |index: &Index| KeyRange::from(Span::prefix(keys::index(t.id, index.id)));
        let own = self.engine.db.estimate(&size(t.clustered())).await.map_err(from_store)?;
        let mut others = 0;
        for i in &t.indexes[1..] {
            others += pages(self.engine.db.estimate(&size(i)).await.map_err(from_store)?.bytes);
        }
        let next = match t.auto_increment() {
            Some(_) => {
                let next = self.engine.db.counter(t.id as u64).await.map_err(from_store)?.next();
                // Before the first row the server says NULL.
                if next > 1 { n(next) } else { Value::Null }
            }
            None => Value::Null,
        };
        let format = t.options.iter().find(|(o, _)| o == "ROW_FORMAT").map_or("Dynamic".into(), |(_, f)| {
            let mut c = f.to_lowercase();
            c[..1].make_ascii_uppercase();
            c
        });
        let options = t.options.iter().map(|(o, v)| format!("{}={v}", o.to_lowercase())).chain(t.partitioning.iter().map(|_| "partitioned".into())).collect::<Vec<_>>().join(" ");
        Ok(vec![
            s("def"), s(&t.schema), s(&t.name), s("BASE TABLE"), s("InnoDB"), n(10), s(format), n(own.rows),
            n(own.bytes.checked_div(own.rows).unwrap_or(0)), n(pages(own.bytes)), n(0), n(others), n(0), next, time(t.created_ms), Value::Null, Value::Null,
            s(Collation::by_id(t.collation).unwrap_or(Collation::DEFAULT).name()), Value::Null, s(options), s(&t.comment),
        ])
    }
}

/// What information_schema says of a type, from DATA_TYPE to COLUMN_TYPE: a column's, a parameter's.
pub fn type_row(ty: &Type) -> [Value; 9] {
    let textual = ty.is_string() && !ty.is_binary() || matches!(ty.kind, Kind::Enum | Kind::Set);
    let sql = ty.sql();
    let data_type = sql.split(['(', ' ']).next().unwrap_or_default().to_string();
    let characters = (ty.is_string() || textual).then(|| match ty.is_blob() && textual {
        // A TEXT is counted in bytes.
        true => (ty.length / ty.charset().max_len()) as u64 * if ty.length == u32::MAX { ty.charset().max_len() as u64 } else { 1 },
        false => ty.length as u64,
    });
    let characters = if ty.is_blob() { Some(ty.length as u64) } else { characters };
    let bytes = characters.map(|n| if ty.is_blob() || !textual { n } else { n * ty.charset().max_len() as u64 });
    let (precision, scale) = match ty.kind {
        Kind::TinyInt => (Some(3), Some(0)),
        Kind::SmallInt => (Some(5), Some(0)),
        Kind::MediumInt => (Some(7), Some(0)),
        Kind::Int => (Some(10), Some(0)),
        Kind::BigInt => (Some(if ty.unsigned { 20 } else { 19 }), Some(0)),
        Kind::Decimal => (Some(ty.length as u64), Some(ty.scale as u64)),
        Kind::Float | Kind::Double => {
            let fixed = ty.scale != mysql_types::types::NOT_FIXED;
            (Some(ty.length as u64), fixed.then_some(ty.scale as u64))
        }
        Kind::Bit => (Some(ty.length as u64), None),
        _ => (None, None),
    };
    let digits = matches!(ty.kind, Kind::Time | Kind::DateTime | Kind::Timestamp).then_some(ty.scale as u64);
    [
        s(data_type), opt(characters.map(n)), opt(bytes.map(n)), opt(precision.map(n)), opt(scale.map(n)), opt(digits.map(n)),
        if textual { s(ty.charset().name()) } else { Value::Null }, if textual { s(ty.collation.name()) } else { Value::Null }, s(sql),
    ]
}

/// `information_schema.columns`' rows of a table.
fn columns(t: &Table, rights: &Rights, out: &mut Vec<Row>) -> Result<()> {
    let name = Name { schema: t.schema.clone(), name: t.name.clone() };
    for (at, c) in t.columns.iter().enumerate().filter(|(_, c)| !c.is_part()) {
        let may = rights.column_shown(&name, &c.name);
        if may.is_empty() {
            continue;
        }
        let ty = c.ty.to_type()?;
        let (key, extra) = show::key_and_extra(t, c);
        let default = match &c.default {
            None | Some(DefaultValue::Null) => Value::Null,
            Some(d) => s(show::default_text(d)),
        };
        let mut row = vec![s("def"), s(&t.schema), s(&t.name), s(&c.name), n(at as u64 + 1), default, yes(c.nullable)];
        row.extend(type_row(&ty));
        row.extend([
            s(key), s(extra), s(may.names().collect::<Vec<_>>().join(",").to_lowercase()), s(&c.comment), s(c.generated.as_ref().map_or("", |g| &g.expr)), Value::Null,
        ]);
        out.push(row);
    }
    Ok(())
}
