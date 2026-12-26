//! Triggers at work.

use super::run::{Answers, broken};
use super::define::names_of;
use super::steps::{self, Place, What};
use super::{Entry, Frame, Program, Scope, TriggerRow, read};
use crate::access::privilege::Privileges;
use crate::catalog::programs::Kind;
use crate::catalog::{RowEvent, Trigger};
use crate::exec::Cx;
use crate::family::{Member, name_of};
use crate::names::Name;
use crate::session::Session;
use crate::walk::Names;
use futures::future::BoxFuture;
use mysql_parser::ast::{ColumnName, Join, NamedTable, SelectItem, SetItem, Statement, StatementKind};
use mysql_types::{Error, Result, Row, Value};
use std::sync::Arc;

impl Trigger {
    pub fn compiled(&self) -> Result<Arc<Program>> {
        self.program.get(|| {
            let source = format!("CREATE TRIGGER t BEFORE INSERT ON t FOR EACH ROW {}", self.body).into_bytes();
            let StatementKind::CreateTrigger(c) = read(&source, &self.made)?.kind else { return Err(broken()) };
            let steps = steps::compile(&c.body, Place::Trigger, &[])?;
            let mut row = RowUse::default();
            for s in &steps.steps {
                let What::Run(Statement { kind: StatementKind::Set(items), .. }) = &s.what else { continue };
                for i in items {
                    if let SetItem::Variable { base: Some(b), name, .. } = i
                        && b.name.eq_ignore_ascii_case("new")
                    {
                        row.0.push((name.name.clone(), Privileges::UPDATE));
                    }
                }
            }
            names_of(&steps, &mut row);
            row.0.sort();
            row.0.dedup();
            Ok(Program { steps, source, row: row.0 })
        })
    }
}

/// The columns of its row that a trigger reads and sets.
#[derive(Default)]
struct RowUse(Vec<(String, Privileges)>);

impl Names for RowUse {
    fn column(&mut self, name: &mut ColumnName) {
        if let (Some(t), None) = (&name.table, &name.schema)
            && (t.name.eq_ignore_ascii_case("new") || t.name.eq_ignore_ascii_case("old"))
        {
            self.0.push((name.name.name.clone(), Privileges::SELECT));
        }
    }

    fn table(&mut self, _: &mut NamedTable) {}

    fn items(&mut self, _: &mut Vec<SelectItem>) {}

    fn join(&mut self, _: &mut Join) {}
}

impl Member {
    /// The statement has triggers to run at this time.
    pub fn fires(&self, before: bool, event: RowEvent) -> bool {
        self.has_triggers && self.rows.table.triggers.iter().any(|t| t.before == before && t.event == event)
    }
}

impl Cx<'_> {
    /// Run the triggers of a row that is about to be written (`before`), or was. The first may change
    /// `new`.
    pub async fn fire(&mut self, me: &Member, before: bool, event: RowEvent, old: Option<&[Value]>, new: Option<&mut Row>) -> Result<()> {
        if !me.fires(before, event) {
            return Ok(());
        }
        let row = TriggerRow {
            table: me.rows.table.clone(), types: me.rows.types.clone(), before, event,
            old: old.map(<[Value]>::to_vec), new: new.as_deref().cloned(),
        };
        self.swap();
        let Some(inner) = self.inner.as_deref_mut() else { return Err(Error::unsupported("a trigger here")) };
        let out = inner.triggers(row).await;
        let warnings = std::mem::take(&mut inner.warnings);
        self.swap();
        let row = out?;
        warnings.kept.into_iter().for_each(|w| self.env.warnings.add(w));
        if let (true, Some(to), Some(is)) = (before, new, row) {
            *to = is;
        }
        Ok(())
    }
}

impl Session {
    /// The trigger just entered is its definer's, who must have TRIGGER on the table still, and may do
    /// with its rows no more than they may themselves: whoever writes to the table runs it.
    fn may_fire(&self, table: &Name) -> Result<()> {
        self.rights.on_shared(table, Privileges::TRIGGER)?;
        let program = &self.programs.calls.last().expect("just entered").program;
        program.row.iter().try_for_each(|(column, wanted)| self.rights.shared_column(table, column, *wanted))
    }

    /// The triggers of a time and an event, one after the other; and NEW as they leave it.
    fn triggers(&mut self, mut row: TriggerRow) -> BoxFuture<'_, Result<Option<Row>>> {
        Box::pin(async move {
            let table = row.table.clone();
            let (id, rows) = (self.last_insert_id, self.row_count);
            let (before, event) = (row.before, row.event);
            for t in table.triggers.iter().filter(|t| t.before == before && t.event == event) {
                self.warnings = self.fresh_warnings();
                let program = t.compiled()?;
                let entry = Entry {
                    name: Kind::Trigger.name(&table.schema, &t.name), procedure: None, made: &t.made, schema: &table.schema, invoker: false,
                    returns: None, held: None,
                };
                // It has no parameters, and its blocks count from there all the same.
                self.enter(entry, program, Frame { row: Some(row), scopes: vec![Scope::default()], ..Frame::default() })?;
                let out = match self.may_fire(&name_of(&table)) {
                    Ok(()) => self.steps(&mut Answers::nobody("trigger")).await,
                    Err(e) => Err(e),
                };
                let frame = self.leave();
                out?;
                row = frame.row.expect("a trigger has its row");
            }
            (self.last_insert_id, self.row_count) = (id, rows);
            Ok(row.new)
        })
    }
}
