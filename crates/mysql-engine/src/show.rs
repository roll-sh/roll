//! SHOW and DESCRIBE, written as the server writes them.

use crate::api::{Column, Sink};
use crate::catalog::{DefaultValue, IndexKind, Relation, Table};
use crate::error::from_store;
use crate::kept::Kept;
use crate::names::{Mode, Name};
use crate::session::{Session, unknown_database};
use crate::statement::{apart, int_column, text_column};
use mysql_parser::ast::{self, DescribeColumn, Show, ShowFilter};
use futures::future::BoxFuture;
use mysql_types::collation::Like;
use mysql_types::error::Level;
use mysql_types::{Charset, Collation, Error, Kind, Result, Row, Value};
use std::fmt::Write;
use std::sync::Arc;

type Params = [(Value, mysql_types::Type)];

fn text(v: &str) -> Value {
    Value::str(v)
}

impl Session {
    pub(crate) async fn show(&mut self, s: &Show, _params: &Params, more: bool, sink: &mut dyn Sink) -> Result<()> {
        match s {
            Show::Databases(f) => {
                let mut names: Vec<String> = self.engine.catalog.schemas().await?.into_iter().map(|s| s.name).filter(|n| self.rights.sees_schema(n)).collect();
                names.extend(crate::info::LISTED.map(Into::into));
                names.sort();
                let title = match f {
                    Some(ShowFilter::Like(p)) => format!("Database ({})", String::from_utf8_lossy(p)),
                    _ => "Database".into(),
                };
                let rows = names.iter().map(|n| vec![text(n)]).collect();
                self.filtered(&[text_column(&title, 64)], rows, f.as_ref(), more, sink).await
            }
            Show::Tables { full, schema, filter, .. } => {
                let schema = self.schema_of(schema.as_ref()).await?;
                let mut title = format!("Tables_in_{schema}");
                if let Some(ShowFilter::Like(p)) = filter {
                    let _ = write!(title, " ({})", String::from_utf8_lossy(p));
                }
                let mut columns = vec![text_column(&title, 64)];
                if *full {
                    columns.push(text_column("Table_type", 11));
                }
                let mut found: Vec<(String, &str)> = crate::info::tables_of(&schema);
                if !crate::info::is_system(&schema) {
                    let mut its = self.engine.catalog.each::<Relation>(crate::catalog::keys::relations(&schema))?;
                    while let Some(r) = its.next(&|_| true).await? {
                        self.killer.check()?;
                        found.push((r.name().to_string(), if matches!(r, Relation::Table(_)) { "BASE TABLE" } else { "VIEW" }));
                    }
                }
                found.retain(|(name, _)| self.rights.sees_table(&Name { schema: schema.clone(), name: name.clone() }));
                let rows = found.iter().map(|(name, kind)| if *full { vec![text(name), text(kind)] } else { vec![text(name)] }).collect();
                self.filtered(&columns, rows, filter.as_ref(), more, sink).await
            }
            Show::Columns { full, table, filter, .. } => {
                let t = self.table_seen(table).await?;
                self.filtered(&column_titles(*full), column_rows(&t, *full)?, filter.as_ref(), more, sink).await
            }
            Show::Index { table, filter, .. } => {
                let mut t = self.table_named(table).await?;
                // Counted now: it is a look at the first entries of each index.
                // (A view has none.)
                if !t.indexes.is_empty() {
                    let reads = crate::exec::work::Budget::reads(&self.engine, &self.killer);
                    t.stats = Some(Arc::new(crate::upkeep::sample(&self.engine.db, &t, crate::upkeep::SAMPLE, Some(reads)).await?));
                }
                let mut columns: Vec<Column> = [("Table", 64), ("Non_unique", 0), ("Key_name", 64), ("Seq_in_index", 0), ("Column_name", 64), ("Collation", 1), ("Cardinality", 0), ("Sub_part", 0), ("Packed", 1), ("Null", 3), ("Index_type", 11), ("Comment", 8), ("Index_comment", 2048), ("Visible", 3), ("Expression", 1024)]
                    .iter().map(|(n, w)| if *w == 0 { int_column(n) } else { text_column(n, *w) }).collect();
                nullable(&mut columns, &["Column_name", "Collation", "Cardinality", "Sub_part", "Packed", "Expression"]);
                self.filtered(&columns, index_rows(&t), filter.clone().map(ShowFilter::Where).as_ref(), more, sink).await
            }
            Show::CreateTable(name) => {
                let n = self.full_name(name)?;
                match &*self.relation_named(&n).await? {
                    Relation::Table(t) => {
                        let next = match t.auto_increment() {
                            Some(_) => self.engine.db.counter(t.id as u64).await.map_err(from_store)?.next(),
                            None => 1,
                        };
                        let mut sql = create_table(t, next)?;
                        if self.temporary.get(&n).is_some() {
                            sql.insert_str("CREATE ".len(), "TEMPORARY ");
                        }
                        let row = vec![text(&t.name), text(&sql)];
                        self.table(&[text_column("Table", 64), text_column("Create Table", 1024)], vec![row], more, sink).await
                    }
                    Relation::View(v) => {
                        self.rights.show_view(&n)?;
                        apart(|| self.show_create_view(v, more, sink)).await
                    }
                    Relation::Made(..) => Err(Error::unsupported("SHOW CREATE TABLE of a system table")),
                }
            }
            Show::CreateView(name) => {
                let n = self.full_name(name)?;
                match &*self.relation_named(&n).await? {
                    Relation::View(v) => apart(|| self.show_create_view(v, more, sink)).await,
                    _ => Err(Error::new(1347, format!("'{}.{}' is not VIEW", n.schema, n.name))),
                }
            }
            Show::CreateDatabase { if_not_exists, name } => {
                let s = self.engine.catalog.schema(&name.name).await?.ok_or_else(|| unknown_database(&name.name))?;
                let c = Collation::by_id(s.collation).unwrap_or(Collation::DEFAULT);
                let sql = format!(
                    "CREATE DATABASE {}{} /*!40100 DEFAULT CHARACTER SET {}{} */ /*!80016 DEFAULT ENCRYPTION='N' */",
                    if *if_not_exists { "/*!32312 IF NOT EXISTS*/ " } else { "" },
                    quoted(&s.name), c.charset().name(), collate(c),
                );
                self.table(&[text_column("Database", 64), text_column("Create Database", 1024)], vec![vec![text(&s.name), text(&sql)]], more, sink).await
            }
            Show::Variables { scope, filter } => {
                let global = matches!(scope, Some(ast::Scope::Global));
                let rows = self.variables(global).into_iter().map(|(n, v)| vec![text(n), text(&v)]).collect();
                let mut columns = [text_column("Variable_name", 64), text_column("Value", 1024)];
                nullable(&mut columns, &["Value"]);
                self.filtered(&columns, rows, filter.as_ref(), more, sink).await
            }
            Show::Status { filter, scope } => {
                let rows = self.status_values(*scope == Some(ast::Scope::Global)).into_iter().map(|(n, v)| vec![text(&n), text(&v)]).collect();
                let mut columns = [text_column("Variable_name", 64), text_column("Value", 1024)];
                nullable(&mut columns, &["Value"]);
                columns[0].flags.set(crate::api::ColumnFlags::NO_DEFAULT_VALUE, true);
                for c in &mut columns {
                    // It is a query of that table.
                    (c.schema, c.table, c.decimals) = ("performance_schema".into(), if *scope == Some(ast::Scope::Global) { "global_status" } else { "session_status" }.into(), 0);
                    (c.org_table, c.org_name) = (c.table.clone(), c.name.clone());
                }
                self.filtered(&columns, rows, filter.as_ref(), more, sink).await
            }
            Show::Warnings(limit) | Show::Errors(limit) => {
                let errors = matches!(s, Show::Errors(_));
                let (skip, count) = match limit {
                    None => (0, usize::MAX),
                    Some(l) => (l.offset.as_ref().map_or(Ok(0), literal)?, literal(&l.count)?),
                };
                let rows = self.warnings.kept.iter().filter(|w| !errors || w.level == Level::Error).skip(skip).take(count).map(|w| {
                    let level = match w.level {
                        Level::Note => "Note",
                        Level::Warning => "Warning",
                        Level::Error => "Error",
                    };
                    vec![text(level), Value::UInt(w.code as u64), text(&w.message)]
                }).collect();
                self.of_the_last(&[text_column("Level", 7), int_column("Code"), text_column("Message", 512)], rows, more, sink).await
            }
            Show::CountWarnings | Show::CountErrors => {
                let (warnings, errors) = self.counts();
                let (name, n) = if matches!(s, Show::CountErrors) { ("@@session.error_count", errors) } else { ("@@session.warning_count", warnings) };
                self.of_the_last(&[int_column(name)], vec![vec![Value::UInt(n)]], more, sink).await
            }
            Show::Charsets(f) => {
                let mut all: Vec<Charset> = Charset::all().collect();
                all.sort_by_key(|c| c.name());
                let rows = all.into_iter().map(|c| vec![text(c.name()), text(&description(c)), text(Collation::default_of(c).name()), Value::UInt(c.max_len() as u64)]).collect();
                self.filtered(&[text_column("Charset", 64), text_column("Description", 2048), text_column("Default collation", 64), int_column("Maxlen")], rows, f.as_ref(), more, sink).await
            }
            Show::Collations(f) => {
                let mut all: Vec<&Collation> = Collation::all().iter().collect();
                all.sort_by_key(|c| c.name());
                let rows = all.into_iter().map(|c| vec![
                    text(c.name()), text(c.charset().name()), Value::UInt(c.id() as u64), text(if c.is_default() { "Yes" } else { "" }),
                    text("Yes"), Value::UInt(c.sort_length()), text(if c.pads() { "PAD SPACE" } else { "NO PAD" }),
                ]).collect();
                self.filtered(&[
                    text_column("Collation", 64), text_column("Charset", 64), int_column("Id"), text_column("Default", 3),
                    text_column("Compiled", 3), int_column("Sortlen"), text_column("Pad_attribute", 9),
                ], rows, f.as_ref(), more, sink).await
            }
            Show::Engines => {
                let row = ["InnoDB", "DEFAULT", "Supports transactions, row-level locking, and foreign keys", "YES", "NO", "YES"].map(text).to_vec();
                self.table(&[("Engine", 64), ("Support", 8), ("Comment", 80), ("Transactions", 3), ("XA", 3), ("Savepoints", 3)].map(|(n, w)| text_column(n, w)), vec![row], more, sink).await
            }
            // Nothing of these is here, and a list of nothing says so.
            Show::Plugins => self.table(&["Name", "Status", "Type", "Library", "License"].map(|n| text_column(n, 64)), vec![], more, sink).await,
            Show::TableStatus { schema, filter } => {
                let schema = self.schema_of(schema.as_ref()).await?;
                let mut rows = Vec::new();
                let mut its = self.engine.catalog.each::<Relation>(crate::catalog::keys::relations(&schema))?;
                while let Some(r) = its.next(&|n| self.rights.sees_table(&Name { schema: schema.clone(), name: n.into() })).await? {
                    self.killer.check()?;
                    let Relation::Table(t) = &r else {
                        let mut row = vec![Value::Null; 18];
                        (row[0], row[17]) = (text(r.name()), text("VIEW"));
                        rows.push(row);
                        continue;
                    };
                    let mut row = self.table_row(t).await?;
                    // `information_schema.tables` without the catalog, the schema and the kind of table.
                    row.drain(..2);
                    row.remove(1);
                    if let Value::Timestamp(at) = row[11] {
                        row[11] = Value::str(&mysql_types::value::timestamp_local(at, &self.env().zone).text(0));
                    }
                    rows.push(row);
                }
                let numbers = ["Version", "Rows", "Avg_row_length", "Data_length", "Max_data_length", "Index_length", "Data_free", "Auto_increment", "Checksum"];
                let names = ["Name", "Engine", "Version", "Row_format", "Rows", "Avg_row_length", "Data_length", "Max_data_length", "Index_length", "Data_free", "Auto_increment", "Create_time", "Update_time", "Check_time", "Collation", "Checksum", "Create_options", "Comment"];
                let mut columns = names.map(|n| if numbers.contains(&n) { int_column(n) } else { text_column(n, 256) });
                nullable(&mut columns, &names[1..]);
                self.filtered(&columns, rows, filter.as_ref(), more, sink).await
            }
            Show::Grants { .. } | Show::CreateUser(_) | Show::Privileges => Box::pin(self.show_accounts(s, more, sink)).await,
            Show::ProcessList { full } => {
                self.me.state("init");
                // It is what somebody finds out with who has all of the memory: so it gets in, but no crowd of them does. What is on its way to the
                // client isn't asked for either as long as it's short: parts of a few rows, and of each long text less while there is little room.
                let room = self.killer.room(&self.engine);
                let is_short = room.as_ref().is_some_and(|r| r.hold().is_short());
                let (at_once, chars) = match (full, is_short) {
                    (false, _) => (32, 100),
                    (true, false) => (1, usize::MAX),
                    (true, true) => (1, FULL_WHEN_SHORT),
                };
                let (engine, all) = (self.engine.clone(), self.engine.processes.brief(&self.login, self.rights.has_one_of("PROCESS")));
                let size = all.iter().map(crate::Process::size).sum();
                let gets_in = self.engine.processes.list();
                let mut kept = if gets_in.is_some() { Kept::new(room) } else { Kept::of(&self.engine, &self.killer) };
                if gets_in.is_some() { kept.is(size) } else { kept.set(size)? }
                let parts = all.chunks(at_once).map(|some| some.iter().filter_map(|p| engine.processes.now(p)).map(|p| crate::info::process_row(&p, chars)).collect::<Vec<_>>());
                self.warnings.push(Level::Warning, 1287, crate::info::OLD_PROCESSLIST);
                let mut columns = [("Id", 0), ("User", 32), ("Host", 261), ("db", 64), ("Command", 16), ("Time", 0), ("State", 64), ("Info", 1024)]
                    .map(|(n, w)| if w == 0 { int_column(n) } else { text_column(n, w) });
                nullable(&mut columns, &["db", "State", "Info"]);
                self.table_of(&columns, parts, more, sink).await
            }
            Show::Triggers { schema, filter, .. } => {
                let schema = self.schema_of(schema.as_ref()).await?;
                apart(|| self.show_triggers(&schema, filter.as_ref(), more, sink)).await
            }
            Show::Events { schema, filter } => {
                let schema = self.schema_of(schema.as_ref()).await?;
                apart(|| self.show_events(&schema, filter.as_ref(), more, sink)).await
            }
            Show::RoutineStatus { kind, filter } => apart(|| self.show_routines((*kind).into(), filter.as_ref(), more, sink)).await,
            Show::CreateTrigger(name) => apart(|| self.show_create_trigger(name, more, sink)).await,
            Show::CreateRoutine { kind, name } => apart(|| self.show_create_routine((*kind).into(), name, more, sink)).await,
            Show::CreateEvent(name) => apart(|| self.show_create_event(name, more, sink)).await,
            // There is no binary log and no replica, and nothing is counted of single queries.
            Show::BinaryLogs => Err(Error::new(1381, "You are not using binary logging")),
            Show::BinaryLogStatus => self.table(&titles("File 512, Position, Binlog_Do_DB 255, Binlog_Ignore_DB 255, Executed_Gtid_Set 1"), vec![], more, sink).await,
            Show::BinlogEvents { .. } => self.table(&titles("Log_name 20, Pos, Event_type 20, Server_id, End_log_pos, Info 20"), vec![], more, sink).await,
            Show::Replicas => self.table(&titles("Server_Id, Host 255, Port, Source_Id, Replica_UUID 36"), vec![], more, sink).await,
            Show::ReplicaStatus { .. } => self.table(&titles(REPLICA), vec![], more, sink).await,
            Show::Profiles => self.table(&titles("Query_ID, Duration, Query 40"), vec![], more, sink).await,
            Show::OpenTables { .. } => self.table(&titles("Database 64, Table 64, In_use, Name_locked"), vec![], more, sink).await,
            _ => Err(Error::unsupported("this SHOW")),
        }
    }

    /// What the last statement warned of: the answer has no warnings itself, or a driver that asks as long as
    /// there are any never came to an end.
    async fn of_the_last(&mut self, columns: &[Column], rows: Vec<Row>, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let kept = std::mem::take(&mut self.warnings);
        let out = self.table(columns, rows, more, sink).await;
        self.warnings = kept;
        out
    }

    /// A table with those of its columns that the session may know of.
    async fn table_seen(&mut self, name: &ast::ObjectName) -> Result<Table> {
        let mut t = self.table_named(name).await?;
        let n = self.full_name(name)?;
        if !self.rights.is_own(&n) {
            t.columns.retain(|c| !self.rights.column_shown(&n, &c.name).is_empty());
        }
        Ok(t)
    }

    /// Every system variable by name, the accounts' among them.
    pub(crate) fn variables(&self, global: bool) -> Vec<(&'static str, String)> {
        let mut all = self.vars.all(global);
        for (name, v) in all.iter_mut().filter(|(n, _)| crate::access::is_setting(n)) {
            *v = self.accounts.settings.text(name);
        }
        all
    }

    pub(crate) async fn describe_table(&mut self, table: &ast::ObjectName, column: Option<&DescribeColumn>, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let t = self.table_seen(table).await?;
        let filter = match column {
            None => None,
            // A name's `_` and `%` are wild here too.
            Some(DescribeColumn::Name(n)) => Some(ShowFilter::Like(n.name.clone().into_bytes())),
            Some(DescribeColumn::Pattern(p)) => Some(ShowFilter::Like(p.clone())),
        };
        self.filtered(&column_titles(false), column_rows(&t, false)?, filter.as_ref(), more, sink).await
    }

    fn filtered<'s>(&'s mut self, columns: &'s [Column], mut rows: Vec<Row>, f: Option<&'s ShowFilter>, more: bool, sink: &'s mut dyn Sink) -> BoxFuture<'s, Result<()>> {
        Box::pin(async move {
            match f {
                None => {}
                Some(ShowFilter::Like(p)) => {
                    let like = Like::new(p, Some('\\'), Collation::by_name("utf8mb4_general_ci")?);
                    rows.retain(|r| r[0].as_bytes().is_some_and(|b| like.matches(b)));
                }
                Some(ShowFilter::Where(e)) => rows = self.rows_where(columns, rows, e).await?,
            }
            self.table(columns, rows, more, sink).await
        })
    }

    /// `SHOW … WHERE`: its rows are a table for a moment, and the condition a query's.
    async fn rows_where(&mut self, columns: &[Column], rows: Vec<Row>, condition: &ast::Expr) -> Result<Vec<Row>> {
        let span = condition.span;
        let ident = |n: &str| ast::Ident { name: n.into(), span };
        let made: Vec<crate::catalog::Column> = columns.iter().enumerate().map(|(id, c)| crate::catalog::Column::plain(id as u32, &c.name, &c.ty)).collect();
        let name = Name { schema: String::new(), name: "show".into() };
        let mut table = Table::NONE;
        (table.name, table.next_column, table.columns) = (name.name.clone(), made.len() as u32, made);
        let relations = [(crate::bind::Called { name, shared: false }, Some(Arc::new(Relation::Made(Arc::new(table), Arc::new(rows.into())))))].into();
        let from = ast::NamedTable { name: ast::ObjectName { schema: Some(ident("")), name: ident("show") }, partitions: vec![], alias: None, index_hints: vec![] };
        let select = ast::Select {
            hints: vec![], options: Default::default(), items: vec![ast::SelectItem::Wildcard { schema: None, table: None, span }],
            from: vec![ast::TableRef { kind: ast::TableRefKind::Table(from), span }], filter: Some(condition.clone()),
            group_by: vec![], rollup: false, having: None, windows: vec![], span,
        };
        let q = ast::Query { with: None, body: ast::QueryBody::Select(Box::new(select)), order_by: vec![], limit: None, locking: vec![], into: None, span };
        self.all_rows(&q, relations).await
    }

    async fn schema_of(&self, name: Option<&ast::Ident>) -> Result<String> {
        let name = match (name, &self.database) {
            (Some(n), _) => crate::access::named::canonical(&n.name).into(),
            (None, Some(d)) => d.clone(),
            (None, None) => return Err(Error::new(1046, "No database selected")),
        };
        if !crate::info::is_system(&name) {
            self.engine.catalog.schema(&name).await?.ok_or_else(|| unknown_database(&name))?;
        }
        Ok(name)
    }

    /// A relation to look at: its name is locked only while it's read.
    async fn relation_named(&mut self, n: &Name) -> Result<Arc<Relation>> {
        if crate::info::is_system(&n.schema) {
            return self.information(n, None).await.map(Arc::new);
        }
        if let Some(t) = self.temporary.get(n) {
            return Ok(t.clone());
        }
        let _held = self.lock_name(n.clone(), Mode::Use).await?;
        match self.engine.catalog.relation(&n.schema, &n.name).await? {
            Some(r) => Ok(r),
            None if self.engine.catalog.schema(&n.schema).await?.is_none() => Err(unknown_database(&n.schema)),
            None => Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", n.schema, n.name))),
        }
    }

    async fn table_named(&mut self, name: &ast::ObjectName) -> Result<Table> {
        match &*self.relation_named(&self.full_name(name)?).await? {
            Relation::Table(t) => Ok(t.as_written().into_owned()),
            Relation::Made(t, _) => Ok((**t).clone()),
            Relation::View(v) => {
                let t = self.view_table(v).await;
                self.statement_ended(&t).await?;
                t
            }
        }
    }
}

/// SHOW FULL PROCESSLIST shows so many characters of each statement while the memory is short.
const FULL_WHEN_SHORT: usize = 4 << 10;

/// SHOW REPLICA STATUS'.
const REPLICA: &str = "Replica_IO_State 14, Source_Host 256, Source_User 97, Source_Port, Connect_Retry, Source_Log_File 512, Read_Source_Log_Pos, Relay_Log_File 512, \
    Relay_Log_Pos, Relay_Source_Log_File 512, Replica_IO_Running 3, Replica_SQL_Running 3, Replicate_Do_DB 20, Replicate_Ignore_DB 20, Replicate_Do_Table 20, \
    Replicate_Ignore_Table 23, Replicate_Wild_Do_Table 24, Replicate_Wild_Ignore_Table 28, Last_Errno, Last_Error 20, Skip_Counter, Exec_Source_Log_Pos, \
    Relay_Log_Space, Until_Condition 6, Until_Log_File 512, Until_Log_Pos, Source_SSL_Allowed 7, Source_SSL_CA_File 512, Source_SSL_CA_Path 512, \
    Source_SSL_Cert 512, Source_SSL_Cipher 512, Source_SSL_Key 512, Seconds_Behind_Source, Source_SSL_Verify_Server_Cert 3, Last_IO_Errno, Last_IO_Error 20, \
    Last_SQL_Errno, Last_SQL_Error 20, Replicate_Ignore_Server_Ids 512, Source_Server_Id, Source_UUID 36, Source_Info_File 1024, SQL_Delay, SQL_Remaining_Delay, \
    Replica_SQL_Running_State 20, Source_Retry_Count, Source_Bind 256, Last_IO_Error_Timestamp 20, Last_SQL_Error_Timestamp 20, Source_SSL_Crl 512, \
    Source_SSL_Crlpath 512, Retrieved_Gtid_Set 1, Executed_Gtid_Set 1, Auto_Position, Replicate_Rewrite_DB 24, Channel_Name 192, Source_TLS_Version 512, \
    Source_public_key_path 512, Get_Source_public_key, Network_Namespace 193";

/// The columns of an answer without rows: texts with their characters, and numbers.
fn titles(list: &str) -> Vec<Column> {
    list.split(',').map(|c| {
        let mut words = c.split_whitespace();
        let name = words.next().unwrap_or_default();
        words.next().and_then(|n| n.parse().ok()).map_or_else(|| int_column(name), |n| text_column(name, n))
    }).collect()
}

fn literal(e: &ast::Expr) -> Result<usize> {
    match e.kind {
        ast::ExprKind::Literal(ast::Literal::Int(n)) => Ok(usize::try_from(n).unwrap_or(usize::MAX)),
        _ => Err(Error::unsupported("this expression in LIMIT")),
    }
}

fn nullable(columns: &mut [Column], names: &[&str]) {
    for c in columns.iter_mut().filter(|c| names.contains(&c.name.as_str())) {
        c.flags.set(crate::api::ColumnFlags::NOT_NULL, false);
    }
}

pub fn quoted(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// A text in quotes, as SHOW CREATE writes comments and defaults.
pub fn string(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        match c {
            '\'' => out.push_str("''"),
            '\\' => out.push_str("\\\\"),
            '\0' => out.push_str("\\0"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// ` COLLATE c`, unless it is what the character set has by itself. utf8mb4's is always written:
/// servers before 8.0 had another.
fn collate(c: Collation) -> String {
    if c.is_default() && c.charset() != Charset::Utf8mb4 { String::new() } else { format!(" COLLATE {}", c.name()) }
}

fn now(digits: u8) -> String {
    if digits == 0 { "CURRENT_TIMESTAMP".into() } else { format!("CURRENT_TIMESTAMP({digits})") }
}

fn default(d: &DefaultValue) -> String {
    match d {
        DefaultValue::Null => "NULL".into(),
        DefaultValue::Text { text, literal: true } => text.clone(),
        DefaultValue::Text { text, .. } => string(text),
        DefaultValue::Now(n) => now(*n),
        DefaultValue::Expr(e) => format!("({e})"),
    }
}

/// `SHOW CREATE TABLE`, byte for byte. `next` is what AUTO_INCREMENT gives next.
pub fn create_table(t: &Table, next: u64) -> Result<String> {
    let t = &*t.as_written();
    let mut lines = Vec::new();
    for c in t.columns.iter().filter(|c| !c.is_part()) {
        let ty = c.ty.to_type()?;
        let mut l = format!("  {} {}", quoted(&c.name), ty.sql());
        let textual = ty.is_string() && !ty.is_binary() || matches!(ty.kind, Kind::Enum | Kind::Set);
        // What was written is said always; the table's own only where the character set's name alone, or
        // nothing, would mean another collation.
        let (written, other) = (!c.ty.inherited_collation, ty.collation.id() != t.collation);
        if textual && (written || other) {
            let _ = write!(l, " CHARACTER SET {}", ty.charset().name());
        }
        if textual && (written || !ty.collation.is_default() || other && ty.charset() == Charset::Utf8mb4) {
            let _ = write!(l, " COLLATE {}", ty.collation.name());
        }
        if let Some(g) = &c.generated {
            let _ = write!(l, " GENERATED ALWAYS AS ({}) {}", g.expr, if g.stored { "STORED" } else { "VIRTUAL" });
        }
        if !c.nullable {
            l.push_str(" NOT NULL");
        } else if ty.kind == Kind::Timestamp {
            l.push_str(" NULL");
        }
        match &c.default {
            // A TEXT can only have NULL, and a generated column has none: neither is said.
            Some(DefaultValue::Null) if ty.is_blob() || c.generated.is_some() => {}
            Some(d) => {
                let _ = write!(l, " DEFAULT {}", default(d));
            }
            None => {}
        }
        if let Some(n) = c.on_update_now {
            let _ = write!(l, " ON UPDATE {}", now(n));
        }
        if c.auto_increment {
            l.push_str(" AUTO_INCREMENT");
        }
        if c.invisible {
            l.push_str(" /*!80023 INVISIBLE */");
        }
        if !c.comment.is_empty() {
            let _ = write!(l, " COMMENT {}", string(&c.comment));
        }
        lines.push(l);
    }
    for i in t.indexes.iter().filter(|i| i.kind != IndexKind::Hidden) {
        let parts: Vec<String> = i.parts.iter().map(|p| {
            let name = t.column_by_id(p.column).map_or(String::new(), |c| c.part().map_or_else(|| quoted(&c.name), |e| format!("({e})")));
            let prefix = p.prefix.map_or(String::new(), |n| format!("({n})"));
            format!("{name}{prefix}{}", if p.desc { " DESC" } else { "" })
        }).collect();
        let head = match i.kind {
            IndexKind::Primary => "PRIMARY KEY".to_string(),
            IndexKind::Unique => format!("UNIQUE KEY {}", quoted(&i.name)),
            IndexKind::FullText => format!("FULLTEXT KEY {}", quoted(&i.name)),
            _ => format!("KEY {}", quoted(&i.name)),
        };
        let mut l = format!("  {head} ({})", parts.join(","));
        if i.ngram {
            l.push_str(" /*!50100 WITH PARSER `ngram` */ ");
        }
        if i.using_written {
            l.push_str(" USING BTREE");
        }
        if !i.comment.is_empty() {
            let _ = write!(l, " COMMENT {}", string(&i.comment));
        }
        if i.invisible {
            l.push_str(" /*!80000 INVISIBLE */");
        }
        lines.push(l);
    }
    let mut keys: Vec<_> = t.foreign_keys.iter().collect();
    keys.sort_by(|a, b| a.name.cmp(&b.name));
    lines.extend(keys.into_iter().map(|f| format!("  {}", crate::family::definition(t, f))));
    let mut checks: Vec<_> = t.checks.iter().collect();
    checks.sort_by(|a, b| a.name.cmp(&b.name));
    lines.extend(checks.into_iter().map(|c| {
        format!("  CONSTRAINT {} CHECK ({}){}", quoted(&c.name), c.expr, if c.enforced { "" } else { " /*!80016 NOT ENFORCED */" })
    }));
    let c = Collation::by_id(t.collation).unwrap_or(Collation::DEFAULT);
    let mut s = format!("CREATE TABLE {} (\n{}\n) ENGINE=InnoDB", quoted(&t.name), lines.join(",\n"));
    if next > 1 {
        let _ = write!(s, " AUTO_INCREMENT={next}");
    }
    let _ = write!(s, " DEFAULT CHARSET={}", c.charset().name());
    if !c.is_default() || c.charset() == Charset::Utf8mb4 {
        let _ = write!(s, " COLLATE={}", c.name());
    }
    for (n, v) in &t.options {
        let _ = write!(s, " {n}={v}");
    }
    if !t.comment.is_empty() {
        let _ = write!(s, " COMMENT={}", string(&t.comment));
    }
    if let Some(p) = &t.partitioning {
        s += &p.sql();
    }
    Ok(s)
}

fn column_titles(full: bool) -> Vec<Column> {
    let mut out: Vec<Column> = [("Field", 64), ("Type", 16_777_215), ("Collation", 64), ("Null", 3), ("Key", 3), ("Default", 65_535), ("Extra", 256), ("Privileges", 154), ("Comment", 6144)]
        .iter().filter(|(n, _)| full || !matches!(*n, "Collation" | "Privileges" | "Comment")).map(|(n, w)| text_column(n, *w)).collect();
    nullable(&mut out, &["Field", "Collation", "Default", "Extra", "Privileges"]);
    out
}

/// A default as `information_schema.columns` has it: without quotes.
pub fn default_text(d: &DefaultValue) -> String {
    match d {
        DefaultValue::Null => "NULL".into(),
        DefaultValue::Text { text, .. } => text.clone(),
        DefaultValue::Now(n) => now(*n),
        DefaultValue::Expr(e) => e.clone(),
    }
}

/// SHOW COLUMNS' `Key` and `Extra`.
pub fn key_and_extra(t: &Table, c: &crate::catalog::Column) -> (&'static str, String) {
    let first = |i: &crate::catalog::Index| i.parts.first().is_some_and(|p| p.column == c.id);
    let key = match () {
        _ if t.indexes.iter().any(|i| i.kind == IndexKind::Primary && i.parts.iter().any(|p| p.column == c.id)) => "PRI",
        _ if t.indexes.iter().any(|i| i.kind == IndexKind::Unique && i.parts.len() == 1 && first(i)) => "UNI",
        _ if t.indexes.iter().any(|i| i.kind != IndexKind::Hidden && first(i)) => "MUL",
        _ => "",
    };
    let mut extra = Vec::new();
    if c.auto_increment {
        extra.push("auto_increment".to_string());
    }
    if matches!(c.default, Some(DefaultValue::Now(_) | DefaultValue::Expr(_))) {
        extra.push("DEFAULT_GENERATED".into());
    }
    if let Some(n) = c.on_update_now {
        extra.push(format!("on update {}", now(n)));
    }
    if let Some(g) = &c.generated {
        extra.push(if g.stored { "STORED GENERATED" } else { "VIRTUAL GENERATED" }.into());
    }
    if c.invisible {
        extra.push("INVISIBLE".into());
    }
    (key, extra.join(" "))
}

fn column_rows(t: &Table, full: bool) -> Result<Vec<Row>> {
    t.columns.iter().filter(|c| !c.is_part()).map(|c| {
        let ty = c.ty.to_type()?;
        let (key, extra) = key_and_extra(t, c);
        let shown = match &c.default {
            // Of information_schema's texts it is shown, though none is said to the client.
            None if !c.nullable && t.schema == "information_schema" && matches!(ty.kind, Kind::Char | Kind::VarChar | Kind::Enum | Kind::Set) => Value::str(""),
            None | Some(DefaultValue::Null) => Value::Null,
            Some(d) => Value::str(&default_text(d)),
        };
        let mut row = vec![Value::str(&c.name), Value::str(&ty.sql())];
        if full {
            row.push(collation_name(&ty));
        }
        row.extend([Value::str(if c.nullable { "YES" } else { "NO" }), Value::str(key), shown, Value::str(&extra)]);
        if full {
            row.extend([Value::str("select,insert,update,references"), Value::str(&c.comment)]);
        }
        Ok(row)
    }).collect()
}

fn collation_name(ty: &mysql_types::Type) -> Value {
    let textual = ty.is_string() && !ty.is_binary() || matches!(ty.kind, Kind::Enum | Kind::Set);
    if textual { Value::str(ty.collation.name()) } else { Value::Null }
}

fn index_rows(t: &Table) -> Vec<Row> {
    let mut out = Vec::new();
    for i in t.indexes.iter().filter(|i| i.kind != IndexKind::Hidden) {
        for (n, p) in i.parts.iter().enumerate() {
            let c = t.column_by_id(p.column);
            let distinct = t.distinct(i.id, n + 1).unwrap_or(0.0) as u64;
            out.push(vec![
                Value::str(&t.name),
                Value::UInt(!i.is_unique() as u64),
                Value::str(&i.name),
                Value::UInt(n as u64 + 1),
                c.filter(|c| !c.is_part()).map_or(Value::Null, |c| Value::str(&c.name)),
                if i.kind == IndexKind::FullText { Value::Null } else { Value::str(if p.desc { "D" } else { "A" }) },
                Value::UInt(distinct),
                p.prefix.map_or(Value::Null, |n| Value::UInt(n as u64)),
                Value::Null,
                Value::str(if c.is_some_and(|c| c.nullable) { "YES" } else { "" }),
                Value::str(if i.kind == IndexKind::FullText { "FULLTEXT" } else { "BTREE" }),
                Value::str(""),
                Value::str(&i.comment),
                Value::str(if i.invisible { "NO" } else { "YES" }),
                c.and_then(|c| c.part()).map_or(Value::Null, |e| Value::str(&e.replace('\'', "\\'"))),
            ]);
        }
    }
    out
}

pub fn description(c: Charset) -> String {
    match c {
        Charset::ASCII => "US ASCII",
        Charset::LATIN1 => "cp1252 West European",
        Charset::Binary => "Binary pseudo charset",
        Charset::Utf8mb3 => "UTF-8 Unicode",
        Charset::Utf8mb4 => "UTF-8 Unicode",
        Charset::Ucs2 => "UCS-2 Unicode",
        Charset::Utf16 => "UTF-16 Unicode",
        Charset::Utf16le => "UTF-16LE Unicode",
        Charset::Utf32 => "UTF-32 Unicode",
        Charset::Byte(_) => match c.name() {
            "armscii8" => "ARMSCII-8 Armenian",
            "cp1250" => "Windows Central European",
            "cp1251" => "Windows Cyrillic",
            "cp1256" => "Windows Arabic",
            "cp1257" => "Windows Baltic",
            "cp850" => "DOS West European",
            "cp852" => "DOS Central European",
            "cp866" => "DOS Russian",
            "dec8" => "DEC West European",
            "geostd8" => "GEOSTD8 Georgian",
            "greek" => "ISO 8859-7 Greek",
            "hebrew" => "ISO 8859-8 Hebrew",
            "hp8" => "HP West European",
            "keybcs2" => "DOS Kamenicky Czech-Slovak",
            "koi8r" => "KOI8-R Relcom Russian",
            "koi8u" => "KOI8-U Ukrainian",
            "latin2" => "ISO 8859-2 Central European",
            "latin5" => "ISO 8859-9 Turkish",
            "latin7" => "ISO 8859-13 Baltic",
            "macce" => "Mac Central European",
            "macroman" => "Mac West European",
            "swe7" => "7bit Swedish",
            other => return other.into(),
        },
    }.into()
}
