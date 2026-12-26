//! Views: a query kept as text, with every name said in full, so that it means the same whatever
//! the session and whatever columns its tables get later.

use crate::api::Sink;
use crate::bind::{Naming, Resolved};
use crate::catalog::{Column, Relation, Table, View};
use crate::ddl;
use crate::error::from_parser;
use crate::plan::Output;
use crate::session::Session;
use crate::show::quoted;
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

/// Leaves out the database of tables that are in this one.
struct Local<'a>(&'a str);

impl walk::Names for Local<'_> {
    fn column(&mut self, _: &mut ColumnName) {}

    fn table(&mut self, t: &mut NamedTable) {
        if t.name.schema.as_ref().is_some_and(|s| s.name == self.0) {
            t.name.schema = None;
        }
    }

    fn items(&mut self, _: &mut Vec<SelectItem>) {}

    fn join(&mut self, _: &mut Join) {}
}

fn parse(text: &str) -> Result<Box<ast::Query>> {
    let parsed = mysql_parser::parse(text.as_bytes(), &Default::default()).map_err(from_parser)?;
    match parsed.statement.kind {
        StatementKind::Query(q) => Ok(q),
        _ => Err(Error::new(1033, "Incorrect information in the catalog: a view")),
    }
}

impl Session {
    pub(crate) async fn create_view(&mut self, v: &ast::CreateView, altered: bool) -> Result<u64> {
        let name = self.full_name(&v.name)?;
        ddl::check_name(&name.name)?;
        let definer = self.rights.definer(v.definer.as_ref(), &self.accounts)?;
        if self.accounts.complete && self.accounts.get(&definer).is_none() && definer != self.rights.who {
            self.warnings.push(mysql_types::error::Level::Note, 1449, format!("The user specified as a definer ({}) does not exist", definer.quoted()));
        }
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
                self.warnings.push(mysql_types::error::Level::Note, e.code, e.message);
                return Ok(0);
            }
            Some(_) => return Err(Error::new(1347, format!("'{}.{}' is not VIEW", name.schema, name.name))),
        };
        if v.query.into.is_some() {
            return Err(Error::new(1350, "View's SELECT contains a 'INTO' clause"));
        }
        let env = self.env();
        let (columns, found) = self.bind_view(&env, &v.query, Naming::Any).await?;
        let mut q = (*v.query).clone();
        walk::names(&mut q, &mut Freeze { found: &found, schema: self.database.as_deref() });
        mysql_parser::view::canonical(&mut q);
        if !v.columns.is_empty() && v.columns.len() != columns.len() {
            return Err(Error::new(1353, "In definition of view, derived table or common table expression, SELECT list and column names list have different column counts"));
        }
        let view = View {
            schema: name.schema.clone(),
            name: name.name.clone(),
            query: print::query(&q, Style::default()),
            columns: v.columns.iter().map(|c| c.name.clone()).collect(),
            algorithm: match v.algorithm {
                Some(ast::ViewAlgorithm::Merge) => "MERGE",
                Some(ast::ViewAlgorithm::TempTable) => "TEMPTABLE",
                _ => "UNDEFINED",
            }.into(),
            definer: definer.plain(),
            invoker: v.security == Some(ast::Security::Invoker),
            check_option: v.check_option.map(|c| if c == ast::CheckOption::Local { "LOCAL" } else { "CASCADED" }.into()),
            version,
        };
        // It must read as it was written: what can't be bound again is refused now, not when it's used.
        self.view_columns(&view).await?;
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
        let mut columns = self.bind_view(&env, &q, Naming::Free).await?.0;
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
            // A column of a table keeps its default.
            if let Some(s) = &o.source {
                c.default = s.table.columns[s.column].default.clone();
            }
            t.columns.push(c);
        }
        Ok(t)
    }

    pub(crate) async fn show_create_view(&mut self, v: &View, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let mut q = parse(&v.query)?;
        let here = self.database.clone().unwrap_or_default();
        walk::names(&mut q, &mut Local(&here));
        let name = if v.schema == here { quoted(&v.name) } else { format!("{}.{}", quoted(&v.schema), quoted(&v.name)) };
        let list = match &v.columns[..] {
            [] => String::new(),
            c => format!(" ({})", c.iter().map(|c| quoted(c)).collect::<Vec<_>>().join(",")),
        };
        let (user, host) = v.definer.rsplit_once('@').unwrap_or((&v.definer, "%"));
        let sql = format!(
            "CREATE ALGORITHM={} DEFINER={}@{} SQL SECURITY {} VIEW {name}{list} AS {}{}",
            v.algorithm, quoted(user), quoted(host), if v.invoker { "INVOKER" } else { "DEFINER" }, print::query(&q, Style::default()),
            v.check_option.as_ref().map_or(String::new(), |c| format!(" WITH {c} CHECK OPTION")),
        );
        let columns = [("View", 64), ("Create View", 1024), ("character_set_client", 32), ("collation_connection", 64)].map(|(n, w)| text_column(n, w));
        let row = vec![Value::str(&v.name), Value::str(&sql), Value::str("utf8mb4"), Value::str("utf8mb4_0900_ai_ci")];
        self.table(&columns, vec![row], more, sink).await
    }

    /// The columns of every view, for information_schema. One whose tables are gone has none.
    pub(crate) async fn all_view_tables(&mut self, views: Vec<View>) -> Result<Vec<Table>> {
        let mut out = Vec::with_capacity(views.len());
        for v in views {
            match Box::pin(self.view_table(&v)).await {
                Ok(t) => out.push(t),
                Err(e) if matches!(e.code, 1146 | 1054 | 1049 | 1356) => {
                    let message = format!("View '{}.{}' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them", v.schema, v.name);
                    self.warnings.push(mysql_types::error::Level::Warning, 1356, message);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }
}
