//! CREATE, ALTER and DROP of triggers, procedures and functions: what the server checks when it makes
//! one, and no more. The tables and columns a body names are looked for when it runs.

use super::Program;
use super::steps::{self, Place, Steps, What};
use crate::access::privilege::Privileges;
use crate::catalog::programs::Kind;
use crate::catalog::{Made, Param, ParamMode, Relation, Routine, RowEvent, StoredType, Table, Trigger, same_name};
use crate::ddl;
use crate::names::{Mode, Name};
use crate::old::Old;
use crate::session::Session;
use crate::walk::{self, Names};
use mysql_parser::ast::{self, ColumnName, Ident, InsertSource, Join, NamedTable, SelectItem, SetItem, StatementKind as S, TriggerEvent, TriggerOrder, TriggerTime};
use mysql_types::{Collation, Error, Result};

impl From<ast::RoutineKind> for Kind {
    fn from(k: ast::RoutineKind) -> Kind {
        match k {
            ast::RoutineKind::Procedure => Kind::Procedure,
            ast::RoutineKind::Function => Kind::Function,
        }
    }
}

/// A program of a statement's: `name` is [`Kind::name`]'s, whose schema is locked with it.
fn missing(kind: Kind, n: &Name) -> Error {
    Error::new(1305, format!("{} {}.{} does not exist", kind.sql(), n.schema, n.name))
}

impl Session {
    /// What of this session a text's meaning depends on.
    pub(crate) fn made(&mut self, definer: Option<&ast::Account>, database: Collation) -> Result<Made> {
        let definer = self.rights.definer(definer, &self.accounts)?;
        if self.accounts.complete && self.accounts.get(&definer).is_none() && definer != self.rights.who {
            self.remark(1449, format!("The user specified as a definer ({}) does not exist", definer.quoted()));
        }
        let text = |name: &str| self.vars.text(name).ok().flatten().unwrap_or_default();
        Ok(Made {
            definer: definer.plain(),
            sql_mode: text("sql_mode"),
            client: text("character_set_client"),
            connection: text("collation_connection"),
            database: database.name().into(),
            created: self.env().now_utc,
        })
    }

    /// The default collation of a schema that is there.
    pub(crate) async fn collation_of(&self, schema: &str) -> Result<Collation> {
        Ok(Collation::by_id(self.schema(schema).await?.collation).unwrap_or(Collation::DEFAULT))
    }

    /// What it needs was asked about before; but which table a trigger is on is only found here.
    pub(crate) async fn define_program(&mut self, s: &ast::Statement, text: &[u8]) -> Result<()> {
        // The statement's own text, whose spans are places in the text it came in.
        let part = |span: ast::Span| -> Result<String> {
            let (from, to) = (span.start.saturating_sub(s.span.start) as usize, span.end.saturating_sub(s.span.start) as usize);
            let part = text.get(from..to).ok_or_else(|| Error::new(1105, "Unknown error: a stored program's text"))?;
            Ok(String::from_utf8_lossy(part).into_owned())
        };
        match &s.kind {
            S::CreateTrigger(c) => self.create_trigger(c, part(c.body.span)?).await,
            S::DropTrigger { if_exists, name } => self.drop_trigger(name, *if_exists).await,
            S::CreateRoutine(c) => {
                let head = part(ast::Span { start: c.name.name.span.end, end: c.body.span.start })?;
                self.create_routine(c, in_parentheses(&head).to_string(), part(c.body.span)?).await
            }
            S::AlterRoutine { kind, name, characteristics } => self.alter_routine((*kind).into(), name, characteristics).await,
            S::DropRoutine { kind, if_exists, name } => self.drop_routine((*kind).into(), name, *if_exists).await,
            S::CreateEvent(c) => self.create_event(c, part(c.body.span)?).await,
            S::AlterEvent(a) => {
                let body = a.body.as_ref().map(|b| part(b.span)).transpose()?;
                self.alter_event(a, body).await
            }
            S::DropEvent { if_exists, name } => self.drop_event(name, *if_exists).await,
            _ => unreachable!("a program's definition"),
        }
    }

    /// What a body has that will be gone one day: now, and not when it runs.
    fn warn_of_old(&mut self, steps: &Steps, body: &str, from: u32) {
        let mut old = Old { text: (body.as_bytes(), from), notes: Default::default() };
        names_of(steps, &mut old);
        for (code, message) in old.notes.into_values() {
            self.warnings.warn(code, message);
        }
    }

    // -- triggers

    /// The table a trigger is on.
    async fn table_of_trigger(&self, n: &Name) -> Result<Option<String>> {
        let its = |r: &Relation| match r {
            Relation::Table(t) if t.triggers.iter().any(|x| same_name(&x.name, &n.name)) => Some(t.name.clone()),
            _ => None,
        };
        Ok(self.engine.catalog.relations(&n.schema).await?.iter().find_map(its))
    }

    async fn create_trigger(&mut self, c: &ast::CreateTrigger, body: String) -> Result<()> {
        ddl::check_name(&c.name.name.name)?;
        let steps = steps::compile(&c.body, Place::Trigger, &[])?;
        // A trigger is where its table is, and says so or nothing.
        let table = self.full_name(&c.table)?;
        if c.name.schema.as_ref().is_some_and(|s| s.name != table.schema) {
            return Err(Error::new(1435, "Trigger in wrong schema"));
        }
        if self.temporary.get(&table).is_some() {
            return Err(Error::new(1361, format!("Trigger's '{}' is view or temporary table", table.name)));
        }
        let name = Name { schema: table.schema.clone(), name: c.name.name.name.clone() };
        let _name = self.lock_name(Kind::Trigger.name(&name.schema, &name.name), Mode::Alone).await?;
        let _table = self.lock_names(std::slice::from_ref(&table)).await?;
        let old = self.base_table(&table).await?;
        if let Some(on) = self.table_of_trigger(&name).await? {
            if !c.if_not_exists {
                return Err(Error::new(1359, "Trigger already exists"));
            }
            self.warn_of_old(&steps, &body, c.body.span.start);
            self.remark(4099, format!("Trigger '{}' already exists on the table '{}'.'{on}'.", name.name, name.schema));
            return Ok(());
        }
        let event = match c.event {
            TriggerEvent::Insert => RowEvent::Insert,
            TriggerEvent::Update => RowEvent::Update,
            TriggerEvent::Delete => RowEvent::Delete,
        };
        let before = c.time == TriggerTime::Before;
        check_rows(&steps, &old, before, event)?;
        self.warn_of_old(&steps, &body, c.body.span.start);
        let made = self.made(c.definer.as_ref(), self.collation_of(&table.schema).await?)?;
        let trigger = Trigger { name: name.name, before, event, body, made, program: Default::default() };
        let mut new = old.clone();
        let at = match &c.order {
            None => new.triggers.len(),
            Some(TriggerOrder::Follows(other) | TriggerOrder::Precedes(other)) => {
                let its = |t: &Trigger| t.before == before && t.event == event && same_name(&t.name, &other.name);
                let at = new.triggers.iter().position(its).ok_or_else(|| {
                    Error::new(3011, format!("Referenced trigger '{}' for the given action time and event type does not exist.", other.name))
                })?;
                at + matches!(c.order, Some(TriggerOrder::Follows(_))) as usize
            }
        };
        new.triggers.insert(at, trigger);
        self.put_triggers(new, &old).await
    }

    async fn put_triggers(&self, new: Table, old: &Table) -> Result<()> {
        let mut change = self.engine.catalog.change()?;
        change.put_table(Table { version: old.version + 1, stats: None, ..new }, Some(old)).await?;
        change.commit().await
    }

    async fn drop_trigger(&mut self, name: &ast::ObjectName, if_exists: bool) -> Result<()> {
        let n = self.full_name(name)?;
        self.schema(&n.schema).await?;
        let _name = self.lock_name(Kind::Trigger.name(&n.schema, &n.name), Mode::Alone).await?;
        let Some(on) = self.table_of_trigger(&n).await? else {
            let e = Error::new(1360, "Trigger does not exist");
            if !if_exists {
                return Err(e);
            }
            self.remark(e.code, e.message);
            return Ok(());
        };
        let table = Name { schema: n.schema.clone(), name: on };
        self.rights.on_shared(&table, Privileges::TRIGGER)?;
        let _table = self.lock_names(std::slice::from_ref(&table)).await?;
        // It may have been renamed or dropped before we had its lock.
        let old = self.base_table(&table).await?;
        let mut new = old.clone();
        new.triggers.retain(|t| !same_name(&t.name, &n.name));
        if new.triggers.len() == old.triggers.len() {
            return Err(Error::new(1360, "Trigger does not exist"));
        }
        self.put_triggers(new, &old).await
    }

    // -- procedures and functions

    /// Lock a program's name alone, its schema so that it stays.
    pub(super) async fn lock_program(&self, kind: Kind, n: &Name) -> Result<(Name, Vec<crate::names::Held>)> {
        let key = kind.name(&n.schema, &n.name);
        let held = self.lock_names(std::slice::from_ref(&key)).await?;
        self.schema(&n.schema).await?;
        Ok((key, held))
    }

    async fn create_routine(&mut self, c: &ast::CreateRoutine, params_text: String, body: String) -> Result<()> {
        let n = self.full_name(&c.name)?;
        ddl::check_name(&n.name)?;
        let (kind, place) = if c.returns.is_some() { (Kind::Function, Place::Function) } else { (Kind::Procedure, Place::Procedure) };
        let names: Vec<String> = c.params.iter().map(|p| p.name.name.clone()).collect();
        for (at, p) in names.iter().enumerate() {
            if names[..at].iter().any(|o| same_name(o, p)) {
                return Err(Error::new(1330, format!("Duplicate parameter: {p}")));
            }
        }
        let steps = steps::compile(&c.body, place, &names)?;
        let (key, _held) = self.lock_program(kind, &n).await?;
        if self.engine.catalog.routine(&key).await?.is_some() {
            let e = Error::new(1304, format!("{} {} already exists", kind.sql(), n.name));
            if !c.if_not_exists {
                return Err(e);
            }
            self.warn_of_old(&steps, &body, c.body.span.start);
            self.remark(e.code, e.message);
            return Ok(());
        }
        let collation = self.collation_of(&n.schema).await?;
        let mut env = self.env();
        let mut typed = |ty: &ast::DataType, name: &str| ddl::data_type(ty, name, collation, &mut env).map(|(t, own)| StoredType::of(&t, own));
        let mut params: Vec<Param> = Vec::with_capacity(c.params.len());
        for p in &c.params {
            let mode = match p.mode {
                ast::ParamMode::In => ParamMode::In,
                ast::ParamMode::Out => ParamMode::Out,
                ast::ParamMode::InOut => ParamMode::InOut,
            };
            params.push(Param { mode, name: p.name.name.clone(), ty: typed(&p.ty, &p.name.name)? });
        }
        let returns = c.returns.as_ref().map(|t| typed(t, "")).transpose()?;
        self.keep_env(env);
        self.warn_of_old(&steps, &body, c.body.span.start);
        // (Many of the grammar's words can be a function's name, and then not be called by the name alone.)
        if kind == Kind::Function && (mysql_types::func::exists(&n.name) || mysql_parser::is_keyword(&n.name)) {
            self.remark(1585, format!("This function '{}' has the same name as a native function", n.name));
        }
        let made = self.made(c.definer.as_ref(), collation)?;
        let mut r = Routine {
            schema: n.schema, name: n.name, params, params_text, returns, deterministic: false, data: "CONTAINS SQL".into(), invoker: false,
            comment: String::new(), body, altered: made.created, made, program: Default::default(),
        };
        describe(&mut r, &c.characteristics);
        // What is kept must read as what was written.
        self.compiled(&r).await?;
        let n = Name { schema: r.schema.clone(), name: r.name.clone() };
        self.put_routine(key, Some(&r)).await?;
        self.routine_made(kind == Kind::Function, &n).await
    }

    async fn put_routine(&self, key: Name, r: Option<&Routine>) -> Result<()> {
        let mut change = self.engine.catalog.change()?;
        change.put_program(key, r).await?;
        change.commit().await
    }

    async fn alter_routine(&mut self, kind: Kind, name: &ast::ObjectName, c: &ast::Characteristics) -> Result<()> {
        let n = self.full_name(name)?;
        let (key, _held) = self.lock_program(kind, &n).await?;
        let r = self.engine.catalog.routine(&key).await?.ok_or_else(|| missing(kind, &n))?;
        let mut r = (*r).clone();
        describe(&mut r, c);
        r.altered = self.env().now_utc;
        self.put_routine(key, Some(&r)).await
    }

    async fn drop_routine(&mut self, kind: Kind, name: &ast::ObjectName, if_exists: bool) -> Result<()> {
        let n = self.full_name(name)?;
        let (key, _held) = self.lock_program(kind, &n).await?;
        if self.engine.catalog.routine(&key).await?.is_none() {
            let e = missing(kind, &n);
            if !if_exists {
                return Err(e);
            }
            self.remark(e.code, e.message);
            return Ok(());
        }
        self.put_routine(key, None).await?;
        self.routine_gone(kind == Kind::Function, &n).await
    }
}

/// What is written of a routine; the rest stays as it is.
fn describe(r: &mut Routine, c: &ast::Characteristics) {
    if let Some(text) = &c.comment {
        r.comment = String::from_utf8_lossy(text).into_owned();
    }
    if let Some(d) = c.deterministic {
        r.deterministic = d;
    }
    if let Some(d) = c.data {
        r.data = match d {
            ast::DataAccess::ContainsSql => "CONTAINS SQL",
            ast::DataAccess::NoSql => "NO SQL",
            ast::DataAccess::ReadsSqlData => "READS SQL DATA",
            ast::DataAccess::ModifiesSqlData => "MODIFIES SQL DATA",
        }.into();
    }
    if let Some(s) = c.security {
        r.invoker = s == ast::Security::Invoker;
    }
}

/// What stands between the first parenthesis of a text and the one that closes it: the parser took it
/// for a list of parameters already.
fn in_parentheses(text: &str) -> &str {
    let b = text.as_bytes();
    let (mut depth, mut from, mut at) = (0, 0, 0);
    while at < b.len() {
        match b[at] {
            q @ (b'\'' | b'"' | b'`') => {
                at += 1;
                while at < b.len() && b[at] != q {
                    at += 1 + (b[at] == b'\\' && q != b'`') as usize;
                }
            }
            b'#' => at = line_end(b, at),
            b'-' if b[at..].starts_with(b"--") => at = line_end(b, at),
            b'/' if b[at..].starts_with(b"/*") => {
                at += 2;
                while at < b.len() && !b[at..].starts_with(b"*/") {
                    at += 1;
                }
                at += 1;
            }
            b'(' => {
                if depth == 0 {
                    from = at + 1;
                }
                depth += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return &text[from..at];
                }
            }
            _ => {}
        }
        at += 1;
    }
    ""
}

fn line_end(b: &[u8], at: usize) -> usize {
    b[at..].iter().position(|c| *c == b'\n').map_or(b.len(), |n| at + n)
}

/// Looks up each `NEW.a` and `OLD.a` of a trigger.
struct RowNames<'a> {
    table: &'a Table,
    before: bool,
    event: RowEvent,
    wrong: Option<Error>,
}

impl RowNames<'_> {
    fn look(&mut self, side: &str, column: &Ident, set: bool) -> Result<()> {
        let new = side.eq_ignore_ascii_case("new");
        if !new && !side.eq_ignore_ascii_case("old") {
            return Ok(());
        }
        let name = if new { "NEW" } else { "OLD" };
        if set && !new {
            return Err(Error::new(1362, "Updating of OLD row is not allowed in trigger"));
        }
        if self.event == (if new { RowEvent::Delete } else { RowEvent::Insert }) {
            return Err(Error::new(1363, format!("There is no {name} row in on {} trigger", self.event.sql())));
        }
        if set && !self.before {
            return Err(Error::new(1362, "Updating of NEW row is not allowed in after trigger"));
        }
        if self.table.column(&column.name).is_none() {
            return Err(Error::new(1054, format!("Unknown column '{}' in '{name}'", column.name)));
        }
        Ok(())
    }

    fn keep(&mut self, out: Result<()>) {
        if let (Err(e), None) = (out, &self.wrong) {
            self.wrong = Some(e);
        }
    }
}

impl Names for RowNames<'_> {
    fn column(&mut self, name: &mut ColumnName) {
        if let (Some(t), None) = (&name.table, &name.schema) {
            let out = self.look(&t.name, &name.name, false);
            self.keep(out);
        }
    }

    fn table(&mut self, _: &mut NamedTable) {}

    fn items(&mut self, _: &mut Vec<SelectItem>) {}

    fn join(&mut self, _: &mut Join) {}
}

/// Each name of the row a trigger is about is a column of its table, of a row there is.
fn check_rows(steps: &Steps, table: &Table, before: bool, event: RowEvent) -> Result<()> {
    let mut names = RowNames { table, before, event, wrong: None };
    for s in &steps.steps {
        if let What::Run(ast::Statement { kind: S::Set(items), .. }) = &s.what {
            for i in items {
                if let SetItem::Variable { base: Some(b), name, .. } = i {
                    let out = names.look(&b.name, name, true);
                    names.keep(out);
                }
            }
        }
    }
    names_of(steps, &mut names);
    names.wrong.map_or(Ok(()), Err)
}

/// Every name in a program's statements and expressions.
pub(crate) fn names_of(steps: &Steps, f: &mut impl Names) {
    for s in &steps.steps {
        match &s.what {
            What::Run(s) => names_in(&s.kind, f),
            What::Declare(d) => d.default.iter().for_each(|e| walk::expr(&mut e.clone(), f)),
            What::Operand(e) | What::Unless(e, _) | What::Return(e) => walk::expr(&mut e.clone(), f),
            What::Open(_, q) => walk::names(&mut (**q).clone(), f),
            What::Enter { .. } | What::Jump(_) | What::Fetch(..) | What::Close(_) | What::NoCase | What::HandlerEnd => {}
        }
    }
}

/// Of the statements that triggers and functions are made of. One of another kind says so when it runs.
fn names_in(s: &S, f: &mut impl Names) {
    fn exprs<'a>(list: impl IntoIterator<Item = &'a ast::Expr>, f: &mut impl Names) {
        list.into_iter().for_each(|e| walk::expr(&mut e.clone(), f));
    }
    fn with(w: &Option<ast::With>, f: &mut impl Names) {
        w.iter().flat_map(|w| &w.tables).for_each(|t| walk::names(&mut t.query.clone(), f));
    }
    let written = |t: &ast::ObjectName| NamedTable { name: t.clone(), partitions: vec![], alias: None, index_hints: vec![] };
    match s {
        S::Query(q) => walk::names(&mut q.clone(), f),
        S::Set(items) => {
            for i in items {
                match i {
                    SetItem::UserVar { value, .. } => exprs([value], f),
                    SetItem::Variable { value, .. } => exprs(value, f),
                    SetItem::Names { .. } | SetItem::Charset(_) => {}
                }
            }
        }
        S::Do(list) | S::Call { args: list, .. } => exprs(list, f),
        S::Signal { items, .. } => exprs(items.iter().map(|(_, e)| e), f),
        S::Insert(i) => {
            f.table(&mut written(&i.table));
            match &i.source {
                InsertSource::Values(rows) => exprs(rows.iter().flatten(), f),
                InsertSource::Listed { .. } => {}
                InsertSource::Query(q) => walk::names(&mut q.clone(), f),
            }
            exprs(i.on_duplicate.iter().map(|a| &a.value), f);
        }
        S::Update(u) => {
            with(&u.with, f);
            u.tables.iter().for_each(|t| walk::table(&mut t.clone(), f));
            exprs(u.set.iter().map(|a| &a.value).chain(&u.filter).chain(&u.limit).chain(u.order_by.iter().map(|o| &o.expr)), f);
        }
        S::Delete(d) => {
            with(&d.with, f);
            d.from.iter().for_each(|t| walk::table(&mut t.clone(), f));
            exprs(d.filter.iter().chain(&d.limit).chain(d.order_by.iter().map(|o| &o.expr)), f);
        }
        S::Kill { id, .. } => exprs([&**id], f),
        S::GetDiagnostics(g) => if let ast::DiagnosticsItems::Condition { number, .. } = &g.what {
            exprs([number], f);
        },
        // None of an expression or a table's rows, or refused in a program before it runs.
        S::LoadData(_) | S::Handler(_) | S::CreateDatabase { .. } | S::AlterDatabase { .. } | S::DropDatabase { .. } | S::CreateTable(_) | S::AlterTable(_) | S::DropTable { .. }
        | S::TruncateTable(_) | S::RenameTable(_) | S::CreateIndex(_) | S::DropIndex { .. } | S::CreateView(_) | S::AlterView(_) | S::DropView { .. } | S::CreateTrigger(_)
        | S::DropTrigger { .. } | S::CreateRoutine(_) | S::AlterRoutine { .. } | S::DropRoutine { .. } | S::CreateEvent(_) | S::AlterEvent(_) | S::DropEvent { .. } | S::CreateUser(_)
        | S::AlterUser(_) | S::DropUser { .. } | S::RenameUser(_) | S::CreateRole { .. } | S::DropRole { .. } | S::SetRole(_) | S::SetDefaultRole { .. } | S::SetPassword(_) | S::Grant(_)
        | S::Revoke(_) | S::Begin { .. } | S::Commit(_) | S::Rollback(_) | S::Savepoint(_) | S::RollbackTo(_) | S::ReleaseSavepoint(_) | S::SetTransaction { .. } | S::Xa(_)
        | S::LockTables(_) | S::UnlockTables | S::LockInstance | S::UnlockInstance | S::Use(_) | S::Prepare { .. } | S::Execute { .. } | S::Deallocate(_) | S::Show(_) | S::Explain(_)
        | S::Describe { .. } | S::Help(_) | S::TableMaintenance(_) | S::Flush { .. } | S::Program(_) | S::Unsupported(_) => {}
    }
}

impl std::fmt::Debug for Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.source))
    }
}

#[cfg(test)]
mod tests {
    use super::in_parentheses;

    #[test]
    fn a_parameter_list_is_found_whatever_is_in_it() {
        for (text, inside) in [
            ("()", ""),
            (" (a INT, b DECIMAL(5,2)) RETURNS INT", "a INT, b DECIMAL(5,2)"),
            ("(a ENUM(')', '\\')(', \")\"), `)` INT) x", "a ENUM(')', '\\')(', \")\"), `)` INT"),
            ("/* ( */ (a INT -- )\n, b INT /* ) */)", "a INT -- )\n, b INT /* ) */"),
        ] {
            assert_eq!(in_parentheses(text), inside, "{text}");
        }
    }
}
