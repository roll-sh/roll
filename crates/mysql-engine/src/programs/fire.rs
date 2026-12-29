//! Triggers at work.

use super::run::{Answers, broken};
use super::steps::{self, Place, Steps};
use super::{Body, Entry, Frame, Scope, TriggerRow};
use crate::access::privilege::Privileges;
use crate::catalog::programs::Kind;
use crate::catalog::shelf::Compiled;
use crate::catalog::{Made, RowEvent, Trigger};
use crate::exec::Cx;
use crate::family::{Member, name_of};
use crate::session::Session;
use futures::future::BoxFuture;
use mysql_parser::ast::StatementKind;
use mysql_types::{Error, Result, Row, Value};

impl Body for Trigger {
    fn compiled(&self) -> &Compiled {
        &self.program
    }

    fn made(&self) -> &Made {
        &self.made
    }

    fn source(&self) -> Vec<u8> {
        format!("CREATE TRIGGER t BEFORE INSERT ON t FOR EACH ROW {}", self.body).into_bytes()
    }

    fn steps(&self, s: &StatementKind) -> Result<Steps> {
        let StatementKind::CreateTrigger(c) = s else { return Err(broken()) };
        steps::compile(&c.body, Place::Trigger, &[])
    }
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
    /// The triggers of a time and an event, one after the other; and NEW as they leave it.
    fn triggers(&mut self, mut row: TriggerRow) -> BoxFuture<'_, Result<Option<Row>>> {
        Box::pin(async move {
            let table = row.table.clone();
            let (id, rows) = (self.last_insert_id, self.row_count);
            let (before, event) = (row.before, row.event);
            for t in table.triggers.iter().filter(|t| t.before == before && t.event == event) {
                self.warnings = self.fresh_warnings();
                let program = self.called(t).await?;
                let entry = Entry {
                    name: Kind::Trigger.name(&table.schema, &t.name), procedure: None, made: &t.made, schema: &table.schema, invoker: false,
                    returns: None, held: None,
                };
                // It has no parameters, and its blocks count from there all the same.
                self.enter(entry, program, Frame { row: Some(row), scopes: vec![Scope::default()], ..Frame::default() })?;
                // It is its definer's now, who must have TRIGGER on the table still. (What it does with the
                // row is asked where it does it.)
                let out = match self.rights.on_shared(&name_of(&table), Privileges::TRIGGER) {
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
