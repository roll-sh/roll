//! One statement: what kind it is, the transaction around it, and its answer.

use crate::walk::{Deep, deep, roomy, owning};
use crate::api::{Change, Column, ColumnFlags, Done, Sink, Sure};
use crate::bind::change::{Insert, Target};
use crate::bind::rules::Rules;
use crate::bind::{Binder, Bound, Fail, Naming, Reader, Relations, Resolved, Settings, PREPARE};
use crate::catalog::{Relation, Table};
use crate::dml::{self, Changed, OnDuplicate};
use crate::error::from_store;
use crate::exec::eval::{Scope, Stop};
use crate::exec::place::{WANTED, WANTED_BY_DDL};
use crate::exec::{Cx, Run};
use crate::family::{Family, Member, name_of, parent_of};
use crate::kept::{ENTRY, Kept, LONG_WORK};
use crate::names::{Held, Mode, Name};
use crate::catalog::ProgramKind;
use crate::programs::{self, Functions, conditions};
use crate::plan::{ExprKind, Origin, Output, Query};
use crate::session::{Session, unknown_statement};
use crate::table_locks::{TableLocks, definitions, everything};
use futures::future::BoxFuture;
use kv_store::{Counter, Isolation};
use bytes::Bytes;
use mysql_parser::ast::{self, SetItem, StatementKind as S};
use mysql_types::types::NOT_FIXED;
use crate::rows::Rows;
use std::sync::Arc;
use mysql_types::{Charset, Collation, Env, Error, Kind, Result, Row, Type, Value, value};

/// Where the numbers of rows without a key are counted, beside the AUTO_INCREMENT counters.
pub(crate) const HIDDEN: u64 = 1 << 32;

/// So often a statement begins again at most, for memory or for a turn.
const TRIES: u32 = 3;

type Params = [(Value, Type)];

/// A statement begins in the transaction. One of a stored function or a trigger reads what the statement
/// around it reads, also at READ COMMITTED.
pub(crate) fn begun(tx: &kv_store::Tx, nested: bool) -> kv_store::Savepoint {
    if nested { tx.savepoint() } else { tx.statement() }
}

impl Session {
    /// Run one statement and answer it. `text` is its own; `more`: another result follows.
    pub(crate) fn run<'s>(&'s mut self, s: &'s ast::Statement, text: Bytes, params: &'s Params, more: bool, sink: &'s mut dyn Sink) -> Deep<'s, Result<()>> {
        deep(async move {
            // (One that asks about the last statement's warnings is small.)
            self.anew.can = std::mem::take(&mut self.anew.has_text) && self.programs.nested.is_none() && !asks_about_the_last(&s.kind);
            let counts = (self.counts_before, self.counts_now);
            if !asks_about_the_last(&s.kind) {
                self.warnings = self.fresh_warnings();
                self.counts_before = std::mem::take(&mut self.counts_now);
            }
            let found = self.found_rows;
            self.text = (text.clone(), s.span.start);
            if !self.anew.can || self.anew.tries == 0 {
                self.count_statement(&s.kind);
            }
            let grown = self.grown.mark();
            let out = match self.check_lost(&s.kind) {
                Ok(()) => deep(self.dispatch(s, &text, params, more, sink)).await,
                Err(e) => Err(e),
            };
            // Whatever it was and however it ended: nothing of it stays with a connection that says nothing more.
            self.killer.lets_go().await;
            self.grown.back(grown);
            self.text = Default::default();
            self.transaction.in_use = None;
            // It isn't over: it begins once more, as if it had never begun.
            if self.anew.wanted.is_some() {
                (self.counts_before, self.counts_now) = counts;
                return out;
            }
            if keeps_found_rows(&s.kind) {
                self.found_rows = found;
            }
            if let Err(e) = &out {
                // A program's own statement noted it, and RESIGNAL passes one on.
                if !matches!(s.kind, S::Call { .. } | S::Signal { .. }) || !self.noted(e) {
                    self.note(e);
                }
                self.row_count = -1;
            } else {
                self.counts_now = self.counts();
            }
            out
        })
    }

    async fn dispatch(&mut self, s: &ast::Statement, text: &[u8], params: &Params, more: bool, sink: &mut dyn Sink) -> Result<()> {
        self.renew_rights().await?;
        let named = self.rights.allow(&s.kind, self.database.as_deref())?;
        // A program's statements have theirs while the CALL has its own.
        let around = std::mem::replace(&mut self.named, named);
        let out = self.run_allowed(s, text, params, more, sink).await;
        self.named = around;
        out
    }

    async fn run_allowed(&mut self, s: &ast::Statement, text: &[u8], params: &Params, more: bool, sink: &mut dyn Sink) -> Result<()> {
        if self.programs.nested.is_some() {
            if programs::steps::commits(&s.kind) {
                return Err(programs::ends_transaction());
            }
            // The statement around a function that only reads and computes can begin again; not after anything else.
            let quiet = match &s.kind {
                S::Query(q) => !matches!(&q.into, Some(ast::SelectInto::Vars(v)) if v.iter().any(|v| matches!(v, ast::IntoVar::User(_)))),
                S::Set(items) => items.iter().all(|i| matches!(i, SetItem::Variable { scope: None, base, name, .. } if self.programs.has(base.as_ref(), name))),
                _ => false,
            };
            if !quiet {
                self.killer.place().no_way_back();
            }
        }
        match &s.kind {
            S::Query(q) => match &q.into {
                None => apart(|| self.select(q, params, more, sink)).await,
                Some(into) => {
                    let n = apart(|| self.select_into(q, into, params)).await?;
                    self.row_count = n as i64;
                    sink.done(&Done { affected_rows: n, ..self.done(more) }).await
                }
            },
            S::Insert(_) | S::Update(_) | S::Delete(_) => {
                self.may_write()?;
                let done = apart(|| self.change(s, params, more)).await?;
                sink.done(&done).await
            }
            S::Do(list) => {
                // A text of comments alone is this too, of nothing.
                if !list.is_empty() {
                    apart(|| self.values(list, params)).await?;
                    self.found_rows = 1;
                }
                self.ok(more, sink).await
            }

            S::Begin { snapshot, access } => {
                self.commit().await?;
                self.locked.release_tables();
                self.transaction.begun = true;
                let next = self.transaction.next.1;
                self.transaction.read_only = access.map(|a| a == ast::Access::ReadOnly).or(next).unwrap_or(self.vars.on("transaction_read_only"));
                if *snapshot {
                    self.open_transaction()?;
                    self.transaction.tx.as_ref().expect("just opened").take_snapshot().map_err(from_store)?;
                }
                self.ok(more, sink).await
            }
            S::Commit(c) => {
                self.commit().await?;
                self.completed(c, more, sink).await
            }
            S::Rollback(c) => {
                self.roll_back().await?;
                self.completed(c, more, sink).await
            }
            S::Savepoint(name) => {
                self.open_transaction()?;
                // One of the same name goes; counted as if it stayed until the statement is over.
                self.rest.set(self.rest.bytes() + name.name.len() + ENTRY)?;
                let tx = self.transaction.tx.as_ref().expect("just opened");
                let (at, first) = (tx.savepoint(), !self.transaction.holds && !tx.has_writes() && tx.snapshot_at().is_none());
                let all = &mut self.transaction.savepoints;
                all.retain(|(n, ..)| !crate::catalog::same_name(n, &name.name));
                all.push((name.name.clone(), at, first));
                self.statement_ended(&Ok(())).await?;
                self.ok(more, sink).await
            }
            S::RollbackTo(name) | S::ReleaseSavepoint(name) => {
                let all = &mut self.transaction.savepoints;
                let Some(n) = all.iter().position(|(n, ..)| crate::catalog::same_name(n, &name.name)) else {
                    return Err(Error::new(1305, format!("SAVEPOINT {} does not exist", name.name)));
                };
                let (_, at, first) = all[n];
                if matches!(s.kind, S::RollbackTo(_)) {
                    all.truncate(n + 1);
                    if first {
                        self.begin_again().await?;
                        return self.ok(more, sink).await;
                    }
                    self.transaction.tx.as_ref().expect("a savepoint is in a transaction").rollback_to(at).map_err(from_store)?;
                } else {
                    all.truncate(n);
                }
                self.ok(more, sink).await
            }
            S::SetTransaction { scope, isolation, access } => {
                self.set_transaction(*scope, *isolation, *access)?;
                self.ok(more, sink).await
            }
            S::LockTables(list) => {
                apart(|| self.lock_tables(list)).await?;
                self.ok(more, sink).await
            }
            S::LockInstance | S::UnlockInstance => {
                self.may_change()?;
                self.lock_instance(matches!(s.kind, S::LockInstance)).await?;
                self.ok(more, sink).await
            }
            S::UnlockTables => {
                self.unlock_tables().await?;
                self.ok(more, sink).await
            }

            S::Set(items) => {
                let mut changes = Vec::new();
                for i in items {
                    apart(|| self.set(i, params, &mut changes)).await?;
                }
                self.tracked(&mut changes);
                let done = Done { changes, ..self.done(more) };
                self.row_count = 0;
                sink.done(&done).await
            }
            S::Use(name) => {
                self.use_database(&name.name).await?;
                let done = Done { changes: vec![Change::Schema(name.name.clone())], ..self.done(more) };
                self.row_count = 0;
                sink.done(&done).await
            }
            // The text sees nothing of a program that runs it.
            S::Prepare { .. } | S::Execute { .. } if !self.programs.dynamic => {
                self.programs.dynamic = true;
                let out = Box::pin(self.dispatch(s, text, params, more, sink)).await;
                self.programs.dynamic = false;
                out
            }
            S::Prepare { name, source } => {
                let text = match source {
                    ast::PrepareSource::Text(t) => t.clone(),
                    ast::PrepareSource::UserVar(v) => match self.user_vars.get(&v.name.to_lowercase()) {
                        Some((v, ty)) => value::text(v, ty, &mysql_types::Zone::utc()).unwrap_or_else(|| "NULL".into()).to_vec(),
                        None => b"NULL".to_vec(),
                    },
                };
                let (count, _) = apart(|| self.describe(&text)).await?;
                self.keep(Some(name.name.clone()), text, count)?;
                let done = Done { info: "Statement prepared".into(), ..self.done(more) };
                sink.done(&done).await
            }
            S::Execute { name, using } => {
                let id = self.named(&name.name).ok_or_else(|| unknown_statement(&name.name, "EXECUTE"))?;
                let params = using.iter().map(|v| {
                    let (value, ty) = self.user_vars.get(&v.name.to_lowercase()).cloned().filter(|(v, _)| !v.is_null()).unwrap_or((Value::Null, Type::new(Kind::Null)));
                    crate::api::Param { value, ty }
                }).collect();
                self.programs.using = Some(using.clone());
                let out = apart(|| self.run_prepared(id, params, "EXECUTE", sink)).await;
                self.programs.using = None;
                out
            }
            S::Deallocate(name) => {
                let id = self.named(&name.name).ok_or_else(|| unknown_statement(&name.name, "DEALLOCATE PREPARE"))?;
                self.close_prepared(id);
                self.ok(more, sink).await
            }
            S::Kill { query, id } => {
                if !crate::walk::is_plain(id) {
                    return Err(Error::unsupported("Usage of subqueries or stored function calls as part of this statement"));
                }
                let (v, ty) = apart(|| self.values(std::slice::from_ref(id), params)).await?.pop().expect("one value");
                // Any value is a number, and what isn't one is 0. The id is its last 32 bits.
                let n = if v.is_null() { 0 } else { mysql_types::cast::to_i64(&v, &ty, &mut self.env())? as u32 };
                self.engine.processes.kill(n, *query, &self.login, self.rights.has_one_of("CONNECTION_ADMIN, SUPER"))?;
                // It may have been its own: that one is told.
                if self.killer.check().is_err() {
                    return Err(crate::api::interrupted());
                }
                self.ok(more, sink).await
            }

            S::Show(show) => apart(|| self.show(show, params, more, sink)).await,
            S::Describe { table, column } => apart(|| self.describe_table(table, column.as_ref(), more, sink)).await,

            S::AlterTable(a) if crate::partitions::answers_rows(a) => {
                self.may_write()?;
                self.engine.is_open()?;
                self.commit().await?;
                apart(|| self.maintain_partitions(a, more, sink)).await
            }
            S::CreateDatabase { .. } | S::AlterDatabase { .. } | S::DropDatabase { .. } | S::CreateTable(_) | S::AlterTable(_)
            | S::DropTable { .. } | S::TruncateTable(_) | S::RenameTable(_) | S::CreateIndex(_) | S::DropIndex { .. }
            | S::CreateView(_) | S::AlterView(_) | S::DropView { .. } | S::CreateTrigger(_) | S::DropTrigger { .. }
            | S::CreateRoutine(_) | S::AlterRoutine { .. } | S::DropRoutine { .. } | S::CreateEvent(_) | S::AlterEvent(_)
            | S::DropEvent { .. } => {
                self.may_write()?;
                // DDL ends the transaction, whatever becomes of it. Of temporary tables it doesn't.
                let own = match &s.kind {
                    S::CreateTable(c) => c.temporary,
                    S::DropTable { temporary, .. } => *temporary,
                    _ => false,
                };
                let mut _writes = None;
                let mut _defines = None;
                if !own {
                    self.may_define(&s.kind)?;
                    self.engine.is_open()?;
                    self.commit().await?;
                    _defines = Some(self.lock_name(definitions(), Mode::Write).await?);
                    _writes = Some(self.lock_name(everything(), Mode::Write).await?);
                }
                let done = apart(|| self.define(s, text, params, more)).await?;
                self.defined(&s.kind).await?;
                self.row_count = done.affected_rows as i64;
                sink.done(&done).await
            }

            S::CreateUser(_) | S::AlterUser(_) | S::DropUser { .. } | S::RenameUser(_) | S::CreateRole { .. } | S::DropRole { .. }
            | S::SetRole(_) | S::SetDefaultRole { .. } | S::SetPassword(_) | S::Grant(_) | S::Revoke(_) => {
                if !matches!(s.kind, S::SetRole(_)) {
                    self.may_write()?;
                    self.engine.is_open()?;
                    self.commit().await?;
                }
                // On the heap, as all of the accounts' work: a statement's future is to stay small.
                Box::pin(self.change_accounts(&s.kind)).await?;
                self.ok(more, sink).await
            }
            S::Flush { what, .. } => {
                self.flush(what).await?;
                self.ok(more, sink).await
            }
            S::Unsupported(what) => Err(Error::unsupported(what)),
            S::LoadData(l) => {
                self.may_write()?;
                let done = apart(|| self.load_data(l, more, sink)).await?;
                sink.done(&done).await
            }
            S::Call { name, args } => apart(|| self.call(name, args, params, more, sink)).await,
            S::Handler(_) => Err(Error::unsupported("HANDLER")),
            S::Xa(_) => Err(Error::unsupported("XA")),
            S::Explain(e) => apart(|| self.explain(e, params, more, sink)).await,
            // The help tables are empty: the client says that nothing was found, and where to look.
            S::Help(_) => {
                let columns = [("source_category_name", 64), ("name", 64), ("is_it_category", 1)].map(|(n, w)| text_column(n, w));
                self.table(&columns, vec![], more, sink).await
            }
            S::TableMaintenance(m) => apart(|| self.maintain(m, more, sink)).await,
            S::Signal { resignal, condition, items } => {
                apart(|| self.signal(*resignal, condition.as_ref(), items, params)).await?;
                self.ok(more, sink).await
            }
            S::GetDiagnostics(g) => {
                apart(|| self.get_diagnostics(g, params)).await?;
                // Those it asked about aren't its own.
                sink.done(&Done { warnings: 0, ..self.done(more) }).await
            }
            // The parser takes these in a program's body alone, and there they are steps.
            S::Program(_) => Err(Error::unsupported("this statement outside a stored program")),
        }
    }

    async fn ok(&mut self, more: bool, sink: &mut dyn Sink) -> Result<()> {
        self.row_count = 0;
        sink.done(&self.done(more)).await
    }

    /// After COMMIT and ROLLBACK: `AND CHAIN` begins the next at once.
    async fn completed(&mut self, c: &ast::Completion, more: bool, sink: &mut dyn Sink) -> Result<()> {
        self.transaction.begun = c.chain == Some(true);
        if c.release == Some(true) {
            self.killer.kill_connection();
        }
        self.ok(more, sink).await
    }

    // -- binding

    /// [`Session::information`], which binds its own queries in turn, on a stack of its own.
    #[inline(never)]
    fn informed<'s>(&'s mut self, n: &'s Name, q: (&'s ast::Query, &'s Params)) -> Deep<'s, Result<Relation>> {
        deep(self.information(n, Some(q)))
    }

    /// Bind, loading what is named until all of it is there. Its names are locked in `mode` until
    /// the transaction ends.
    pub(crate) async fn bind(&mut self, env: &Env, params: &Params, mode: Mode, what: What<'_>) -> Result<Meant> {
        self.bind_with(env, params, mode, what, Relations::new()).await
    }

    async fn bind_with(&mut self, env: &Env, params: &Params, mode: Mode, what: What<'_>, mut relations: Relations) -> Result<Meant> {
        let reader = Reader { rights: self.rights.clone(), known: self.accounts.clone(), asker: self.explaining.then(|| self.rights.clone()) };
        let mut functions = Functions::new();
        // A table's rules and a view are the same whoever uses them.
        let own = matches!(what, What::Rules(_) | What::View(..) | What::Updatable(_));
        // Nor does LOCK TABLES say anything of what one is made of: `SHOW FIELDS FROM v` with `v` locked.
        let unlocked = TableLocks::default();
        let grown = self.grown.mark();
        let lets_go = matches!(self.level_now()?, Isolation::ReadCommitted | Isolation::ReadUncommitted);
        let (looks, mut looked) = (Arc::new(crate::planner::Looks::new(matches!(what, What::Query(_) | What::Values(..)), lets_go)), false);
        let (mut assigns, mut anew, mut opens) = (false, false, false);
        let engine = self.engine.clone();
        let (mut waits, mut since) = (engine.turns.line.middle(), None);
        let writes = !self.loading && (matches!(what, What::Insert(_) | What::Update(_) | What::Delete(_)) || env.writing && matches!(what, What::Query(_)));
        let mut behind = crate::bind::numbering::Behind::default();
        loop {
            if writes {
                self.look_behind(&mut behind, &functions, &relations).await?;
            }
            for ranges in looks.wanted() {
                let rows = self.engine.catalog.look(&ranges).await?;
                looks.found(ranges, rows);
            }
            self.grown.again(grown);
            if self.text.0.len() > LONG_WORK {
                crate::exec::turns::hand_on();
            }
            let mut no_room = None;
            let missing = {
                let vars = &self.vars;
                let accounts = &self.accounts.settings;
                let system = |scope, name: &str| match name.to_ascii_lowercase().as_str() {
                    name if crate::access::is_setting(name) && scope != Some(ast::Scope::Session) => Ok(accounts.value(name)),
                    "warning_count" => Ok(count(self.counts_before.0)),
                    "error_count" => Ok(count(self.counts_before.1)),
                    "last_insert_id" | "identity" => Ok(count(self.last_insert_id)),
                    "pseudo_thread_id" => Ok(count(self.login.connection_id as u64)),
                    _ => vars.value(scope, name),
                };
                let settings = Settings {
                    env,
                    reader: &reader,
                    database: self.database.as_deref(),
                    text: (&self.text.0, self.text.1),
                    said: self.said || self.programs.locals().is_some(),
                    only_full_group_by: vars.has_mode("ONLY_FULL_GROUP_BY"),
                    user_vars: &self.user_vars,
                    behind: writes.then_some(&behind),
                    prepared_vars: self.prepared_vars.as_deref().filter(|_| self.executes != PREPARE),
                    executes: self.executes,
                    // (A function may give one a value, and so may a trigger: of any table that a change names. A
                    // cascade fires none. Whatever is still unknown is bound once more.)
                    given: !assigns && functions.is_empty() && (matches!(what, What::Query(_) | What::Values(..)) || !relations.values().flatten().any(|r| matches!(&**r, Relation::Table(t) if !t.triggers.is_empty()))),
                    system: &system,
                    locked: if own { &unlocked } else { &self.locked },
                    temporary: &self.temporary,
                    locals: if own { None } else { self.programs.locals() },
                    functions: &functions,
                    user: None,
                    grown: &self.grown,
                    looks: &looks,
                };
                let mut b = Binder::new(settings, &relations, params);
                b.rows_before = self.rows_before as usize;
                b.anew = anew;
                if opens {
                    b.open();
                }
                // (Whatever becomes of the text: see `bounds`.)
                let bound = crate::bounds::bounded(&self.grown, &env.work, self.engine.work.options(), || roomy(self.text.0.len(), || what.bind(&mut b)));
                match bound.unwrap_or_else(|e| Err(Fail::Error(e))) {
                    // The variables it gives a value aren't what they were.
                    Ok(_) if b.assigns && !assigns => {
                        assigns = true;
                        vec![]
                    }
                    Ok(_) if b.opens && !opens => {
                        opens = true;
                        vec![]
                    }
                    Ok(_) if b.timed && b.unfit && !anew => {
                        anew = true;
                        vec![]
                    }
                    // It is planned once more with what it wanted to know.
                    Ok(_) if !looked && !looks.wanted().is_empty() => {
                        looked = true;
                        vec![]
                    }
                    Ok(out) => {
                        if self.executes == PREPARE {
                            self.described = std::mem::take(&mut b.described);
                            self.described_vars = std::mem::take(&mut b.vars);
                        }
                        let notes = std::mem::take(&mut b.notes);
                        let locks = b.locks;
                        drop(b);
                        self.transaction.holds |= locks && self.executes != PREPARE;
                        if !own && !functions.is_empty() {
                            self.may_call(functions.keys()).await?;
                        }
                        if !matches!(what, What::Rules(_)) {
                            self.programs.bound(&relations, &functions, !matches!(what, What::Query(_) | What::Values(..)));
                        }
                        for (code, message) in notes.into_values() {
                            self.warnings.warn(code, message);
                        }
                        return Ok(out);
                    }
                    Err(Fail::Error(e)) if e.code == 1041 => {
                        no_room = Some(e);
                        vec![]
                    }
                    // (Nor what they are now decides whether it is right.)
                    Err(Fail::Error(_)) if !assigns && self.text.0.windows(2).any(|w| w == b":=") => {
                        assigns = true;
                        vec![]
                    }
                    Err(Fail::Error(e)) => return Err(e),
                    Err(Fail::Open(_)) => return Err(crate::bind::unbound(self.executes)),
                    Err(Fail::Missing(names)) => names,
                }
            };
            // In what a trigger does, say: the statement that fired it can't begin again. It waits as long as for a row, and
            // is bound once more: that shows nowhere.
            if let Some(e) = no_room {
                self.grown.again(grown);
                self.waits_where_it_is(&mut waits, *since.get_or_insert_with(std::time::Instant::now), e).await?;
                continue;
            }
            // (Somebody may have locked a name, for as long as they like.)
            if !missing.is_empty() {
                waits.leaves();
                // (Nor is that a wait for memory.)
                since = None;
            }
            for n in missing {
                if crate::catalog::programs::is_function(&n.name) {
                    let found = self.load_routine(&n.name, ProgramKind::Function).await?;
                    functions.insert(n.name, found);
                    continue;
                }
                let found = match what {
                    // (In a stored program a name may be a variable, not a column.)
                    What::Query(q) if crate::info::is_system(&n.name.schema) && self.programs.locals().is_none() => Some(Arc::new(self.informed(&n.name, (q, params)).await?)),
                    // (What it asks for is looked up in a query that has them: copied for that alone.)
                    What::Values(q, list) if crate::info::is_system(&n.name.schema) && self.programs.locals().is_none() => {
                        let whole = with_items(q, list);
                        Some(Arc::new(self.informed(&n.name, (&whole, params)).await?))
                    }
                    // What a view is doesn't depend on rows; and the rows of COLUMNS depend on every view.
                    What::View(..) | What::Updatable(_) if crate::info::is_system(&n.name.schema) => Some(Arc::new(crate::info::shape(&n.name)?)),
                    _ => self.load(&n.name, mode, n.shared).await?,
                };
                if let (Some(at), true) = (self.transaction.reads_at(), found.is_some()) {
                    self.engine.catalog.seen_since(&n.name, at)?;
                }
                relations.insert(n, found);
            }
        }
    }

    /// A relation, its name locked. 1049 when its database isn't there. The session's temporary table
    /// goes before another of its name, unless that one is meant (`shared`).
    pub(crate) async fn load(&mut self, n: &Name, mode: Mode, shared: bool) -> Result<Option<Arc<Relation>>> {
        if crate::info::is_system(&n.schema) {
            return self.information(n, None).await.map(|r| Some(Arc::new(r)));
        }
        if n.schema.eq_ignore_ascii_case("sys") {
            return Err(Error::unsupported(format!("the table {}.{}", n.schema, n.name)));
        }
        if let Some(t) = self.temporary.get(n).filter(|_| !shared) {
            return Ok(Some(t.clone()));
        }
        if self.locked.covers(n) {
            return self.engine.catalog.relation(&n.schema, &n.name).await;
        }
        if mode == Mode::Write && !self.transaction.has(&everything(), Mode::Write) {
            let writes = self.lock_name(everything(), Mode::Write).await?;
            self.transaction.names.push(writes.for_transaction());
        }
        // A transaction of a million statements on one table has one lock on it.
        let held = if self.transaction.has(n, mode) { None } else { Some(self.lock_name(n.clone(), mode).await?) };
        let found = self.engine.catalog.relation(&n.schema, &n.name).await?;
        if found.is_none() && self.engine.catalog.schema(&n.schema).await?.is_none() {
            return Err(crate::session::unknown_database(&n.schema));
        }
        self.transaction.names.extend(held.map(Held::for_transaction));
        Ok(found)
    }

    /// Values of expressions beside no table: SET, DO, KILL.
    pub(crate) async fn values(&mut self, list: &[ast::Expr], params: &Params) -> Result<Vec<(Value, Type)>> {
        if let [e] = list && let Some(v) = self.alone(e, params).await? {
            return Ok(vec![v]);
        }
        let select = ast::Select {
            hints: vec![], options: Default::default(), items: vec![], from: vec![], filter: None, group_by: vec![], rollup: false,
            having: None, windows: vec![], span: Default::default(),
        };
        let q = ast::Query { with: None, body: ast::QueryBody::Select(Box::new(select)), order_by: vec![], limit: None, locking: vec![], into: None, span: Default::default() };
        let locks = self.programs.nested.as_ref().is_none_or(|n| n.locks);
        // (A program's step may be where this is asked, and a function's call in it the next one.)
        let (mut rows, columns) = deep(self.small_query_as(What::Values(&q, list), params, Relations::new(), usize::MAX, locks)).await?;
        let row = rows.pop().expect("a query of no table has a row");
        Ok(row.into_iter().zip(columns.into_iter().map(|c| c.ty)).collect())
    }

    /// The value of an expression for a program's variable, a parameter, or what a function returns.
    pub(crate) async fn value_kept(&mut self, e: &ast::Expr, params: &Params) -> Result<(Value, Type)> {
        self.storing = true;
        let v = self.values(std::slice::from_ref(e), params).await;
        self.storing = false;
        Ok(v?.pop().expect("one value"))
    }

    /// The value of an expression that needs neither a transaction nor anything to wait for, as most in
    /// a program's steps are. `None`: it is to be asked as a query.
    pub(crate) async fn alone(&mut self, e: &ast::Expr, params: &Params) -> Result<Option<(Value, Type)>> {
        let _bound = self.grown.until_dropped();
        let mut env = self.env();
        let e = match self.bind(&env, params, Mode::Use, What::Alone(e)).await {
            Ok(Meant::Alone(Some(e))) => e,
            // It would only take as long once more.
            Err(e) if matches!(e.code, 1041 | 1053 | 1317 | 1927 | 3024) => return Err(e),
            // The query says what is wrong with one that can't be bound.
            _ => return Ok(None),
        };
        let waits = |e: &crate::plan::Expr| matches!(e.kind, ExprKind::AssignUserVar(..) | ExprKind::UserLock(..) | ExprKind::Stored(..));
        if e.any(&mut { waits }) {
            return Ok(None);
        }
        // (A program's loop may be of nothing but long calls.)
        let place = self.killer.place();
        if place.is_long() {
            place.take_turn(&self.engine.turns, self.engine.work.turns(), &self.killer).await?;
        }
        let mut scope = Scope { env: &mut env, user_vars: &mut self.user_vars, outer: &[], answers: &[], subqueries: &[], searches: &Default::default(), done: &mut Vec::new(), met: 0, shows: false };
        let out = scope.eval(&e, &[]);
        self.keep_env(env);
        match out {
            Ok(v) => Ok(Some((v, e.ty))),
            Err(Stop::Failed(e)) => Err(e),
            Err(_) => Ok(None),
        }
    }

    /// The rows of a query over relations that are at hand.
    pub(crate) async fn all_rows(&mut self, q: &ast::Query, relations: Relations) -> Result<Vec<Row>> {
        self.small_query(q, &[], relations, usize::MAX).await.map(|(rows, _)| rows)
    }

    /// The rows of a query, in memory. It stops reading once it has `enough`.
    pub(crate) async fn small_query(&mut self, q: &ast::Query, params: &Params, relations: Relations, enough: usize) -> Result<(Vec<Row>, Vec<Output>)> {
        self.small_query_as(What::Query(q), params, relations, enough, false).await
    }

    /// `sets`: for SET, DO, and what a procedure computes, whose reads aren't a SELECT's: they lock the rows,
    /// shared and at every level, and take no snapshot. In a function or a trigger it is as the statement around
    /// it reads.
    async fn small_query_as(&mut self, q: What<'_>, params: &Params, relations: Relations, enough: usize, sets: bool) -> Result<(Vec<Row>, Vec<Output>)> {
        // It may be a part of a statement that has a place already.
        if self.programs.nested.is_some() || self.killer.place().is_taken() {
            let mut env = self.env();
            let out = self.small_query_with(q, params, relations, enough, sets, &mut env).await;
            self.keep_env(env);
            self.statement_ended(&out).await?;
            return out;
        }
        let (mut tries, counted, said) = (0, self.tally.used(), self.warnings.clone());
        let out = loop {
            self.takes_place();
            let mut env = self.env();
            let out = self.small_query_with(q, params, relations.clone(), enough, sets, &mut env).await;
            self.killer.lets_go().await;
            let Some(wanted) = self.may_begin_again(&out, tries) else {
                self.keep_env(env);
                break out;
            };
            tries += 1;
            self.tally.back_to(counted);
            let ready = self.start_over(&out, wanted, tries).await;
            self.warnings = said.clone();
            if let Err(e) = ready {
                break Err(e);
            }
        };
        self.leaves_place();
        self.statement_ended(&out).await?;
        out
    }

    async fn small_query_with(&mut self, what: What<'_>, params: &Params, relations: Relations, enough: usize, sets: bool, env: &mut Env) -> Result<(Vec<Row>, Vec<Output>)> {
        if let What::Query(q) = what && q.locking.iter().any(|l| l.strength == ast::LockStrength::Update) {
            self.may_write()?;
        }
        let _bound = self.grown.until_dropped();
        let plan = self.bind_with(env, params, Mode::Use, what, relations).await?.query();
        self.open_transaction()?;
        let mut inner = self.inside(env, false);
        let nested = self.programs.nested.is_some();
        let tx = self.transaction.tx.as_deref().expect("just opened");
        let start = begun(tx, nested);
        let mut cx = Cx::new(tx, env, &mut self.user_vars, &self.killer, &self.engine);
        cx.locks = Some(&mut self.user_locks);
        cx.lock_reads = self.transaction.begun && tx.isolation() == Isolation::Serializable || sets;
        Session::reads_as(&mut inner, cx.lock_reads);
        cx.max_recursion = self.vars.number("cte_max_recursion_depth");
        cx.inner = inner.as_deref_mut();
        // Rows it locked stay so: the transaction isn't to be forgotten.
        self.transaction.holds |= cx.lock_reads && !self.transaction.names.is_empty();
        let rows = match plan.counts {
            None => cx.first(&plan, enough).await.map(|r| (r.0, None)),
            Some((skip, limit)) => cx.counted(&plan, skip, limit.min(enough as u64)).await.map(|(rows, all)| (rows, Some(all))),
        };
        let rows = undone(tx, start, rows);
        self.outside(inner);
        let (rows, all) = rows?;
        self.found_rows = all.unwrap_or(self.found_rows);
        Ok((rows, plan.columns))
    }

    /// `SELECT … INTO`: how many rows there were, one or none.
    async fn select_into(&mut self, q: &ast::Query, into: &ast::SelectInto, params: &Params) -> Result<u64> {
        let ast::SelectInto::Vars(vars) = into else { return Err(Error::unsupported("SELECT ... INTO OUTFILE and DUMPFILE")) };
        // (What rows are looked for by isn't stored.)
        self.storing = matches!(&q.body, ast::QueryBody::Select(s) if s.from.is_empty()) && vars.iter().any(|v| matches!(v, ast::IntoVar::Local(_)));
        let before = self.found_rows;
        let found = self.small_query(q, params, Relations::new(), 2).await;
        self.storing = false;
        let (mut rows, columns) = found?;
        if columns.len() != vars.len() {
            return Err(Error::new(1222, "The used SELECT statements have a different number of columns"));
        }
        let many = rows.len() > 1;
        rows.truncate(1);
        if many {
            self.found_rows = before;
        } else if !crate::bind::counts(&q.body) {
            self.found_rows = rows.len() as u64;
        }
        let Some(row) = rows.pop() else {
            self.warnings.warn(1329, conditions::NO_DATA);
            return Ok(0);
        };
        for ((var, v), o) in vars.iter().zip(row).zip(columns) {
            self.give(var, v, o.ty)?;
        }
        // The first is there all the same, and FOUND_ROWS() is what it was.
        if many {
            return Err(Error::new(1172, "Result consisted of more than one row"));
        }
        Ok(1)
    }

    /// Give a variable of either kind a value.
    pub(crate) fn give(&mut self, var: &ast::IntoVar, v: Value, ty: Type) -> Result<()> {
        match var {
            ast::IntoVar::User(name) => {
                let kept = kept_type(v, ty, &self.env());
                self.user_vars.insert(name.name.to_lowercase(), kept)
            }
            ast::IntoVar::Local(name) => self.assign(None, name, &v, &ty),
        }
    }

    // -- queries

    pub(crate) async fn select(&mut self, q: &ast::Query, params: &Params, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let mut env = self.env();
        let limit = self.anew.limit.take().or_else(|| self.time_limit(q));
        let (mut tries, counted) = (self.anew.tries, self.tally.used());
        let out = loop {
            self.takes_place();
            let out = self.select_with(q, params, &mut env, &mut *sink).await;
            self.killer.lets_go().await;
            let Some(wanted) = self.may_begin_again(&out, tries) else { break out };
            env = self.env();
            tries += 1;
            self.tally.back_to(counted);
            if self.anew.can && let Err(e) = out {
                self.anew.limit = limit;
                return Err(self.back_to_text(e, wanted, tries).await);
            }
            if let Err(e) = self.start_over(&out, wanted, tries).await {
                break Err(e);
            }
        };
        drop(limit);
        self.keep_env(env);
        self.leaves_place();
        let ended = self.statement_ended(&out).await;
        // First: a row the statement failed on may be lost.
        ended?;
        self.found_rows = out?;
        self.row_count = -1;
        sink.done(&self.done(more)).await
    }

    // -- its place in the memory ([`crate::exec::place`]). Statements of a function or a trigger are in that of the
    // one around them.

    fn takes_place(&mut self) {
        if self.programs.nested.is_none() {
            self.killer.place().begin(self.keeps_locks(), &self.engine.held);
        }
    }

    pub(crate) fn leaves_place(&mut self) {
        if self.programs.nested.is_none() {
            self.killer.place().over();
        }
    }

    /// [`crate::exec::place::Place::begins_again`], and it hasn't too often.
    fn may_begin_again<T>(&self, out: &Result<T>, tries: u32) -> Option<usize> {
        let short = matches!(out, Err(e) if e.code == 1041);
        if short && tries < TRIES && self.programs.nested.is_none() { self.killer.place().begins_again() } else { None }
    }

    /// Back to where the statement began, holding nothing, until there is a larger place for it: twice what it
    /// wanted, then most of the memory, and then all there is beside what sessions and transactions hold.
    async fn start_over<T>(&mut self, out: &Result<T>, wanted: usize, tries: u32) -> Result<()> {
        if let Err(why) = out {
            self.undone_all(why, tries).await?;
        }
        self.place_for(wanted, tries).await
    }

    /// The same for a statement whose text is at hand: whoever has that goes on ([`crate::session::Anew`]), when nothing is
    /// there of the statement any more, its tree neither. `why` is for nobody then; an error of undoing is one.
    async fn back_to_text(&mut self, why: Error, wanted: usize, tries: u32) -> Error {
        if let Err(e) = self.undone_all(&why, tries).await {
            self.leaves_place();
            return e;
        }
        (self.anew.wanted, self.anew.tries) = (Some(wanted), tries);
        why
    }

    /// Nothing of the statement is there any more, but for its tree. It begins again for the `tries`th time.
    async fn undone_all(&mut self, why: &Error, tries: u32) -> Result<()> {
        // What SET TRANSACTION said of the next transaction holds for this one until it is through.
        let next = self.transaction.tx.as_ref().map(|t| (Some(t.isolation()), Some(self.transaction.read_only)));
        self.statement_ended(&Err::<(), _>(why.clone())).await?;
        self.warnings = self.fresh_warnings();
        self.killer.place().begins_anew(tries == TRIES);
        self.killer.place().end();
        if let (Some(next), None) = (next, &self.transaction.tx) {
            self.transaction.next = next;
        }
        Ok(())
    }

    /// Wait for a place for `wanted` in all, and for a turn if it needs one.
    pub(crate) async fn place_for(&mut self, wanted: usize, tries: u32) -> Result<()> {
        // The memory first: whoever has a turn runs, and waits for nobody.
        if wanted > 0 {
            self.larger_place(wanted.saturating_sub(self.killer.place().has()).max(1), tries).await?;
        }
        let place = self.killer.place();
        if place.is_long() && !place.take_turn(&self.engine.turns, self.engine.work.turns(), &self.killer).await? && !place.goes_without() {
            return Err(Error::new(1041, "Out of resources: too many statements are in long function calls at once"));
        }
        Ok(())
    }

    /// Whether it has waited `long` enough for a place, as somebody waits for a lock that its transaction has now: a row's, or a table's
    /// or another name. (What the session keeps beyond the transaction, LOCK TABLES' and GET_LOCK's, isn't let go by whoever is refused,
    /// and may be wanted all the time.)
    fn is_wanted(&self, long: std::time::Duration) -> bool {
        let me = self.login.connection_id;
        let has_locks = self.killer.place().has_locks();
        long > if has_locks { WANTED } else { WANTED_BY_DDL }
            && (self.engine.names.is_wanted(me) || self.transaction.tx.as_ref().is_some_and(|tx| tx.is_wanted()))
    }

    /// A place for more than `wanted` beside what it holds: 1041 if there can't be one, or not in time.
    pub(crate) async fn larger_place(&self, wanted: usize, tries: u32) -> Result<()> {
        let place = self.killer.place();
        let Some(room) = self.killer.room(&self.engine) else { return Ok(()) };
        let hold = room.hold();
        // What there is beside what sessions and transactions hold. (The two aren't counted at one moment, and a
        // transaction may end.)
        let mut looks = 0;
        let all = loop {
            let (most, held) = hold.of_database();
            let others = held.saturating_sub(self.engine.held.load(std::sync::atomic::Ordering::Relaxed));
            let all = most.saturating_sub(others + place.has());
            if all > wanted {
                break all;
            }
            // (A session keeps some bytes, also when nobody else is there.)
            let never = most.saturating_sub(place.has()) <= wanted;
            if never || looks == 10 {
                return Err(match never || others < budget::line::LEAST {
                    true => Error::new(1041, format!("Out of memory: the statement is too large for the {} MB that this database may have", most >> 20)),
                    false => crate::kept::no_memory(budget::Full::Database),
                });
            }
            looks += 1;
            self.killer.wait(crate::MEMORY, std::pin::pin!(tokio::time::sleep(std::time::Duration::from_millis(50)))).await?;
        };
        let statements = || self.engine.held.load(std::sync::atomic::Ordering::Relaxed);
        let line = &self.engine.turns.line;
        let refused = budget::line::Refused { wanted, text: place.holds(), again: tries > 1, all, in_use: hold.spare_in_use() };
        let n = line.asks(refused, &hold, statements());
        let began = std::time::Instant::now();
        let until = tokio::time::Instant::now() + place.patience_left();
        // (In the line until what it got is counted as its own.)
        let waits = line.queue(place.holds(), n);
        let got = async {
            let mut got = std::pin::pin!(hold.wait_for_place(n, until));
            loop {
                match tokio::time::timeout(budget::line::NEXT, &mut got).await {
                    Ok(got) => return got,
                    Err(_) => {
                        if waits.goes(&hold, statements(), std::time::Instant::now()) {
                            return Err(budget::Full::Database);
                        }
                        // Now or not at all: whose room is lacking is said there.
                        if self.is_wanted(began.elapsed()) {
                            return hold.wait_for_place(n, tokio::time::Instant::now()).await;
                        }
                    }
                }
            }
        };
        let got = self.killer.wait(crate::MEMORY, std::pin::pin!(got)).await?;
        place.has_waited(began.elapsed());
        place.keep(got.map_err(crate::kept::no_memory)?, &self.engine.held);
        Ok(())
    }

    /// `max_execution_time`, or the query's own hint: for a SELECT of a client's, not of a program.
    fn time_limit(&self, q: &ast::Query) -> Option<crate::api::TimeLimit> {
        let own = match &q.body {
            ast::QueryBody::Select(s) => s.hints.iter().find_map(|h| if let ast::Hint::MaxExecutionTime(ms) = h { Some(*ms) } else { None }),
            _ => None,
        };
        let ms = own.unwrap_or_else(|| self.vars.number("max_execution_time"));
        (ms > 0 && self.programs.nested.is_none()).then(|| self.killer.limit(std::time::Duration::from_millis(ms)))
    }

    async fn select_with(&mut self, q: &ast::Query, params: &Params, env: &mut Env, sink: &mut dyn Sink) -> Result<u64> {
        if q.locking.iter().any(|l| l.strength == ast::LockStrength::Update) {
            self.may_write()?;
        }
        let _bound = self.grown.until_dropped();
        let plan = self.bind(env, params, Mode::Use, What::Query(q)).await?.query();
        let (skip, limit) = plan.counts.unwrap_or((0, u64::MAX));
        let mut window = Window { skip, limit, count_all: plan.counts.is_some() };
        self.open_transaction()?;
        // It is for a SELECT that has no LIMIT of its own.
        if q.limit.is_none() {
            window.limit = self.vars.number("sql_select_limit");
        }
        let results = self.vars.results();
        let columns = columns(&plan, results);
        let mut inner = self.inside(env, false);
        let (nested, alone) = (self.programs.nested.is_some(), self.ends_itself());
        let tx = self.transaction.tx.as_deref().expect("just opened");
        let mut cx = Cx::new(tx, env, &mut self.user_vars, &self.killer, &self.engine);
        cx.locks = Some(&mut self.user_locks);
        cx.naps = matches!(&q.body, ast::QueryBody::Select(s) if s.from.is_empty());
        cx.lock_reads = self.transaction.begun && tx.isolation() == Isolation::Serializable;
        Session::reads_as(&mut inner, cx.lock_reads);
        cx.max_recursion = self.vars.number("cte_max_recursion_depth");
        cx.inner = inner.as_deref_mut();
        let start = begun(tx, nested);
        let out = deep(send_rows(&mut cx, &plan, &columns, results.map(|c| c.charset()), window, alone, sink)).await;
        let out = undone(tx, start, out);
        self.outside(inner);
        out
    }

    /// What PREPARE answers: how many parameters, and the columns.
    pub(crate) async fn describe(&mut self, text: &[u8]) -> Result<(u32, Vec<Column>)> {
        self.described.clear();
        self.described_vars.clear();
        let mut tree = Kept::of(&self.engine, &self.killer);
        let parsed = self.parsed(text.len(), &mut tree, |mode, tree| crate::kept::parse(text, mode, tree)).await?.map_err(crate::error::from_parser)?;
        let _planned = self.grown.planned(tree.plan());
        // PREPARE has a text of its own around this.
        let around = std::mem::take(&mut self.text);
        let mut copy = Kept::of(&self.engine, &self.killer);
        if matches!(parsed.statement.kind, S::Query(_)) {
            let own = parsed.statement.span.of(text);
            if let Err(e) = self.count_text(&mut copy, own.len()).await {
                self.text = around;
                return Err(e);
            }
            self.text = (Bytes::copy_from_slice(own), parsed.statement.span.start);
        }
        let out = owning(parsed.height, self.described(parsed)).await;
        self.text = around;
        self.has_room_enough();
        out
    }

    async fn described(&mut self, parsed: mysql_parser::Parsed) -> Result<(u32, Vec<Column>)> {
        if parsed.next.is_some() {
            return Err(Error::new(1064, "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near ';' at line 1"));
        }
        if matches!(parsed.statement.kind, S::Prepare { .. } | S::Execute { .. } | S::Deallocate(_)) {
            return Err(Error::new(1295, "This command is not supported in the prepared statement protocol yet"));
        }
        self.renew_rights().await?;
        self.rights.allow(&parsed.statement.kind, self.database.as_deref())?;
        let mut columns = vec![];
        // What a change's parameters are, and what is wrong with it whatever they will be.
        let change = match &parsed.statement.kind {
            S::Insert(i) => Some(What::Insert(i)),
            S::Update(u) => Some(What::Update(u)),
            S::Delete(d) => Some(What::Delete(d)),
            // (`CREATE TABLE … SELECT IFNULL(b, ?)`: who isn't told that b is a BIGINT sends a double, and the new column is one.)
            S::CreateTable(c) => c.query.as_ref().map(|q| What::Query(q)),
            _ => None,
        };
        if let Some(what) = change {
            let env = self.env();
            let (grown, warned) = (self.grown.mark(), self.warnings.clone());
            let around = std::mem::replace(&mut self.executes, PREPARE);
            let bound = self.bind(&env, &[], Mode::Use, what).await.map(drop);
            self.executes = around;
            self.grown.back(grown);
            self.warnings = warned;
            self.statement_ended(&bound).await?;
            match bound {
                Err(e) if is_of_the_text(&e) => return Err(e),
                Err(_) => self.described.clear(),
                Ok(()) => {}
            }
        }
        if let S::Query(q) = &parsed.statement.kind {
            let env = self.env();
            let grown = self.grown.mark();
            let around = std::mem::replace(&mut self.executes, PREPARE);
            let plan = self.bind(&env, &[], Mode::Use, What::Query(q)).await;
            self.executes = around;
            self.grown.back(grown);
            // The definitions it looked at are nobody's again: each run looks anew.
            self.statement_ended(&plan).await?;
            columns = self::columns(&plan?.query(), self.vars.results());
        }
        Ok((parsed.params, columns))
    }

    // -- changes

    async fn change(&mut self, s: &ast::Statement, params: &Params, more: bool) -> Result<Done> {
        let mut env = self.env();
        env.writing = true;
        let listed = match &s.kind {
            S::Insert(i) => match i.source {
                ast::InsertSource::Listed { span, .. } => Some((i, span)),
                _ => None,
            },
            _ => None,
        };
        let (mut tries, counted) = (self.anew.tries, self.tally.used());
        let out = loop {
            self.takes_place();
            let out = match listed {
                Some((i, span)) => apart(|| self.insert_listed(i, span, params, &mut env)).await,
                None => apart(|| self.change_with(s, params, &mut env)).await,
            };
            self.killer.lets_go().await;
            let Some(wanted) = self.may_begin_again(&out, tries) else { break out };
            env = self.env();
            env.writing = true;
            tries += 1;
            self.tally.back_to(counted);
            if self.anew.can && let Err(e) = out {
                return Err(self.back_to_text(e, wanted, tries).await);
            }
            if let Err(e) = self.start_over(&out, wanted, tries).await {
                break Err(e);
            }
        };
        // `ON DUPLICATE KEY UPDATE id = LAST_INSERT_ID(id)`
        let said = env.set_last_insert_id;
        self.keep_env(env);
        self.leaves_place();
        self.statement_ended(&out).await?;
        let c = out?;
        self.row_count = c.affected as i64;
        if let Some(id) = c.made_id {
            self.last_insert_id = id;
        }
        let warnings = self.warnings.count;
        let info = match &s.kind {
            S::Update(_) => format!("Rows matched: {}  Changed: {}  Warnings: {warnings}", c.found, c.changed),
            // However many of them went in.
            S::Insert(i) if !matches!(&i.source, ast::InsertSource::Values(rows) if rows.len() == 1) => {
                format!("Records: {}  Duplicates: {}  Warnings: {warnings}", c.found, c.duplicates)
            }
            _ => String::new(),
        };
        let affected = match s.kind {
            S::Update(_) if self.login.options.found_rows => c.found,
            _ if self.login.options.found_rows => c.affected + c.left,
            _ => c.affected,
        };
        Ok(Done { affected_rows: affected, last_insert_id: c.made_id.or(said).or(c.given_id.filter(|_| c.affected > 0)).unwrap_or(0), info, ..self.done(more) })
    }

    /// Bind it and run it in the transaction; undo all of it when it fails.
    pub(crate) async fn change_with(&mut self, s: &ast::Statement, params: &Params, env: &mut Env) -> Result<Changed> {
        let what = match &s.kind {
            S::Insert(i) => What::Insert(i),
            S::Update(u) => What::Update(u),
            S::Delete(d) => What::Delete(d),
            _ => unreachable!("a statement that changes rows"),
        };
        env.writing = match &s.kind {
            S::Insert(i) => !i.ignore,
            S::Update(u) => !u.ignore,
            S::Delete(d) => !d.ignore,
            _ => true,
        };
        // (A long INSERT and a file come in many pieces.)
        let _bound = self.grown.until_dropped();
        let meant = self.bind(env, params, Mode::Write, what).await?;
        let tables = match &meant {
            Meant::Insert(i) => vec![i.table.clone()],
            Meant::Target(t) => t.tables.iter().map(|t| t.table.clone()).collect(),
            _ => unreachable!("bound as what it is"),
        };
        self.programs.may_change(&tables)?;
        // A transaction that has written goes on, and what is in temporary tables goes with them.
        let temporary = !self.temporary.is_empty() && tables.iter().all(|t| self.temporary.table(&name_of(t)).is_some_and(|own| own.id == t.id));
        if let Err(e) = self.engine.is_open()
            && !temporary
            && !(self.transaction.stored && self.transaction.tx.as_ref().is_some_and(|t| t.has_writes()))
        {
            return Err(e);
        }
        if !matches!(s.kind, S::Delete(_)) {
            self.engine.has_room(tables.first().map_or("", |t| &t.name))?;
        }
        let family = deep(self.family(env, tables)).await?;
        let mut counters = (None, None);
        if let Meant::Insert(i) = &meant {
            let id = i.table.id as u64;
            if i.table.auto_increment().is_some() {
                counters.0 = Some(self.counter(id).await?);
            }
            if i.table.clustered().kind == crate::catalog::IndexKind::Hidden {
                counters.1 = Some(self.counter(id | HIDDEN).await?);
            }
        }
        // UPDATE may give a row a number too.
        let mut numbered = Vec::new();
        if let Meant::Target(t) = &meant {
            for (n, c) in t.tables.iter().enumerate() {
                let set = |at| family.members[&c.table.id].has_triggers || t.set.iter().any(|(side, column, _)| (*side, *column) == (n, at));
                numbered.push(match c.table.columns.iter().position(|c| c.auto_increment).filter(|at| set(*at)) {
                    Some(at) => Some((at, self.counter(c.table.id as u64).await?)),
                    None => None,
                });
            }
        }
        let numbering = dml::Numbering {
            increment: self.vars.number("auto_increment_increment"),
            offset: self.vars.number("auto_increment_offset"),
            last_again: self.rows_before == 0,
            zero_is_value: self.vars.has_mode("NO_AUTO_VALUE_ON_ZERO"),
            rows_before: self.rows_before,
        };
        let max_recursion = self.vars.number("cte_max_recursion_depth");

        self.open_transaction()?;
        self.transaction.holds = true;
        let fires = family.members.values().any(|m| m.has_triggers);
        if fires {
            self.killer.place().no_way_back();
        }
        let mut inner = self.inside(env, fires);
        // Rows of the same statement went in before these (a long INSERT, a file): they read what those read, also
        // at READ COMMITTED.
        let nested = self.programs.nested.is_some() || self.rows_before > 0;
        let tx = self.transaction.tx.as_deref().expect("just opened");
        let start = begun(tx, nested);
        let mut cx = Cx::new(tx, env, &mut self.user_vars, &self.killer, &self.engine);
        cx.locks = Some(&mut self.user_locks);
        cx.max_recursion = max_recursion;
        // What it reads to change others stays as it is until it is stored: no snapshot, but locks. Below
        // REPEATABLE READ an UPDATE's subqueries and INSERT … SELECT don't.
        cx.lock_reads = matches!(tx.isolation(), Isolation::RepeatableRead | Isolation::Serializable) || match &s.kind {
            S::Delete(_) => true,
            S::Insert(i) => !matches!(i.source, ast::InsertSource::Query(_)),
            _ => false,
        };
        Session::reads_as(&mut inner, cx.lock_reads);
        cx.inner = inner.as_deref_mut();
        // (Whatever a DELETE does to other tables is done, however full the database is. Its triggers' statements say it for themselves.)
        let grew = tx.grows(!matches!(s.kind, S::Delete(_)));
        let out = match (&meant, &s.kind) {
            (Meant::Insert(b), S::Insert(i)) => {
                let mode = match () {
                    _ if i.replace => OnDuplicate::Replace,
                    _ if !i.on_duplicate.is_empty() => OnDuplicate::Update { ignore: i.ignore },
                    _ if i.ignore => OnDuplicate::Ignore,
                    _ => OnDuplicate::Fail,
                };
                deep(dml::insert(&mut cx, b, &family, &family.members[&b.table.id], counters.0, counters.1, mode, numbering, self.among.as_mut())).await
            }
            (Meant::Target(t), S::Update(u)) => deep(dml::update(&mut cx, t, &family, &numbered, u.ignore)).await,
            (Meant::Target(t), S::Delete(d)) => deep(dml::delete(&mut cx, t, &family, d.ignore)).await,
            _ => unreachable!("bound as what it is"),
        };
        tx.grows(grew);
        let out = undone(tx, start, out).map_err(crate::error::full_of(match &meant {
            Meant::Insert(i) => &i.table.name,
            Meant::Target(t) => t.tables.first().map_or("", |t| &t.table.name),
            _ => "",
        })).map_err(|e| self.engine.still_full(e));
        if let Ok(c) = &out {
            self.transaction.stored |= !temporary && c.affected > 0;
            // Over a join it isn't said whose rows they were: of each as many at most.
            let changed = match &meant {
                Meant::Insert(i) => vec![i.table.id],
                Meant::Target(t) => t.tables.iter().map(|t| t.table.id).collect(),
                _ => vec![],
            };
            changed.into_iter().for_each(|t| self.engine.catalog.wrote(t, c.changed));
        }
        self.outside(inner);
        out
    }

    /// What a table's own definition says of its rows.
    pub(crate) async fn bind_rules(&mut self, env: &Env, t: &Arc<Table>) -> Result<Rules> {
        match self.bind(env, &[], Mode::Use, What::Rules(t)).await? {
            Meant::Rules(r) => Ok(r),
            _ => unreachable!("rules were bound"),
        }
    }

    /// Whether an INSERT and its rows are right, for the error.
    pub(crate) async fn bind_insert(&mut self, env: &Env, params: &Params, i: &ast::Insert) -> Result<()> {
        let _bound = self.grown.until_dropped();
        self.bind(env, params, Mode::Write, What::Insert(i)).await.map(drop)
    }

    /// A query's plan.
    pub(crate) async fn bind_query(&mut self, env: &Env, params: &Params, q: &ast::Query) -> Result<Query> {
        let q = self.bind(env, params, Mode::Use, What::Query(q)).await?.query();
        if q.counts.is_some() {
            return Err(Error::unsupported("SQL_CALC_FOUND_ROWS here"));
        }
        Ok(q)
    }

    /// A view's columns, and what its names are.
    pub(crate) async fn bind_view(&mut self, env: &Env, params: &Params, q: &ast::Query, naming: Naming) -> Result<(Vec<Output>, Resolved)> {
        let _bound = self.grown.until_dropped();
        match self.bind(env, params, Mode::Use, What::View(q, naming)).await? {
            Meant::View(columns, found) => Ok((columns, found)),
            _ => unreachable!("a view was bound"),
        }
    }

    /// Whether rows can be changed through a view.
    pub(crate) async fn bind_updatable(&mut self, env: &Env, v: &crate::catalog::View) -> Result<bool> {
        let _bound = self.grown.until_dropped();
        match self.bind(env, &[], Mode::Use, What::Updatable(v)).await? {
            Meant::Updatable(is) => Ok(is),
            _ => unreachable!("a view was bound"),
        }
    }

    /// Tables to be changed, and those their foreign keys reach: parents to look at, children to
    /// change. All stay locked until the transaction ends. Only the
    /// triggers of `tables` fire: a cascade fires none.
    async fn family(&mut self, env: &Env, tables: Vec<Arc<Table>>) -> Result<Family> {
        let checks = self.vars.on("foreign_key_checks");
        let changed: Vec<u32> = tables.iter().map(|t| t.id).collect();
        let is_temporary = |own: &crate::temporary::Temporary, t: &Table| own.table(&name_of(t)).is_some_and(|own| own.id == t.id);
        let mut family = Family { checks, ..Family::default() };
        let hides = |rights: &crate::access::rights::Rights, n: &Name| !rights.sees_table(n);
        // With each, whether its rows change: only then do its own children matter. A table met as a
        // parent first and as a child later is gone through again.
        let mut seen: std::collections::HashMap<Name, bool> = tables.iter().filter(|t| !is_temporary(&self.temporary, t)).map(|t| (name_of(t), true)).collect();
        let mut next: Vec<_> = tables.into_iter().map(|t| (t, true)).collect();
        while let Some((t, changes)) = next.pop() {
            let me = name_of(&t);
            if !changes && family.members.contains_key(&t.id) {
                continue;
            }
            // (A temporary table has no children: they are those of the table it hides.)
            let temporary = is_temporary(&self.temporary, &t);
            let children = if checks && changes && !temporary { self.engine.catalog.children(&me).await?.to_vec() } else { vec![] };
            if checks {
                for (n, changes) in children.iter().map(|n| (n.clone(), true)).chain(t.foreign_keys.iter().map(|f| (parent_of(f), false))) {
                    if seen.get(&n).is_some_and(|before| *before || !changes) {
                        continue;
                    }
                    seen.insert(n.clone(), changes);
                    if hides(&self.rights, &n) {
                        family.hidden.insert(n.clone());
                    }
                    let mode = if changes { Mode::Write } else { Mode::Use };
                    if let Some(Relation::Table(other)) = self.load(&n, mode, true).await?.as_deref() {
                        next.push((other.clone(), changes));
                    }
                }
            }
            let rules = self.bind_rules(env, &t).await?;
            let has_triggers = !t.triggers.is_empty() && changed.contains(&t.id);
            let alone = self.locked.alone(&me);
            let mut rows = Rows::new(t)?;
            rows.noted = self.engine.watched.of(rows.table.id, self.login.connection_id);
            if !temporary {
                family.named.insert(me, rows.table.id);
            }
            family.members.insert(rows.table.id, Arc::new(Member { rows, rules, children, has_triggers, alone }));
        }
        Ok(family)
    }

    async fn counter(&self, id: u64) -> Result<Counter> {
        self.engine.db.counter(id).await.map_err(from_store)
    }

    /// Each statement is a transaction by itself.
    fn ends_itself(&self) -> bool {
        !self.transaction.begun && self.vars.on("autocommit")
    }

    /// A statement is over: by itself it's a transaction. A deadlock (1213) and a store that is
    /// gone (1053) ended the one there was.
    pub(crate) async fn statement_ended<T>(&mut self, out: &Result<T>) -> Result<()> {
        let alone = self.ends_itself();
        match out {
            Ok(_) if alone => return self.commit().await,
            Err(e) if alone || matches!(e.code, 1213 | 1053 | 4031) => return self.roll_back().await,
            // Nothing was read or written yet: what it looked at is nobody's again.
            _ if self.transaction.tx.is_none() => self.transaction.names.clear(),
            _ => {}
        }
        Ok(())
    }

    /// A warning of level Note, unless `sql_notes` is off.
    pub(crate) fn remark(&mut self, code: u16, message: String) {
        if self.vars.on("sql_notes") {
            self.warnings.push(mysql_types::error::Level::Note, code, message);
        }
    }

    pub(crate) fn keep_env(&mut self, env: Env) {
        let more = env.warnings.count - env.warnings.kept.len() as u64;
        for w in env.warnings.kept {
            self.warnings.push(w.level, w.code, w.message);
        }
        self.warnings.count += more;
        if let Some(id) = env.set_last_insert_id {
            self.last_insert_id = id;
        }
    }

    // -- SET

    fn set_transaction(&mut self, scope: Option<ast::Scope>, isolation: Option<ast::Isolation>, access: Option<ast::Access>) -> Result<()> {
        let level = isolation.map(|i| match i {
            ast::Isolation::ReadUncommitted => (Isolation::ReadUncommitted, "READ-UNCOMMITTED"),
            ast::Isolation::ReadCommitted => (Isolation::ReadCommitted, "READ-COMMITTED"),
            ast::Isolation::RepeatableRead => (Isolation::RepeatableRead, "REPEATABLE-READ"),
            ast::Isolation::Serializable => (Isolation::Serializable, "SERIALIZABLE"),
        });
        let read_only = access.map(|a| a == ast::Access::ReadOnly);
        if scope.is_none() {
            // Only the next transaction: too late in one.
            if self.transaction.begun || self.transaction.tx.is_some() {
                return Err(Error::new(1568, "Transaction characteristics can't be changed while a transaction is in progress"));
            }
            let next = &mut self.transaction.next;
            *next = (level.map(|l| l.0).or(next.0), read_only.or(next.1));
            return Ok(());
        }
        let mut env = self.env();
        let mut set = |name: &str, to: &str| {
            let ty = Type::varchar(to.len() as u32, Collation::DEFAULT);
            self.vars.set(scope, name, Some((&Value::str(to), &ty)), &mut env).map(|_| ())
        };
        if let Some((_, name)) = level {
            set("transaction_isolation", name)?;
        }
        if let Some(r) = read_only {
            set("transaction_read_only", if r { "ON" } else { "OFF" })?;
        }
        Ok(())
    }

    /// Of what a SET changed, a client is told what `session_track_system_variables` lists.
    fn tracked(&self, changes: &mut Vec<Change>) {
        let list = self.variable("session_track_system_variables").unwrap_or_default();
        let on = |name: &str| list.trim() == "*" || list.split(',').any(|n| n.trim().eq_ignore_ascii_case(name));
        changes.retain(|c| !matches!(c, Change::Variable(name, _) if !on(name)));
    }

    async fn set(&mut self, i: &SetItem, params: &Params, changes: &mut Vec<Change>) -> Result<()> {
        match i {
            SetItem::UserVar { name, value } => {
                let (v, ty) = self.values(std::slice::from_ref(value), params).await?.pop().expect("one value");
                let kept = kept_type(v, ty, &self.env());
                self.user_vars.insert(name.name.to_lowercase(), kept)
            }
            SetItem::Names { charset, collate } => {
                if let Some(c) = charset {
                    self.old_charset(&c.name);
                }
                let c = match (charset, collate) {
                    (None, _) => Collation::DEFAULT,
                    (Some(c), None) => Collation::default_of(crate::typing::charset(&c.name)?),
                    (Some(cs), Some(c)) => {
                        let c = Collation::by_name(&c.name)?;
                        if crate::typing::charset(&cs.name)? != c.charset() {
                            return Err(Error::new(1253, format!("COLLATION '{}' is not valid for CHARACTER SET '{}'", c.name(), cs.name)));
                        }
                        c
                    }
                };
                if !c.charset().is_ascii_based() {
                    return Err(Error::new(1231, format!("Variable 'character_set_client' can't be set to the value of '{}'", c.charset().name())));
                }
                self.vars.set_names(c);
                for n in ["character_set_client", "character_set_connection", "character_set_results"] {
                    changes.push(Change::Variable(n.into(), c.charset().name().into()));
                }
                Ok(())
            }
            SetItem::Charset(c) => {
                let c = c.as_ref().map_or(Ok(Charset::Utf8mb4), |c| crate::typing::charset(&c.name))?;
                let connection = self.vars.collation("collation_database");
                self.vars.set_names(Collation::default_of(c));
                let mut env = self.env();
                let name = connection.name();
                let ty = Type::varchar(name.len() as u32, Collation::DEFAULT);
                self.vars.set(None, "collation_connection", Some((&Value::str(name), &ty)), &mut env).map(|_| ())
            }
            SetItem::Variable { scope: None, base, name, value: Some(e) } if self.programs.has(base.as_ref(), name) => {
                let (v, ty) = self.value_kept(e, params).await?;
                self.assign(base.as_ref(), name, &v, &ty)
            }
            SetItem::Variable { base: Some(b), name, .. } => Err(Error::new(1193, format!("Unknown system variable '{}.{}'", b.name, name.name))),
            SetItem::Variable { scope: Some(ast::Scope::Global | ast::Scope::Persist | ast::Scope::PersistOnly), base: None, name, value } if crate::access::is_setting(&name.name) => {
                let given = match value.as_ref().map(|e| (&e.kind, e)) {
                    None => None,
                    Some((ast::ExprKind::Column(c), _)) if c.table.is_none() => Some(c.name.name.clone()),
                    Some((_, e)) => {
                        let (v, ty) = self.values(std::slice::from_ref(e), params).await?.pop().expect("one value");
                        Some(value::text(&v, &ty, &mysql_types::Zone::utc()).map_or(String::new(), |b| String::from_utf8_lossy(&b).into_owned()))
                    }
                };
                self.may_change()?;
                Box::pin(self.set_account_setting(&name.name, given.as_deref())).await
            }
            SetItem::Variable { scope, base: None, name, value } => {
                let given = match value {
                    None => None,
                    Some(e) => Some(match &e.kind {
                        // A bare word is a string: `SET sql_mode = ansi`.
                        ast::ExprKind::Column(c) if c.table.is_none() => {
                            let w = &c.name.name;
                            (Value::str(w), Type::varchar(w.chars().count() as u32, Collation::DEFAULT))
                        }
                        _ => self.values(std::slice::from_ref(e), params).await?.pop().expect("one value"),
                    }),
                };
                let mut env = self.env();
                let before = self.vars.on("autocommit");
                let set = self.vars.set(*scope, &name.name, given.as_ref().map(|(v, t)| (v, t)), &mut env);
                self.keep_env(env);
                let now = set?;
                let name = name.name.to_ascii_lowercase();
                if let Some((code, message)) = crate::vars::set_warns(&name) {
                    self.warnings.warn(code, message);
                }
                if let (true, Some((Value::Bytes(b), _))) = (name.starts_with("character_set_"), &given) {
                    self.old_charset(&String::from_utf8_lossy(b));
                }
                // Turning autocommit on commits what is open.
                if name == "autocommit" && !before && self.vars.on("autocommit") {
                    self.commit().await?;
                }
                changes.push(Change::Variable(name, now.unwrap_or_default()));
                Ok(())
            }
        }
    }

    fn old_charset(&mut self, name: &str) {
        if let Some((code, message)) = crate::typing::old_charset(name) {
            self.warnings.warn(code, message);
        }
    }

    // -- answers made here

    /// A result of rows the engine made up: SHOW and its like.
    pub(crate) fn table<'s>(&'s mut self, columns: &'s [Column], rows: Vec<Row>, more: bool, sink: &'s mut dyn Sink) -> BoxFuture<'s, Result<()>> {
        self.table_of(columns, std::iter::once(rows), more, sink)
    }

    /// The same of rows that are made some at a time, once those before are on their way.
    pub(crate) fn table_of<'s>(&'s mut self, columns: &'s [Column], parts: impl Iterator<Item = Vec<Row>> + Send + 's, more: bool, sink: &'s mut dyn Sink) -> BoxFuture<'s, Result<()>> {
        Box::pin(async move {
            // What the server says of itself is in utf8mb4, and is sent in what the client reads.
            let results = self.vars.results().filter(|c| c.charset() != Charset::Binary);
            let mut columns = columns.to_vec();
            let mut converts = Vec::new();
            if let Some(to) = results.filter(|to| *to != Collation::DEFAULT) {
                for (n, c) in columns.iter_mut().enumerate().filter(|(_, c)| c.collation == Collation::DEFAULT.id()) {
                    (c.collation, c.ty.collation) = (to.id(), to);
                    if to.charset() == Charset::Utf8mb4 {
                        continue;
                    }
                    c.length = c.length / Charset::Utf8mb4.max_len() * to.charset().max_len();
                    converts.push((n, to.charset()));
                }
            }
            sink.columns(&columns).await?;
            self.found_rows = 0;
            self.row_count = -1;
            for mut rows in parts {
                for r in &mut rows {
                    for (n, to) in &converts {
                        if let Value::Bytes(b) = &r[*n] {
                            r[*n] = Value::bytes(Charset::Utf8mb4.convert(b, *to).0);
                        }
                    }
                }
                self.found_rows += rows.len() as u64;
                for part in rows.chunks(crate::exec::BATCH) {
                    sink.rows(part).await?;
                }
            }
            sink.done(&self.done(more)).await
        })
    }
}

/// A future on the heap that was made in a frame of its own. A match of many arms would keep room for
/// each arm's in its own frame otherwise, and one statement is inside another when programs run.
#[inline(never)]
#[track_caller]
pub(crate) fn apart<'s, F: Future<Output: 's> + Send + 's>(make: impl FnOnce() -> F) -> Deep<'s, F::Output> {
    deep(make())
}

/// The rows of a query that the client gets.
struct Window {
    skip: u64,
    limit: u64,
    /// The others are counted too.
    count_all: bool,
}

/// Run a query and give the client its rows. FOUND_ROWS() of it: those sent, or all there are. `alone`: its transaction
/// ends with it.
async fn send_rows(cx: &mut Cx<'_>, plan: &Query, columns: &[Column], results: Option<Charset>, window: Window, alone: bool, sink: &mut dyn Sink) -> Result<u64> {
    let mut run = Run::new(plan);
    let (mut met, mut sent) = (0, 0);
    let mut begun = false;
    while sent < window.limit || window.count_all {
        let next = run.next(cx).await;
        // One that fails as it goes has said its columns, one that may not wait for a lock hasn't, nor one that can
        // begin again.
        let place = cx.killer.place();
        let silent = |e: &Error| e.code == 3572 || e.code == 1041 && place.begins_again().is_some();
        if matches!(&next, Err(e) if !silent(e)) && !std::mem::replace(&mut begun, true) {
            cx.killer.place().no_way_back();
            sink.columns(columns).await?;
        }
        let Some(mut rows) = next? else { break };
        let over = window.skip.saturating_sub(met).min(rows.len() as u64);
        met += rows.len() as u64;
        rows.drain(..over as usize);
        rows.truncate(usize::try_from(window.limit - sent).unwrap_or(usize::MAX));
        if rows.is_empty() {
            continue;
        }
        sent += rows.len() as u64;
        if !std::mem::replace(&mut begun, true) {
            cx.killer.place().no_way_back();
            sink.columns(columns).await?;
        }
        for r in &mut rows {
            for (v, o) in r.iter_mut().zip(&plan.columns) {
                shown(v, &o.ty, results, cx.env);
            }
        }
        let sends = if alone { sink.rows_of(&rows, Sure(cx.tx)) } else { sink.rows(&rows) };
        cx.killer.guard(std::pin::pin!(sends)).await??;
    }
    if !begun {
        cx.killer.place().no_way_back();
        sink.columns(columns).await?;
    }
    Ok(if window.count_all { met } else { sent })
}

/// A statement that failed did nothing: back to where it began. A deadlock took the whole transaction
/// with it already, and of a store that is gone there's nothing to undo.
pub(crate) fn undone<T>(tx: &kv_store::Tx, start: kv_store::Savepoint, out: Result<T>) -> Result<T> {
    if let Err(e) = &out && !matches!(e.code, 1213 | 1053 | 4031) {
        tx.rollback_to(start).map_err(from_store)?;
    }
    out
}

/// They answer rows, and FOUND_ROWS() is what it was.
fn keeps_found_rows(s: &S) -> bool {
    match s {
        S::Show(show) => {
            use ast::Show::*;
            matches!(**show, Warnings(_) | Errors(_) | CreateDatabase { .. } | CreateTable(_) | CreateView(_) | CreateTrigger(_) | CreateRoutine { .. } | CreateEvent(_) | CreateUser(_))
        }
        S::Explain(_) | S::TableMaintenance(_) | S::GetDiagnostics(_) => true,
        _ => false,
    }
}

/// Statements about what the one before them warned of: they leave it as it is.
pub(crate) fn asks_about_the_last(s: &S) -> bool {
    match s {
        S::Show(show) => matches!(**show, ast::Show::Warnings(_) | ast::Show::Errors(_) | ast::Show::CountWarnings | ast::Show::CountErrors),
        S::GetDiagnostics(_) | S::Signal { resignal: true, .. } => true,
        _ => false,
    }
}

/// What there is to bind.
#[derive(Clone, Copy)]
pub(crate) enum What<'a> {
    Query(&'a ast::Query),
    /// A query of no table that has no items: these are what it answers. (So nobody copies them, long as they may be.)
    Values(&'a ast::Query, &'a [ast::Expr]),
    Insert(&'a ast::Insert),
    Update(&'a ast::Update),
    Delete(&'a ast::Delete),
    Rules(&'a Arc<Table>),
    /// Only what it answers, and what its names are.
    View(&'a ast::Query, Naming),
    /// Can rows be changed through it?
    Updatable(&'a crate::catalog::View),
    /// An expression beside no table.
    Alone(&'a ast::Expr),
}

fn with_items(q: &ast::Query, list: &[ast::Expr]) -> ast::Query {
    let mut q = q.clone();
    if let ast::QueryBody::Select(s) = &mut q.body {
        s.items = list.iter().map(|e| ast::SelectItem::Expr { expr: e.clone(), alias: None, name: String::new() }).collect();
    }
    q
}

/// What it became.
pub(crate) enum Meant {
    Query(Query),
    Insert(Insert),
    Target(Target),
    Rules(Rules),
    View(Vec<Output>, Resolved),
    Updatable(bool),
    /// `None` when it has a subquery.
    Alone(Option<crate::plan::Expr>),
}

impl<'a> What<'a> {
    fn bind(self, b: &mut Binder<'a>) -> Bound<Meant> {
        Ok(match self {
            What::Query(what) => {
                let q = b.query(what)?;
                Meant::Query(Query { unsure: b.unsure(crate::bind::numbering::Writes::Create(what), &[], false), ..q })
            }
            What::Values(q, list) => {
                b.given = Some(list);
                let mut q = b.keeping(true, |b| b.query(q))?;
                // (What a variable or a parameter is given keeps its digits, as in a column.)
                q.goes_into_columns(list.len(), false);
                Meant::Query(q)
            }
            What::Insert(i) => Meant::Insert(b.insert(i)?),
            What::Update(u) => Meant::Target(b.update(u)?),
            What::Delete(d) => Meant::Target(b.delete(d)?),
            What::Rules(t) => {
                b.naming = Naming::Free;
                Meant::Rules(b.rules(t)?)
            }
            What::Updatable(v) => Meant::Updatable(b.updatable(v)?),
            What::Alone(e) => {
                let mut bound = b.keeping(true, |b| b.alone(e))?;
                if let Some(bound) = &mut bound {
                    crate::typing::with_its_digits(bound);
                    b.says_where_from(e, bound);
                }
                Meant::Alone(bound)
            }
            What::View(q, naming) => {
                b.shared = naming == Naming::Free;
                b.makes_columns = naming == Naming::Read;
                b.hands_defaults = b.makes_columns.then_some(!b.has_assignments());
                b.naming = naming;
                b.resolved = Some(Resolved::default());
                let columns = b.query(q)?.columns;
                Meant::View(columns, b.resolved.take().unwrap_or_default())
            }
        })
    }
}

impl Meant {
    fn query(self) -> Query {
        match self {
            Meant::Query(q) => q,
            _ => unreachable!("a query was bound"),
        }
    }
}

/// An error about names, rights or the shape of a change: MySQL says it when the change is prepared. A lock that somebody has, a value, or
/// a variable's, may be another one when it runs, and then it's said, if it is still so.
fn is_of_the_text(e: &Error) -> bool {
    matches!(e.code,
        // Databases, tables, columns, functions; and who may.
        1046 | 1049 | 1052 | 1054 | 1066 | 1109 | 1142 | 1143 | 1146 | 1305 | 1356 |
        // Groups, windows, and how many columns there are.
        1055 | 1056 | 1111 | 1136 | 1140 | 1222 | 1241 | 1582 | 1583 | 3579..=3599 |
        // What can't be changed, or not so.
        1093 | 1110 | 1221 | 1234 | 1235 | 1288 | 1348 | 1393 | 1394 | 1395 | 1471)
}

fn count(n: u64) -> (Value, Type) {
    (Value::UInt(n), Type::int(Kind::BigInt, true))
}

/// A user variable has one of a few types: integers, a double, a decimal, or text.
pub(crate) fn kept_type(v: Value, ty: Type, env: &Env) -> (Value, Type) {
    match (&v, ty.kind) {
        // (Of the type it would have had, if anything says one.)
        (Value::Null, k) => {
            let ty = match k {
                Kind::Null => Type::new(Kind::Null),
                Kind::Decimal => Type::decimal(65, ty.scale.min(30)),
                Kind::Bit | Kind::Year => Type::int(Kind::BigInt, true),
                _ if ty.is_integer() => Type::int(Kind::BigInt, ty.unsigned),
                _ if ty.is_real() => Type::double(),
                _ => Type::string(Kind::LongText, u32::MAX, if ty.is_string() || matches!(k, Kind::Enum | Kind::Set) { ty.collation } else { env.collation }),
            };
            (Value::Null, ty)
        }
        (Value::Int(_), _) => (v, Type::int(Kind::BigInt, false)),
        (Value::UInt(n), k) if !matches!(k, Kind::Enum | Kind::Set) => (Value::UInt(*n), Type::int(Kind::BigInt, true)),
        (Value::Real(_), _) => (v, Type::double()),
        (Value::Decimal(d), _) => {
            let scale = d.scale();
            (v, Type::decimal(65, scale))
        }
        _ => {
            let collation = if ty.is_string() || matches!(ty.kind, Kind::Enum | Kind::Set) { ty.collation } else { env.collation };
            (Value::Bytes(value::text(&v, &ty, &env.zone).unwrap_or_default()), Type::string(Kind::LongText, u32::MAX, collation))
        }
    }
}

/// A value as the client gets it.
pub(crate) fn shown(v: &mut Value, ty: &Type, results: Option<Charset>, env: &Env) {
    match v {
        Value::Timestamp(t) => *v = Value::DateTime(value::timestamp_local(*t, &env.zone)),
        Value::Bytes(b) if ty.is_string() && !ty.is_binary() => {
            if let Some(to) = results.filter(|to| *to != ty.charset() && *to != Charset::Binary) {
                *v = Value::bytes(ty.charset().convert(b, to).0);
            }
        }
        _ => {}
    }
}

/// The columns of a query as the wire has them.
pub(crate) fn columns(q: &Query, results: Option<Collation>) -> Vec<Column> {
    q.columns.iter().map(|o| column(o, results)).collect()
}

pub(crate) fn column(o: &Output, results: Option<Collation>) -> Column {
    let mut flags = ColumnFlags::default();
    let ty = &o.ty;
    let text = ty.is_string() && !ty.is_binary() || matches!(ty.kind, Kind::Enum | Kind::Set);
    flags.set(ColumnFlags::NOT_NULL, !o.nullable);
    flags.set(ColumnFlags::UNSIGNED, ty.unsigned);
    flags.set(ColumnFlags::ZEROFILL, ty.zerofill || ty.kind == Kind::Year);
    let stored = o.source.is_some();
    flags.set(ColumnFlags::BLOB, stored && ty.is_blob() || matches!(ty.kind, Kind::Json | Kind::Geometry));
    // Of a table's numbers the server doesn't say so, of computed ones it does.
    flags.set(ColumnFlags::BINARY, if text { ty.collation.is_bin() } else { !(stored && ty.is_numeric()) });
    flags.set(ColumnFlags::ENUM, ty.kind == Kind::Enum);
    flags.set(ColumnFlags::SET, ty.kind == Kind::Set);
    flags.set(ColumnFlags::NUM, ty.is_numeric() && ty.kind != Kind::Bit);
    let (mut schema, mut table, mut org_table, mut org_name) = Default::default();
    if let Some(s) = &o.source {
        let t = &s.table;
        let c = &t.columns[s.column];
        (schema, table, org_table, org_name) = (t.schema.clone(), s.alias.clone(), t.name.clone(), c.name.clone());
        if let Some(v) = &s.view {
            (schema, org_table, org_name) = v.clone();
        }
        let first = |i: &crate::catalog::Index| t.parts(i).first().is_some_and(|p| p.column == c.id);
        let has = |i: &crate::catalog::Index| i.parts.iter().any(|p| p.column == c.id);
        let of = |kind| t.indexes.iter().filter(move |i| i.kind == kind);
        use crate::catalog::IndexKind as K;
        flags.set(ColumnFlags::PRI_KEY, of(K::Primary).any(has));
        flags.set(ColumnFlags::PART_KEY, t.indexes.iter().any(|i| i.kind != K::Hidden && has(i)));
        flags.set(ColumnFlags::UNIQUE_KEY, of(K::Unique).any(|i| first(i) && t.parts(i).len() == 1));
        flags.set(ColumnFlags::MULTIPLE_KEY, of(K::Plain).any(first) || of(K::Unique).any(|i| first(i) && t.parts(i).len() > 1));
        flags.set(ColumnFlags::PART_KEY, t.indexes.iter().any(has));
        flags.set(ColumnFlags::AUTO_INCREMENT, c.auto_increment);
        flags.set(ColumnFlags::NO_DEFAULT_VALUE, c.default.is_none() && !c.auto_increment && (!c.nullable || c.generated.is_none()));
        flags.set(ColumnFlags::TIMESTAMP, c.on_update_now.is_some());
        flags.set(ColumnFlags::ON_UPDATE_NOW, c.on_update_now.is_some());
    }
    // The type the values have by then: strings are converted to what the client asked for.
    let to = match results {
        Some(c) if text && c.charset() != Charset::Binary => c,
        _ => ty.collation,
    };
    let shown = Type { collation: if ty.is_string() && text { to } else { ty.collation }, ..ty.clone() };
    let decimals = match ty.kind {
        Kind::Float | Kind::Double => ty.scale,
        _ if ty.is_string() && o.source.is_none() => NOT_FIXED,
        _ if ty.is_string() => 0,
        _ => ty.scale,
    };
    Column {
        schema, table, org_table, name: o.name.clone(), org_name,
        length: width(ty, to.charset()),
        collation: if text { to.id() } else { Collation::BINARY.id() },
        decimals, flags, ty: shown,
    }
}

/// The most bytes a value's text takes.
fn width(t: &Type, results: Charset) -> u32 {
    match t.kind {
        Kind::Decimal => t.length + !t.unsigned as u32 + (t.scale > 0) as u32,
        // Of a TEXT too, whose length counts bytes already.
        _ if t.is_string() && !t.is_binary() || matches!(t.kind, Kind::Enum | Kind::Set) => t.length.saturating_mul(results.max_len()),
        _ => t.length,
    }
}

/// A column of a SHOW: text of so many characters.
pub(crate) fn text_column(name: &str, characters: u32) -> Column {
    let ty = Type::varchar(characters, Collation::DEFAULT);
    column(&Output { name: name.into(), strength: crate::typing::strength(&ty), ty, nullable: false, source: None, origin: Origin::Computed, handed: None }, Some(Collation::DEFAULT))
}

/// A time as SHOW CREATE TRIGGER has one.
pub(crate) fn time_column(name: &str) -> Column {
    let c = column(&Output { name: name.into(), strength: mysql_types::Coercibility::Numeric, ty: Type { scale: 2, ..Type::new(Kind::Timestamp) }, nullable: false, source: None, origin: Origin::Computed, handed: None }, None);
    // It says it has none, and shows its hundredths.
    Column { length: 0, decimals: 0, ..c }
}

pub(crate) fn int_column(name: &str) -> Column {
    column(&Output { name: name.into(), strength: mysql_types::Coercibility::Numeric, ty: Type::int(Kind::BigInt, true), nullable: true, source: None, origin: Origin::Computed, handed: None }, None)
}
