//! Stored programs in SHOW and in information_schema.

use crate::access::privilege::Privileges;
use crate::api::{Column, Sink};
use crate::catalog::programs::Kind;
use crate::catalog::{Event, Made, Relation, Routine, Schedule, keys};
use crate::error::from_parser;
use crate::info::{Filling, type_row};
use crate::names::Name;
use crate::session::Session;
use crate::show::string;
use crate::statement::{text_column, time_column};
use mysql_parser::ast::{self, ExprKind, Literal, ShowFilter, StatementKind};
use mysql_parser::print::{self, Style};
use mysql_types::{Error, Kind as TypeKind, Result, Row, Type, Value};
use std::fmt::Write;

fn s(v: impl AsRef<str>) -> Value {
    Value::str(v.as_ref())
}

impl Made {
    /// A name as SHOW CREATE writes it: with the quotes of the `sql_mode` the text was made in.
    fn quoted(&self, name: &str) -> String {
        print::name(name, Style { ansi_quotes: self.sql_mode.split(',').any(|m| m == "ANSI_QUOTES"), ..Style::default() })
    }

    /// ``DEFINER=`user`@`host` ``
    fn by(&self) -> String {
        let (user, host) = self.definer.rsplit_once('@').unwrap_or((&self.definer, "%"));
        format!("DEFINER={}@{}", self.quoted(user), self.quoted(host))
    }
}

/// A type as SHOW CREATE FUNCTION writes what it returns: with its character set.
fn returned(t: &Type) -> String {
    if !t.is_string() && !matches!(t.kind, TypeKind::Enum | TypeKind::Set) || t.is_binary() {
        return t.sql();
    }
    let c = t.collation;
    let collate = if c.is_default() { String::new() } else { format!(" COLLATE {}", c.name()) };
    format!("{} CHARSET {}{collate}", t.sql(), c.charset().name())
}

impl Routine {
    fn create(&self) -> Result<String> {
        let mut out = format!("CREATE {} {} {}({})", self.made.by(), self.kind().sql(), self.made.quoted(&self.name), self.params_text);
        if let Some(t) = &self.returns {
            let _ = write!(out, " RETURNS {}", returned(&t.to_type()?));
        }
        out.push('\n');
        if self.data != "CONTAINS SQL" {
            let _ = writeln!(out, "    {}", self.data);
        }
        if self.deterministic {
            out.push_str("    DETERMINISTIC\n");
        }
        if self.invoker {
            out.push_str("    SQL SECURITY INVOKER\n");
        }
        if !self.comment.is_empty() {
            let _ = writeln!(out, "    COMMENT {}", string(&self.comment));
        }
        out.push_str(&self.body);
        Ok(out)
    }
}

impl Event {
    /// The amount as it is written before its unit: `'1:30'` when it isn't a number.
    fn every(&self) -> Option<(String, &str)> {
        match &self.schedule {
            Schedule::At(_) => None,
            Schedule::Every { value, unit, .. } if unit.contains('_') => Some((string(value), unit)),
            Schedule::Every { value, unit, .. } => Some((value.clone(), unit)),
        }
    }

    fn create(&self) -> String {
        let mut out = format!("CREATE {} EVENT {} ON SCHEDULE ", self.made.by(), self.made.quoted(&self.name));
        match (&self.schedule, self.every()) {
            (Schedule::Every { starts, ends, .. }, Some((value, unit))) => {
                let _ = write!(out, "EVERY {value} {unit}");
                for (word, at) in [("STARTS", starts), ("ENDS", ends)] {
                    if let Some(at) = at {
                        let _ = write!(out, " {word} '{at}'");
                    }
                }
            }
            (Schedule::At(at), _) => {
                let _ = write!(out, "AT '{at}'");
            }
            _ => {}
        }
        let _ = write!(out, " ON COMPLETION {}PRESERVE DISABLE", if self.preserve { "" } else { "NOT " });
        if !self.comment.is_empty() {
            let _ = write!(out, " COMMENT {}", string(&self.comment));
        }
        let _ = write!(out, " DO {}", self.body);
        out
    }
}

/// [`type_row`] of a parameter: a BIT has 0 decimals here, and none as a column.
fn typed(t: &Type) -> [Value; 9] {
    let mut row = type_row(t);
    if t.kind == TypeKind::Bit {
        row[4] = Value::UInt(0);
    }
    row
}

/// `character_set_client`, `collation_connection`, the database's collation.
fn collations(m: &Made) -> [Value; 3] {
    [s(&m.client), s(&m.connection), s(&m.database)]
}

fn collation_columns() -> [Column; 3] {
    [text_column("character_set_client", 32), text_column("collation_connection", 32), text_column("Database Collation", 32)]
}

impl Session {
    pub(crate) async fn show_create_routine(&mut self, kind: Kind, name: &ast::ObjectName, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let n = self.full_name(name)?;
        let missing = || Error::new(1305, format!("{} {} does not exist", kind.sql(), n.name));
        let r = self.engine.catalog.routine(&kind.name(&n.schema, &n.name)).await?.ok_or_else(missing)?;
        if !self.rights.sees_routine(kind == Kind::Function, &n) {
            return Err(missing());
        }
        let title = if kind == Kind::Function { "Function" } else { "Procedure" };
        let mut columns = vec![text_column(title, 64), text_column("sql_mode", 117), text_column(&format!("Create {title}"), 1024)];
        columns[2].flags.set(crate::api::ColumnFlags::NOT_NULL, false);
        columns.extend(collation_columns());
        let text = if self.rights.sees_body(&r.schema, &r.made.definer) { s(r.create()?) } else { Value::Null };
        let mut row = vec![s(&r.name), s(&r.made.sql_mode), text];
        row.extend(collations(&r.made));
        self.table(&columns, vec![row], more, sink).await
    }

    pub(crate) async fn show_create_trigger(&mut self, name: &ast::ObjectName, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let n = self.full_name(name)?;
        for r in self.engine.catalog.relations(&n.schema).await? {
            let Relation::Table(table) = r else { continue };
            let Some(t) = table.triggers.iter().find(|t| crate::catalog::same_name(&t.name, &n.name)) else { continue };
            self.rights.show_trigger(&Name { schema: table.schema.clone(), name: table.name.clone() })?;
            let sql = format!(
                "CREATE {} TRIGGER {} {} {} ON {} FOR EACH ROW {}", t.made.by(), t.made.quoted(&t.name), if t.before { "BEFORE" } else { "AFTER" },
                t.event.sql(), t.made.quoted(&table.name), t.body,
            );
            let mut columns = vec![text_column("Trigger", 192), text_column("sql_mode", 117), text_column("SQL Original Statement", 1024)];
            columns[2].flags.set(crate::api::ColumnFlags::NOT_NULL, false);
            columns.extend(collation_columns());
            columns.push(time_column("Created"));
            let mut row = vec![s(&t.name), s(&t.made.sql_mode), s(sql)];
            row.extend(collations(&t.made));
            // With hundredths of a second, as the server keeps it.
            let at = t.made.created / 10_000 * 10_000;
            row.push(Value::DateTime(mysql_types::value::timestamp_local(at, &self.env().zone)));
            return self.table(&columns, vec![row], more, sink).await;
        }
        Err(Error::new(1360, "Trigger does not exist"))
    }

    pub(crate) async fn show_create_event(&mut self, name: &ast::ObjectName, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let n = self.full_name(name)?;
        let e = self.engine.catalog.event(&Kind::Event.name(&n.schema, &n.name)).await?;
        let e = e.ok_or_else(|| Error::new(1539, format!("Unknown event '{}'", n.name)))?;
        let sql = e.create();
        let wide = (sql.chars().count() as u32).max(20);
        let mut columns = vec![text_column("Event", 64), text_column("sql_mode", 117), text_column("time_zone", e.time_zone.len() as u32), text_column("Create Event", wide)];
        columns.extend(collation_columns());
        let mut row = vec![s(&e.name), s(&e.made.sql_mode), s(&e.time_zone), s(sql)];
        row.extend(collations(&e.made));
        self.table(&columns, vec![row], more, sink).await
    }

    /// SHOW TRIGGERS, SHOW EVENTS, SHOW PROCEDURE STATUS: a query of information_schema with other names
    /// for its columns. LIKE is for the column `like`; WHERE knows them by their other names.
    async fn show_from(&mut self, query: &str, like: &str, filter: Option<&ShowFilter>, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let sql = match filter {
            None => query.to_string(),
            Some(ShowFilter::Like(_)) => format!("{query} AND {like} LIKE ''"),
            Some(ShowFilter::Where(_)) => format!("SELECT * FROM ({query}) AS shown WHERE 1"),
        };
        let parsed = mysql_parser::parse(sql.as_bytes(), &Default::default()).map_err(from_parser)?;
        let StatementKind::Query(mut q) = parsed.statement.kind else { unreachable!("a query") };
        let ast::QueryBody::Select(select) = &mut q.body else { unreachable!("a query of one block") };
        match (filter, select.filter.as_mut()) {
            (Some(ShowFilter::Where(e)), Some(f)) => *f = e.clone(),
            (Some(ShowFilter::Like(p)), Some(ast::Expr { kind: ExprKind::And(all), .. })) => {
                if let Some(ExprKind::Like { pattern, .. }) = all.last_mut().map(|e| &mut e.kind) {
                    pattern.kind = ExprKind::Literal(Literal::String { value: p.clone().into(), charset: None });
                }
            }
            _ => {}
        }
        self.select(&q, &[], more, sink).await
    }

    pub(crate) async fn show_triggers(&mut self, schema: &str, filter: Option<&ShowFilter>, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let query = format!(
            "SELECT TRIGGER_NAME AS `Trigger`, EVENT_MANIPULATION AS Event, EVENT_OBJECT_TABLE AS `Table`, ACTION_STATEMENT AS Statement, ACTION_TIMING AS Timing, \
             CREATED AS Created, SQL_MODE AS sql_mode, DEFINER AS Definer, CHARACTER_SET_CLIENT AS character_set_client, COLLATION_CONNECTION AS collation_connection, \
             DATABASE_COLLATION AS `Database Collation` FROM information_schema.TRIGGERS WHERE EVENT_OBJECT_SCHEMA = {}", string(schema),
        );
        self.show_from(&query, "EVENT_OBJECT_TABLE", filter, more, sink).await
    }

    pub(crate) async fn show_events(&mut self, schema: &str, filter: Option<&ShowFilter>, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let query = format!(
            "SELECT EVENT_SCHEMA AS Db, EVENT_NAME AS Name, DEFINER AS Definer, TIME_ZONE AS `Time zone`, EVENT_TYPE AS Type, EXECUTE_AT AS `Execute at`, \
             INTERVAL_VALUE AS `Interval value`, INTERVAL_FIELD AS `Interval field`, STARTS AS Starts, ENDS AS Ends, STATUS AS Status, ORIGINATOR AS Originator, \
             CHARACTER_SET_CLIENT AS character_set_client, COLLATION_CONNECTION AS collation_connection, DATABASE_COLLATION AS `Database Collation` \
             FROM information_schema.EVENTS WHERE EVENT_SCHEMA = {}", string(schema),
        );
        self.show_from(&query, "EVENT_NAME", filter, more, sink).await
    }

    pub(crate) async fn show_routines(&mut self, kind: Kind, filter: Option<&ShowFilter>, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let query = format!(
            "SELECT ROUTINE_SCHEMA AS Db, ROUTINE_NAME AS Name, ROUTINE_TYPE AS Type, EXTERNAL_LANGUAGE AS Language, DEFINER AS Definer, LAST_ALTERED AS Modified, \
             CREATED AS Created, SECURITY_TYPE AS Security_type, ROUTINE_COMMENT AS Comment, CHARACTER_SET_CLIENT AS character_set_client, \
             COLLATION_CONNECTION AS collation_connection, DATABASE_COLLATION AS `Database Collation` FROM information_schema.ROUTINES WHERE ROUTINE_TYPE = '{}'", kind.sql(),
        );
        self.show_from(&query, "ROUTINE_NAME", filter, more, sink).await
    }

    // -- information_schema

    /// The rows of TRIGGERS, ROUTINES, PARAMETERS and EVENTS.
    pub(crate) async fn program_rows(&self, table: &str, rows: &mut Filling) -> Result<()> {
        let (catalog, mut out) = (&self.engine.catalog, Vec::new());
        for schema in catalog.schemas().await? {
            let name = &*schema.name;
            match table {
                "TRIGGERS" => {
                    let mut all = catalog.each(keys::relations(name))?;
                    while let Some(r) = all.next(&|t| self.rights.sees_trigger(&Name { schema: name.into(), name: t.into() })).await? {
                        if let Relation::Table(t) = r {
                            triggers(&t, &mut out);
                            rows.take(&mut out).await?;
                        }
                    }
                }
                "EVENTS" if !self.rights.schema(name).has(Privileges::EVENT) => {}
                "EVENTS" => {
                    let mut all = catalog.each(keys::program(&Kind::Event.name(name, "")))?;
                    while let Some(e) = all.next(&|_| true).await? {
                        out.push(event(&e));
                        rows.take(&mut out).await?;
                    }
                }
                _ => for kind in [Kind::Function, Kind::Procedure] {
                    let mut all = catalog.each::<Routine>(keys::program(&kind.name(name, "")))?;
                    while let Some(r) = all.next(&|_| true).await? {
                        if !self.rights.sees_routine(kind == Kind::Function, &Name { schema: r.schema.clone(), name: r.name.clone() }) {
                            continue;
                        }
                        if table == "ROUTINES" { out.push(routine(&r, self.rights.sees_body(&r.schema, &r.made.definer))?) } else { params(&r, &mut out)? }
                        rows.take(&mut out).await?;
                    }
                },
            }
        }
        Ok(())
    }
}

/// A time of the catalog's, whole seconds.
fn second(at: i64) -> Value {
    Value::Timestamp(at / 1_000_000 * 1_000_000)
}

fn triggers(t: &crate::catalog::Table, out: &mut Vec<Row>) {
    for (at, x) in t.triggers.iter().enumerate() {
        let order = t.triggers[..=at].iter().filter(|o| o.before == x.before && o.event == x.event).count();
        let mut row = vec![
            s("def"), s(&t.schema), s(&x.name), s(x.event.sql()), s("def"), s(&t.schema), s(&t.name), Value::UInt(order as u64), Value::Null, s(&x.body), s("ROW"),
            s(if x.before { "BEFORE" } else { "AFTER" }), Value::Null, Value::Null, s("OLD"), s("NEW"), Value::Timestamp(x.made.created), s(&x.made.sql_mode), s(&x.made.definer),
        ];
        row.extend(collations(&x.made));
        out.push(row);
    }
}

/// With its body for those who may see that.
fn routine(r: &Routine, whole: bool) -> Result<Row> {
    let mut row = vec![s(&r.name), s("def"), s(&r.schema), s(&r.name), s(r.kind().sql())];
    match &r.returns {
        Some(t) => row.extend(typed(&t.to_type()?)),
        None => {
            row.push(s(""));
            row.resize(14, Value::Null);
        }
    }
    row.extend([
        s("SQL"), if whole { s(&r.body) } else { Value::Null }, Value::Null, s("SQL"), s("SQL"), s(if r.deterministic { "YES" } else { "NO" }), s(&r.data), Value::Null,
        s(if r.invoker { "INVOKER" } else { "DEFINER" }), second(r.made.created), second(r.altered), s(&r.made.sql_mode), s(&r.comment), s(&r.made.definer),
    ]);
    row.extend(collations(&r.made));
    Ok(row)
}

fn params(r: &Routine, out: &mut Vec<Row>) -> Result<()> {
    let mut one = |at: u64, mode: Value, name: Value, ty: &crate::catalog::StoredType| -> Result<()> {
        let mut row = vec![s("def"), s(&r.schema), s(&r.name), Value::UInt(at), mode, name];
        row.extend(typed(&ty.to_type()?));
        row.push(s(r.kind().sql()));
        out.push(row);
        Ok(())
    };
    // What a function returns is its parameter 0.
    if let Some(t) = &r.returns {
        one(0, Value::Null, Value::Null, t)?;
    }
    r.params.iter().enumerate().try_for_each(|(at, p)| one(at as u64 + 1, s(p.mode.sql()), s(&p.name), &p.ty))
}

fn event(e: &Event) -> Row {
    let opt = |t: Option<&String>| t.map_or(Value::Null, s);
    let (at, starts, ends) = match &e.schedule {
        Schedule::At(at) => (Some(at), None, None),
        Schedule::Every { starts, ends, .. } => (None, starts.as_ref(), ends.as_ref()),
    };
    let (value, unit) = e.every().map_or((Value::Null, Value::Null), |(v, u)| (s(v), s(u)));
    let mut row = vec![
        s("def"), s(&e.schema), s(&e.name), s(&e.made.definer), s(&e.time_zone), s("SQL"), s(&e.body), s(if at.is_some() { "ONE TIME" } else { "RECURRING" }),
        opt(at), value, unit, s(&e.made.sql_mode), opt(starts), opt(ends), s("DISABLED"), s(if e.preserve { "PRESERVE" } else { "NOT PRESERVE" }),
        second(e.made.created), second(e.altered), Value::Null, s(&e.comment), Value::UInt(1),
    ];
    row.extend(collations(&e.made));
    row
}
