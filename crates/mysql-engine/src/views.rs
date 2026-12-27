//! Views: a query kept as text, with every name said in full, so that it means the same whatever
//! the session and whatever columns its tables get later.

use crate::api::Sink;
use crate::bind::{Naming, Resolved, mergeable};
use crate::catalog::{Column, DefaultValue, Relation, Table, View};
use crate::ddl;
use crate::error::from_parser;
use crate::plan::Output;
use crate::session::Session;
use crate::statement::text_column;
use crate::walk;
use mysql_parser::ast::{self, BinaryOp, ColumnName, ExprKind, Ident, Join, JoinOn, NamedTable, SelectItem, StatementKind};
use mysql_parser::print::{self, Style};
use mysql_types::{Error, Result, Value};

/// Puts what the binder found in place of what was written.
struct Freeze<'a> {
    found: &'a Resolved,
    schema: Option<&'a str>,
}

fn ident(name: &str) -> Ident {
    Ident { name: name.into(), span: Default::default() }
}

fn column(table: &str, name: &str) -> ast::Expr {
    let name = ColumnName { schema: None, table: Some(ident(table)), name: ident(name) };
    ast::Expr { kind: ExprKind::Column(name), span: Default::default() }
}

impl walk::Names for Freeze<'_> {
    fn column(&mut self, name: &mut ColumnName) {
        if let Some((table, column)) = self.found.columns.get(&Resolved::key(name.name.span)) {
            *name = ColumnName { schema: None, table: Some(ident(table)), name: ident(column) };
        }
    }

    fn table(&mut self, t: &mut NamedTable) {
        let cte = self.found.ctes.contains(&Resolved::key(t.name.name.span));
        if let (None, false, Some(s)) = (&t.name.schema, cte, self.schema) {
            t.name.schema = Some(ident(s));
        }
    }

    fn items(&mut self, items: &mut Vec<SelectItem>) {
        *items = std::mem::take(items).into_iter().flat_map(|i| match &i {
            SelectItem::Wildcard { span, .. } => {
                let all = self.found.stars.get(&Resolved::key(*span)).cloned().unwrap_or_default();
                all.into_iter().map(|(t, c)| SelectItem::Expr { expr: column(&t, &c), alias: None, name: c }).collect()
            }
            _ => vec![i],
        }).collect();
    }

    fn join(&mut self, j: &mut Join) {
        let Some(pairs) = self.found.joins.get(&Resolved::key(j.right.span)) else { return };
        let mut on: Vec<ast::Expr> = pairs.iter().map(|((a, x), (b, y))| {
            let (left, right) = (Box::new(column(a, x)), Box::new(column(b, y)));
            ast::Expr { kind: ExprKind::Binary { op: BinaryOp::Eq, left, right }, span: Default::default() }
        }).collect();
        j.natural = false;
        j.on = match on.len() {
            0 => None,
            1 => on.pop().map(JoinOn::On),
            _ => Some(JoinOn::On(ast::Expr { kind: ExprKind::And(on), span: Default::default() })),
        };
    }
}

/// The databases of tables that are called by their own names.
#[derive(Default)]
struct Unaliased(Vec<ast::ObjectName>);

impl walk::Names for Unaliased {
    fn column(&mut self, _: &mut ColumnName) {}

    fn table(&mut self, t: &mut NamedTable) {
        if t.alias.is_none() && t.name.schema.is_some() {
            self.0.push(t.name.clone());
        }
    }

    fn items(&mut self, _: &mut Vec<SelectItem>) {}

    fn join(&mut self, _: &mut Join) {}
}

/// As the server shows a view: a column of a table that has no alias has the table's database too, and
/// the database of the session is left out.
struct Shown<'a> {
    here: Option<&'a str>,
    tables: Vec<ast::ObjectName>,
}

impl Shown<'_> {
    fn leaves_out(&self, schema: &Option<Ident>) -> bool {
        schema.as_ref().is_some_and(|s| Some(s.name.as_str()) == self.here)
    }
}

impl walk::Names for Shown<'_> {
    fn column(&mut self, c: &mut ColumnName) {
        let Some(t) = &c.table else { return };
        let schema = self.tables.iter().find(|o| o.name.name == t.name).and_then(|o| o.schema.clone());
        c.schema = schema.filter(|s| Some(s.name.as_str()) != self.here);
    }

    fn table(&mut self, t: &mut NamedTable) {
        if self.leaves_out(&t.name.schema) {
            t.name.schema = None;
        }
    }

    fn items(&mut self, _: &mut Vec<SelectItem>) {}

    fn join(&mut self, _: &mut Join) {}
}

/// Whether a query has a variable or a parameter.
#[derive(Default)]
struct Varies(bool);

impl walk::Names for Varies {
    fn column(&mut self, _: &mut ColumnName) {}

    fn table(&mut self, _: &mut NamedTable) {}

    fn items(&mut self, _: &mut Vec<SelectItem>) {}

    fn join(&mut self, _: &mut Join) {}

    fn variable(&mut self) {
        self.0 = true;
    }
}

/// A view's query as text, for a session in the database `here`.
fn shown(v: &View, here: Option<&str>, style: Style<'_>) -> Result<String> {
    let mut q = parse(&v.query)?;
    let mut tables = Unaliased::default();
    walk::names(&mut q, &mut tables);
    walk::names(&mut q, &mut Shown { here, tables: tables.0 });
    Ok(print::query(&q, style))
}

fn parse(text: &str) -> Result<Box<ast::Query>> {
    let parsed = mysql_parser::parse(text.as_bytes(), &Default::default()).map_err(from_parser)?;
    walk::check_kept(parsed.height)?;
    match parsed.statement.kind {
        StatementKind::Query(q) => Ok(q),
        _ => Err(Error::new(1033, "Incorrect information in the catalog: a view")),
    }
}

/// What a view's query fails with when what it stands on isn't there any more.
const GONE: [u16; 5] = [1049, 1054, 1146, 1305, 1356];

fn invalid(v: &View) -> String {
    format!("View '{}.{}' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them", v.schema, v.name)
}

/// information_schema's row of a view: with its text for those who may see that.
pub fn row(v: &View, whole: bool) -> Result<Vec<Value>> {
    let text = |s: &str| Value::str(s);
    Ok(vec![
        text("def"), text(&v.schema), text(&v.name), text(&if whole { shown(v, None, Style::default())? } else { String::new() }), text(v.check_option.as_deref().unwrap_or("NONE")),
        text(if v.updatable { "YES" } else { "NO" }), text(&v.definer), text(if v.invoker { "INVOKER" } else { "DEFINER" }), text(&v.client), text(&v.connection),
    ])
}

impl Session {
    pub(crate) async fn create_view(&mut self, v: &ast::CreateView, altered: bool) -> Result<u64> {
        let name = self.full_name(&v.name)?;
        ddl::check_name(&name.name)?;
        let _held = self.lock_names(std::slice::from_ref(&name)).await?;
        self.schema(&name.schema).await?;
        let version = match self.engine.catalog.relation(&name.schema, &name.name).await?.as_deref() {
            Some(Relation::View(old)) if v.or_replace || altered => old.version + 1,
            None if altered => return Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", name.schema, name.name))),
            None => 1,
            Some(_) if !v.or_replace && !altered => {
                let e = Error::new(1050, format!("Table '{}' already exists", name.name));
                if !v.if_not_exists {
                    return Err(e);
                }
                self.remark(e.code, e.message);
                return Ok(0);
            }
            Some(_) => return Err(Error::new(1347, format!("'{}.{}' is not VIEW", name.schema, name.name))),
        };
        if v.query.into.is_some() {
            return Err(Error::new(1350, "View's SELECT contains a 'INTO' clause"));
        }
        let mut varies = Varies::default();
        walk::names(&mut v.query.clone(), &mut varies);
        if varies.0 {
            return Err(Error::new(1351, "View's SELECT contains a variable or parameter"));
        }
        let env = self.env();
        let (columns, found) = self.bind_view(&env, &v.query, Naming::Any).await?;
        // It would be made of itself.
        if self.programs.uses(&name) {
            return Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", name.schema, name.name)));
        }
        let mut q = (*v.query).clone();
        walk::names(&mut q, &mut Freeze { found: &found, schema: self.database.as_deref() });
        mysql_parser::view::canonical(&mut q);
        if !v.columns.is_empty() && v.columns.len() != columns.len() {
            return Err(Error::new(1353, "In definition of view, derived table or common table expression, SELECT list and column names list have different column counts"));
        }
        let names: Vec<String> = match &v.columns[..] {
            [] => columns.iter().map(|c| c.name.clone()).collect(),
            given => given.iter().map(|c| c.name.clone()).collect(),
        };
        for (n, name) in names.iter().enumerate() {
            if names[..n].iter().any(|o| crate::catalog::same_name(o, name)) {
                return Err(Error::new(1060, format!("Duplicate column name '{name}'")));
            }
        }
        let made = self.made(v.definer.as_ref(), self.collation_of(&name.schema).await?)?;
        let merge = v.algorithm == Some(ast::ViewAlgorithm::Merge) && mergeable("MERGE", &q, true).is_some();
        if v.algorithm == Some(ast::ViewAlgorithm::Merge) && !merge {
            self.warnings.warn(1354, "View merge algorithm can't be used here for now (assumed undefined algorithm)");
        }
        let mut view = View {
            schema: name.schema.clone(),
            name: name.name.clone(),
            query: print::query(&q, Style::default()),
            columns: names,
            named: !v.columns.is_empty(),
            algorithm: match v.algorithm {
                Some(ast::ViewAlgorithm::Merge) if merge => "MERGE",
                Some(ast::ViewAlgorithm::TempTable) => "TEMPTABLE",
                _ => "UNDEFINED",
            }.into(),
            definer: made.definer,
            invoker: v.security == Some(ast::Security::Invoker),
            check_option: v.check_option.map(|c| if c == ast::CheckOption::Local { "LOCAL" } else { "CASCADED" }.into()),
            version,
            updatable: false,
            client: made.client,
            connection: made.connection,
        };
        // It must read as it was written: what can't be bound again is refused now, not when it's used.
        self.view_columns(&view).await?;
        view.updatable = self.bind_updatable(&env, &view).await?;
        if view.check_option.is_some() && !view.updatable {
            return Err(Error::new(1368, format!("CHECK OPTION on non-updatable view '{}.{}'", view.schema, view.name)));
        }
        self.statement_ended(&Ok(())).await?;
        let mut c = self.engine.catalog.change()?;
        c.put_view(view).await?;
        c.commit().await?;
        Ok(0)
    }

    /// What `SELECT * FROM view` answers.
    pub(crate) async fn view_columns(&mut self, v: &View) -> Result<Vec<Output>> {
        let env = self.env();
        let q = parse(&v.query)?;
        let grown = self.grown.mark();
        let bound = self.bind_view(&env, &q, Naming::Free).await;
        self.grown.back(grown);
        let mut columns = bound?.0;
        for (c, n) in columns.iter_mut().zip(&v.columns) {
            c.name = n.clone();
        }
        Ok(columns)
    }

    /// A view as a table of its columns, for those who only want to know them.
    pub(crate) async fn view_table(&mut self, v: &View) -> Result<Table> {
        let mut t = Table { schema: v.schema.clone(), name: v.name.clone(), ..Table::NONE };
        for (id, o) in self.view_columns(v).await?.iter().enumerate() {
            let mut c = Column::plain(id as u32, &o.name, &o.ty);
            c.nullable = o.nullable;
            // A column of a table keeps its default. The server says 0 of one that counts.
            if let Some(s) = &o.source {
                let from = &s.table.columns[s.column];
                let counts = from.auto_increment.then(|| DefaultValue::Text { text: "0".into(), literal: false });
                c.default = from.default.clone().or(counts);
            }
            t.columns.push(c);
        }
        Ok(t)
    }

    pub(crate) async fn show_create_view(&mut self, v: &View, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let here = self.database.clone().unwrap_or_default();
        let style = Style { ansi_quotes: self.vars.has_mode("ANSI_QUOTES"), ..Style::default() };
        let quoted = |n: &str| print::name(n, style);
        let name = if v.schema == here { quoted(&v.name) } else { format!("{}.{}", quoted(&v.schema), quoted(&v.name)) };
        let list = match v.named {
            false => String::new(),
            true => format!(" ({})", v.columns.iter().map(|c| quoted(c)).collect::<Vec<_>>().join(",")),
        };
        let (user, host) = v.definer.rsplit_once('@').unwrap_or((&v.definer, "%"));
        let sql = format!(
            "CREATE ALGORITHM={} DEFINER={}@{} SQL SECURITY {} VIEW {name}{list} AS {}{}",
            v.algorithm, quoted(user), quoted(host), if v.invoker { "INVOKER" } else { "DEFINER" }, shown(v, Some(&here), style)?,
            v.check_option.as_ref().map_or(String::new(), |c| format!(" WITH {c} CHECK OPTION")),
        );
        // It's shown all the same when what it stands on is gone.
        let columns = self.view_columns(v).await;
        self.statement_ended(&columns).await?;
        if columns.is_err_and(|e| GONE.contains(&e.code)) {
            self.warnings.warn(1356, invalid(v));
        }
        let columns = [("View", 64), ("Create View", 1024), ("character_set_client", 32), ("collation_connection", 32)].map(|(n, w)| text_column(n, w));
        let row = vec![Value::str(&v.name), Value::str(&sql), Value::str(&v.client), Value::str(&v.connection)];
        self.table(&columns, vec![row], more, sink).await
    }

    /// CHECK TABLE of a view: what is wrong with it.
    pub(crate) async fn check_view(&mut self, v: &View) -> Result<Option<String>> {
        let columns = self.view_columns(v).await;
        self.statement_ended(&columns).await?;
        match columns {
            Ok(_) => Ok(None),
            Err(e) if GONE.contains(&e.code) => Ok(Some(invalid(v))),
            Err(e) => Err(e),
        }
    }

    /// The columns of a view, for information_schema. One whose tables are gone has none.
    pub(crate) async fn known_view_table(&mut self, v: &View) -> Result<Option<Table>> {
        match Box::pin(self.view_table(v)).await {
            Ok(t) => Ok(Some(t)),
            Err(e) if GONE.contains(&e.code) => {
                self.warnings.warn(1356, invalid(v));
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}
