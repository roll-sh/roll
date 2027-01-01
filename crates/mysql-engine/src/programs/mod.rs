//! Stored programs: triggers, procedures and functions.
//!
//! ```text
//! CREATE … ─▶ define: checks it, and keeps its text with the settings it was made with
//! CALL p()                     ─▶ Session::call ─┐
//! INSERT … ─▶ dml ─▶ fire: each trigger          ├─▶ enter: its settings ─▶ run: its steps ─▶ leave
//! SELECT f(a) ─▶ eval ─▶ Cx::call: the function ─┘
//! ```
//!
//! A program runs with what its text was read with when it was made (`sql_mode`, character sets, the
//! database of its own), never with what its caller has: [`crate::catalog::Made`]. It may do what
//! its caller may: a user who only reads writes nothing through one either.
//!
//! A procedure's statements are the session's, each a transaction's own as if the client had sent it.
//! Triggers and functions are part of a statement at work. They run in a session beside it
//! ([`Session::nested`]) that shares its transaction and can't end it.

pub mod conditions;
mod define;
mod events;
pub mod fire;
mod listed;
mod run;
pub mod steps;
pub(crate) use define::names_of;

use crate::access::privilege::Privileges;
use crate::access::rights::Rights;
use crate::api::Killer;
use crate::catalog::programs::Kind;
use crate::catalog::shelf::Compiled;
use crate::bind::numbering::{Behind, Mentioned, Named};
use crate::catalog::{Made, Relation, Routine, Table, same_name};
use crate::error::from_parser;
use crate::exec::Cx;
use crate::family::name_of;
use crate::kept::Kept;
use crate::names::{Held, Mode, Name};
use crate::session::Session;
use crate::vars::{Context, Vars};
use mysql_parser::ast::{self, ColumnName, Ident};
use mysql_types::{Env, Error, Result, Row, Type, Value, Warnings, cast};
use std::collections::HashMap;
use std::sync::Arc;
use steps::Steps;

/// The stored functions a statement names, by [`Kind::name`]. `None`: there is none.
pub type Functions = HashMap<Name, Option<Arc<Routine>>>;

/// Programs in programs, whatever `max_sp_recursion_depth` lets be.
const MAX_DEPTH: usize = 300;

/// A body, ready to run.
pub struct Program {
    pub steps: Steps,
    /// The text its statements' spans are places in.
    pub source: Vec<u8>,
    /// How high its highest tree is, about.
    height: u32,
    /// What it takes in memory. That is counted once, for as long as anybody has it: it is kept for the next call, and can go
    /// when nobody runs it ([`Shelf`](crate::catalog::shelf::Shelf)).
    pub bytes: usize,
    _hold: Option<budget::Hold>,
}

/// A program that a statement has at hand.
struct AtHand {
    of: Compiled,
    program: Arc<Program>,
    killer: Killer,
}

impl AtHand {
    fn new(of: &Compiled, program: &Arc<Program>, killer: &Killer) -> AtHand {
        killer.place().uses(program.in_use());
        AtHand { of: of.clone(), program: program.clone(), killer: killer.clone() }
    }
}

impl Drop for AtHand {
    fn drop(&mut self) {
        self.killer.place().uses_no_more(self.program.in_use());
    }
}

impl Program {
    /// What stays in memory as long as it runs: itself and its definition, which is its text once more.
    fn in_use(&self) -> usize {
        self.bytes + self.source.len()
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let steps = std::mem::take(&mut self.steps);
        crate::walk::tall(self.height, || drop(steps));
    }
}

/// What a session knows of the programs it runs.
#[derive(Default)]
pub struct State {
    /// Those at work, the outermost first.
    calls: Vec<Call>,
    /// The session is a [`Session::nested`] one.
    pub nested: Option<Nested>,
    /// PREPARE's and EXECUTE's text is at work: it sees no variables.
    pub dynamic: bool,
    /// What the statement around a nested session has called: it stays until that is over, or a statement that calls
    /// something for each row might compile it for each. Not very many: they can't go meanwhile.
    at_hand: Vec<AtHand>,
    /// The variables of `EXECUTE … USING`, for the OUT parameters of the CALL it runs.
    pub using: Option<Vec<Ident>>,
    /// Relations of the statement that was bound last, when it may run programs.
    used: Vec<Name>,
    /// It calls stored functions.
    functions: bool,
}

/// The statement around a nested session.
pub struct Nested {
    /// When it began: NOW() is that in all of it.
    now: i64,
    /// `CURRENT_USER()` there.
    user: String,
    /// Tables it uses, and those around it: nothing inside may change them.
    used: Vec<Name>,
    /// Programs around it.
    above: Vec<Name>,
    /// The session holds the lock that keeps all writers out: itself too.
    frozen: bool,
    /// The statement locks what it reads. So does what a program computes for it (SET, IF, RETURN), and not a
    /// SELECT that stands there.
    pub locks: bool,
}

struct Call {
    name: Name,
    program: Arc<Program>,
    frame: Frame,
    /// A function's: its type, and what errors call its answer.
    returns: Option<(Type, String)>,
    /// `CURRENT_USER()`, when it isn't the caller.
    definer: Option<String>,
    /// The caller's, to be given back.
    context: Context,
    rights: Arc<Rights>,
    database: Option<String>,
    dynamic: bool,
    /// Nobody drops it while it runs.
    _held: Option<Held>,
}

/// A program's variables at work.
#[derive(Default)]
pub struct Frame {
    /// The parameters, then those of each open block.
    scopes: Vec<Scope>,
    /// A trigger's.
    row: Option<TriggerRow>,
    /// Handlers at work, the last begun last.
    handling: Vec<Handling>,
    /// What the values and the cursors' rows take.
    bytes: usize,
    /// The same, counted in the database's memory.
    kept: Kept,
}

#[derive(Default)]
struct Scope {
    variables: Vec<Variable>,
    /// `None` is closed.
    cursors: Vec<Option<Cursor>>,
}

struct Variable {
    name: String,
    ty: Type,
    value: Value,
}

/// What one call's variables and cursors may keep: they stay in memory while it runs.
const KEPT: usize = 16 << 20;

/// Its rows are read when it is opened, as they are then.
struct Cursor {
    rows: std::vec::IntoIter<Row>,
    types: Vec<Type>,
    bytes: usize,
}

/// A handler at work.
struct Handling {
    /// The blocks deeper than its own, which CONTINUE goes back to.
    inside: Vec<Scope>,
    /// CONTINUE goes on here.
    resume: usize,
    /// EXIT goes on here instead, with as many handlers at work.
    exit: Option<(usize, usize)>,
    /// What it handles, and all that was known with it: `GET STACKED DIAGNOSTICS`.
    cause: mysql_types::error::Warning,
    stacked: Warnings,
}

/// The row a trigger is about.
pub struct TriggerRow {
    pub table: Arc<Table>,
    pub types: Arc<[Type]>,
    pub before: bool,
    pub event: crate::catalog::RowEvent,
    pub old: Option<Row>,
    pub new: Option<Row>,
}

pub fn ends_transaction() -> Error {
    Error::new(1422, "Explicit or implicit commit is not allowed in stored function or trigger.")
}

/// A definition with a body.
pub(crate) trait Body: Sync {
    fn compiled(&self) -> &Compiled;
    fn made(&self) -> &Made;
    /// A whole statement that has the body, whatever it's for.
    fn source(&self) -> Vec<u8>;
    /// The body's steps, in that statement.
    fn steps(&self, s: &ast::StatementKind) -> Result<Steps>;
}

/// So many programs a statement has at hand.
const AT_HAND: usize = 4;

/// A body's steps, its trees' height, and what they take. `tree` counts it all while it's made: three times what the
/// statement's tree takes, of which that is one and the steps' copy another.
fn compile(b: &impl Body, source: &[u8], tree: &mut Kept) -> Result<(Steps, u32, usize)> {
    // As it was read when it was made.
    let mut vars = Vars::default();
    vars.set_made(b.made())?;
    let mode = vars.parser(false);
    let measure = thread_heap::Measure::begin();
    let parsed = crate::kept::parse(source, &mode, tree).map_err(from_parser)?;
    let height = parsed.height;
    let steps = crate::walk::tall(height, || {
        let steps = b.steps(&parsed.statement.kind);
        drop(parsed);
        steps
    })?;
    Ok((steps, height, measure.held() + size_of::<Program>()))
}

/// What is stored reads as what was written. The statement that makes it counts its own tree three times, and has no plan:
/// so this is counted already.
pub(crate) fn check(b: &impl Body) -> Result<()> {
    let (steps, height, _) = compile(b, &b.source(), &mut Kept::default())?;
    crate::walk::tall(height, || drop(steps));
    Ok(())
}

impl Session {
    /// What a routine or a trigger does, compiled if it isn't there any more, or wasn't yet.
    pub(crate) async fn compiled(&self, b: &impl Body) -> Result<Arc<Program>> {
        match self.engine.catalog.kept.body(b.compiled()) {
            Some(p) => Ok(p),
            None => crate::walk::deep(self.compile(b)).await,
        }
    }

    async fn compile(&self, b: &impl Body) -> Result<Arc<Program>> {
        let source = b.source();
        if source.len() > crate::kept::LONG_WORK {
            crate::exec::turns::hand_on();
        }
        let mut tree = Kept::of(&self.engine, &self.killer);
        let (mut tries, began, mut waits) = (0, std::time::Instant::now(), self.engine.turns.line.middle());
        loop {
            // One at a time: the others take what it makes. Whoever has the turn computes, and waits for nothing with it.
            let mut turn = self.killer.wait("Waiting for a program to be compiled", std::pin::pin!(b.compiled().turn())).await?;
            if let Some(p) = self.engine.catalog.kept.body(b.compiled()) {
                if tries > 0 {
                    self.has_room_enough();
                }
                return Ok(p);
            }
            tries += 1;
            // Where there is no room for what the last one was refused nobody needs to find that out again.
            let made = tree.set(*turn).and_then(|()| {
                tree.is(0);
                compile(b, &source, &mut tree)
            });
            if made.is_err() {
                *turn = tree.refused().max(*turn);
                drop(turn);
            }
            match made {
                // A statement that this is a part of doesn't wait here, holding what it has: it gives everything back, waits
                // for a place for all of it, and begins again. (Binding one compiles a function when tables are locked.)
                Err(e) if e.code == 1041 && tries <= 3 && !self.killer.place().is_taken() && self.waits_for_room(&mut tree, tries).await? => {}
                // One that can't begin again, as it fires triggers, waits where it is, without what this try had.
                Err(e) if e.code == 1041 => {
                    tree.give_up();
                    tries -= 1;
                    self.waits_where_it_is(&mut waits, began, tree.why().unwrap_or(e)).await?;
                }
                out => {
                    let (steps, height, bytes) = out?;
                    let bytes = bytes + source.capacity();
                    // From here on it is counted as large as it is, and for everybody.
                    tree.set(bytes)?;
                    let program = Arc::new(Program { steps, source, height, bytes, _hold: tree.shared() });
                    if tries > 1 {
                        self.has_room_enough();
                    }
                    return Ok(self.engine.catalog.kept.put_body(b.compiled(), program));
                }
            }
        }
    }

    /// The same for what a statement calls, maybe for each of its rows.
    pub(super) async fn called(&mut self, b: &impl Body) -> Result<Arc<Program>> {
        let hand = &self.programs.at_hand;
        if let Some(h) = hand.iter().find(|h| h.of.is(b.compiled())) {
            return Ok(h.program.clone());
        }
        let mut found = self.compiled(b).await;
        if matches!(&found, Err(e) if e.code == 1041) && !self.programs.at_hand.is_empty() {
            // The others can go before it is refused.
            self.programs.at_hand.clear();
            found = self.compiled(b).await;
        }
        let p = found?;
        let hand = &mut self.programs.at_hand;
        if hand.len() == AT_HAND {
            hand.remove(0);
        }
        hand.push(AtHand::new(b.compiled(), &p, &self.killer));
        Ok(p)
    }
}

impl TriggerRow {
    /// NEW or OLD, and the column's place. The one of them that isn't there is an error.
    fn find(&self, side: &str, column: &str) -> Result<Option<(bool, usize)>> {
        let new = match () {
            _ if side.eq_ignore_ascii_case("new") => true,
            _ if side.eq_ignore_ascii_case("old") => false,
            _ => return Ok(None),
        };
        let (name, row) = if new { ("NEW", &self.new) } else { ("OLD", &self.old) };
        if row.is_none() {
            return Err(Error::new(1363, format!("There is no {name} row in on {} trigger", self.event.sql())));
        }
        let at = self.table.columns.iter().position(|c| same_name(&c.name, column));
        at.map(|at| Some((new, at))).ok_or_else(|| Error::new(1054, format!("Unknown column '{column}' in '{name}'")))
    }
}

impl Frame {
    /// The row a trigger is about.
    pub fn row(&self) -> Option<&TriggerRow> {
        self.row.as_ref()
    }

    /// The variable of a name, the nearest; or a trigger's `NEW.a`. `None`: the name is something else.
    pub fn value(&self, name: &ColumnName) -> Result<Option<(Value, Type)>> {
        let Some(table) = &name.table else {
            return Ok(self.variable(&name.name.name).map(|v| (v.value.clone(), v.ty.clone())));
        };
        let Some(row) = self.row.as_ref().filter(|_| name.schema.is_none()) else { return Ok(None) };
        Ok(row.find(&table.name, &name.name.name)?.map(|(new, at)| {
            let its = if new { &row.new } else { &row.old };
            (its.as_ref().map_or(Value::Null, |r| r[at].clone()), row.types[at].clone())
        }))
    }

    fn variable(&self, name: &str) -> Option<&Variable> {
        self.scopes.iter().rev().flat_map(|s| s.variables.iter().rev()).find(|v| same_name(&v.name, name))
    }

    fn declare(&mut self, name: &str, ty: Type, value: Value) -> Result<()> {
        let value = value.own();
        self.charge(value.holds())?;
        let scope = self.scopes.last_mut().expect("a program has its parameters' at least");
        scope.variables.push(Variable { name: name.into(), ty, value });
        Ok(())
    }

    /// Give back what a value that is replaced took, and what blocks that end hold.
    fn close_to(&mut self, open: usize) {
        while self.scopes.len() > open {
            let s = self.scopes.pop().expect("more are open");
            self.forget(&s);
        }
    }

    fn forget(&mut self, s: &Scope) {
        let variables: usize = s.variables.iter().map(|v| v.value.holds()).sum();
        let cursors: usize = s.cursors.iter().flatten().map(|c| c.bytes).sum();
        self.give(variables + cursors);
    }

    fn give(&mut self, bytes: usize) {
        self.bytes = self.bytes.saturating_sub(bytes);
        self.kept.is(self.bytes);
    }

    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.bytes += bytes;
        if self.bytes > KEPT {
            return Err(Error::new(3170, format!("Memory capacity of {KEPT} bytes for a stored program's variables and cursors exceeded.")));
        }
        self.kept.set(self.bytes)
    }
}

impl State {
    /// A program runs, or a statement of one.
    pub fn at_work(&self) -> bool {
        self.nested.is_some() || !self.calls.is_empty()
    }

    /// The variables a statement sees.
    pub fn locals(&self) -> Option<&Frame> {
        if self.dynamic { None } else { self.calls.last().map(|c| &c.frame) }
    }

    /// Does `SET name` or `SET base.name` give a variable of the program's?
    pub fn has(&self, base: Option<&Ident>, name: &Ident) -> bool {
        let Some(f) = self.locals() else { return false };
        match base {
            None => f.variable(&name.name).is_some(),
            Some(b) => f.row.is_some() && (b.name.eq_ignore_ascii_case("new") || b.name.eq_ignore_ascii_case("old")),
        }
    }

    /// What programs change of a statement's surroundings.
    pub fn apply(&self, env: &mut Env) {
        if let Some(n) = &self.nested {
            env.now_utc = n.now;
            env.info.current_user = n.user.clone();
        }
        if let Some(user) = self.calls.iter().rev().find_map(|c| c.definer.as_ref()) {
            env.info.current_user = user.clone();
        }
    }

    /// A statement was bound over these.
    pub fn bound(&mut self, relations: &crate::bind::Relations, functions: &Functions, changes: bool) {
        self.functions = !functions.is_empty();
        if self.functions || changes {
            self.used = relations.keys().map(|c| c.name.clone()).collect();
        }
    }

    /// 1442 for a table that a statement around this one uses.
    pub fn may_change(&self, tables: &[Arc<Table>]) -> Result<()> {
        let Some(n) = &self.nested else { return Ok(()) };
        if n.frozen {
            return Err(crate::table_locks::conflicting());
        }
        match tables.iter().find(|t| n.used.contains(&name_of(t))) {
            None => Ok(()),
            Some(t) => Err(Error::new(1442, format!("Can't update table '{}' in stored function/trigger because it is already used by statement which invoked this stored function/trigger.", t.name))),
        }
    }

    /// The statement bound last names this relation itself, or through a view.
    pub fn uses(&self, n: &Name) -> bool {
        self.used.contains(n)
    }

    fn handling(&self) -> Option<&Handling> {
        self.calls.last()?.frame.handling.last()
    }

    fn call(&mut self) -> &mut Call {
        self.calls.last_mut().expect("a program is at work")
    }
}

/// What a call begins with, beside its program.
struct Entry<'a> {
    name: Name,
    /// The routine's, for the error about recursion. Functions and triggers are never recursive.
    procedure: Option<&'a str>,
    made: &'a Made,
    schema: &'a str,
    invoker: bool,
    returns: Option<(Type, String)>,
    held: Option<Held>,
}

impl Session {
    /// The session the stored functions and triggers of the statement just bound run in, or `None`
    /// when it has neither. [`Session::outside`] takes back from it what is this one's.
    pub(crate) fn inside(&self, env: &Env, triggers: bool) -> Option<Box<Session>> {
        if !triggers && !self.programs.functions {
            return None;
        }
        let around = self.programs.nested.as_ref();
        let mut used = self.programs.used.clone();
        used.extend(around.into_iter().flat_map(|n| n.used.iter().cloned()));
        let above = around.into_iter().flat_map(|n| n.above.iter()).chain(self.programs.calls.iter().map(|c| &c.name)).cloned().collect();
        let frozen = self.locked.frozen() || around.is_some_and(|n| n.frozen);
        let nested = Nested { now: env.now_utc, user: env.info.current_user.clone(), used, above, frozen, locks: false };
        Some(Box::new(self.nested(State { nested: Some(nested), ..State::default() })))
    }

    /// As the statement around it reads, so does what it calls.
    pub(crate) fn reads_as(inner: &mut Option<Box<Session>>, locks: bool) {
        if let Some(n) = inner.as_mut().and_then(|s| s.programs.nested.as_mut()) {
            n.locks = locks;
        }
    }

    pub(crate) fn outside(&mut self, inner: Option<Box<Session>>) {
        let Some(mut s) = inner else { return };
        // Definitions they used stay as they are until the transaction ends.
        for held in std::mem::take(&mut s.transaction.names) {
            if !self.transaction.has(held.name(), held.mode()) {
                self.transaction.names.push(held);
            }
        }
        self.vars = std::mem::take(&mut s.vars);
        self.temporary = std::mem::take(&mut s.temporary);
        self.transaction.holds |= s.transaction.holds;
        self.transaction.stored |= s.transaction.stored;
        self.counts = std::mem::take(&mut s.counts);
    }

    /// A program's settings in place of the caller's.
    fn enter(&mut self, e: Entry<'_>, program: Arc<Program>, mut frame: Frame) -> Result<()> {
        frame.kept = Kept::new(self.killer.room(&self.engine));
        frame.kept.set(frame.bytes)?;
        let p = &self.programs;
        let above = p.nested.as_ref().map_or(&[][..], |n| &n.above);
        let same = above.iter().chain(p.calls.iter().map(|c| &c.name)).filter(|n| **n == e.name).count() as u64;
        match e.procedure {
            None if same > 0 => return Err(Error::new(1424, "Recursive stored functions and triggers are not allowed.")),
            Some(name) => {
                let limit = self.vars.number("max_sp_recursion_depth");
                if same > limit {
                    return Err(Error::new(1456, format!("Recursive limit {limit} (as set by the max_sp_recursion_depth variable) was exceeded for routine {name}")));
                }
            }
            None => {}
        }
        if above.len() + p.calls.len() >= MAX_DEPTH {
            return Err(Error::new(1436, format!("Thread stack overrun: stored programs call one another more than {MAX_DEPTH} levels deep")));
        }
        let rights = if e.invoker { self.rights.clone() } else { self.rights.of_definer(&self.accounts, &e.made.definer)? };
        let context = self.vars.context();
        self.vars.set_made(e.made)?;
        let database = self.database.replace(e.schema.into());
        let dynamic = std::mem::take(&mut self.programs.dynamic);
        let definer = (!e.invoker).then(|| e.made.definer.clone());
        let rights = std::mem::replace(&mut self.rights, rights);
        self.programs.calls.push(Call { name: e.name, program, frame, returns: e.returns, definer, context, rights, database, dynamic, _held: e.held });
        Ok(())
    }

    /// The caller's settings again.
    fn leave(&mut self) -> Frame {
        let c = self.programs.calls.pop().expect("a program was entered");
        self.vars.set_context(c.context);
        self.rights = c.rights;
        self.database = c.database;
        self.programs.dynamic = c.dynamic;
        c.frame
    }

    /// Of a command that never came to its end.
    pub(crate) fn leave_programs(&mut self) {
        while !self.programs.calls.is_empty() {
            self.leave();
        }
        self.programs.dynamic = false;
    }

    /// A routine, its name locked until the transaction ends.
    pub(crate) async fn load_routine(&mut self, n: &Name, kind: Kind) -> Result<Option<Arc<Routine>>> {
        debug_assert!(matches!(kind, Kind::Function | Kind::Procedure));
        let held = if self.transaction.has(n, Mode::Use) { None } else { Some(self.lock_name(n.clone(), Mode::Use).await?) };
        let found = self.engine.catalog.routine(n).await?;
        self.transaction.names.extend(held.map(Held::for_transaction));
        Ok(found)
    }

    /// What the functions and triggers that a statement has met do with user variables, and whatever they call.
    pub(crate) async fn look_behind(&self, behind: &mut Behind, functions: &Functions, relations: &crate::bind::Relations) -> Result<()> {
        for (key, routine) in functions {
            if let (Some(r), false) = (routine, behind.functions.contains_key(key)) {
                let all = self.mentioned(&r.schema, [r.program.named(&r.body)]).await?;
                if !all.is_empty() {
                    behind.functions.insert(key.clone(), all);
                }
            }
        }
        for (called, relation) in relations {
            if let Some(Relation::Table(t)) = relation.as_deref() && !t.triggers.is_empty() && !behind.triggers.contains_key(&t.id) {
                let all = self.mentioned(&called.name.schema, t.triggers.iter().map(|t| t.program.named(&t.body))).await?;
                if !all.is_empty() {
                    behind.triggers.insert(t.id, all);
                }
            }
        }
        Ok(())
    }

    async fn mentioned(&self, schema: &str, bodies: impl IntoIterator<Item = Arc<Named>>) -> Result<Mentioned> {
        let (mut all, mut met, mut changed) = (Mentioned::default(), std::collections::HashSet::new(), std::collections::HashSet::new());
        let mut next: Vec<(String, Arc<Named>)> = bodies.into_iter().map(|b| (schema.to_string(), b)).collect();
        while let Some((schema, named)) = next.pop() {
            self.killer.check()?;
            all.add(&named.variables);
            for (kind, calls) in [(Kind::Function, &named.functions), (Kind::Procedure, &named.procedures)] {
                for (its, name) in calls {
                    let key = kind.name(its.as_deref().unwrap_or(&schema), name);
                    if met.insert(key.clone()) && let Some(r) = self.engine.catalog.routine(&key).await? {
                        next.push((r.schema.clone(), r.program.named(&r.body)));
                    }
                }
            }
            // What it changes has triggers of its own.
            for (its, name) in &named.changed {
                let key = (its.as_ref().unwrap_or(&schema).clone(), name.clone());
                if changed.contains(&key) {
                    continue;
                }
                match self.engine.catalog.relation(&key.0, &key.1).await?.as_deref() {
                    Some(Relation::Table(t)) => next.extend(t.triggers.iter().map(|t| (key.0.clone(), t.program.named(&t.body)))),
                    Some(Relation::View(v)) => next.push((v.schema.clone(), Arc::new(Named::of_view(&v.query)))),
                    _ => {}
                }
                changed.insert(key);
            }
        }
        Ok(all)
    }

    pub(crate) fn fresh_warnings(&self) -> Warnings {
        Warnings { max: self.vars.number("max_error_count") as usize, ..Warnings::default() }
    }

    /// The error is among what SHOW WARNINGS says already.
    pub(crate) fn noted(&self, e: &Error) -> bool {
        self.warnings.kept.iter().any(|w| w.level == mysql_types::error::Level::Error && w.code == e.code && w.message == e.message && w.signal == e.signal)
    }

    /// A value as a variable or a parameter has it: as INSERT would store it.
    fn converted(&mut self, v: &Value, from: &Type, to: &Type, name: &str) -> Result<Value> {
        let mut env = self.env();
        env.writing = true;
        // (An exact number goes into a text with the digits that it has, as into a column: `typing::with_its_digits`.)
        let its = (to.is_string() && from.kind == mysql_types::Kind::Decimal).then(|| Type { scale: mysql_types::types::NOT_FIXED, ..from.clone() });
        let out = cast::store(v, its.as_ref().unwrap_or(from), to, name, &mut env);
        self.keep_env(env);
        out
    }

    /// `SET name = value` and `SET NEW.name = value`, for [`State::has`].
    pub(crate) fn assign(&mut self, base: Option<&Ident>, name: &Ident, v: &Value, from: &Type) -> Result<()> {
        let undeclared = || Error::new(1327, format!("Undeclared variable: {}", name.name));
        let frame = self.programs.locals().ok_or_else(undeclared)?;
        let Some(side) = base else {
            let old = frame.variable(&name.name).ok_or_else(undeclared)?;
            let (ty, before) = (old.ty.clone(), old.value.holds());
            let v = self.converted(v, from, &ty, &name.name);
            let frame = &mut self.programs.call().frame;
            frame.give(before);
            // One that can't be is NULL from here on, for whoever handles the error.
            let (v, out) = v.map_or_else(|e| (Value::Null, Err(e)), |v| (v.own(), Ok(())));
            frame.charge(v.holds())?;
            let its = frame.scopes.iter_mut().rev().flat_map(|s| s.variables.iter_mut().rev()).find(|x| same_name(&x.name, &name.name));
            its.expect("it was there").value = v;
            return out;
        };
        let row = frame.row.as_ref().ok_or_else(undeclared)?;
        let Some((new, at)) = row.find(&side.name, &name.name)? else { return Err(undeclared()) };
        if !new {
            return Err(Error::new(1362, "Updating of OLD row is not allowed in trigger"));
        }
        if !row.before {
            return Err(Error::new(1362, "Updating of NEW row is not allowed in after trigger"));
        }
        let (ty, column) = (row.types[at].clone(), row.table.columns[at].name.clone());
        self.rights.shared_column(&name_of(&row.table), &column, Privileges::UPDATE)?;
        let v = self.converted(v, from, &ty, &column)?;
        if let Some(r) = self.programs.call().frame.row.as_mut().and_then(|r| r.new.as_mut()) {
            r[at] = v;
        }
        Ok(())
    }
}

impl Cx<'_> {
    /// Lend the nested session what it shares with this statement, or take it back.
    fn swap(&mut self) {
        let Some(inner) = self.inner.as_deref_mut() else { return };
        std::mem::swap(self.user_vars, &mut inner.user_vars);
        if let Some(l) = self.locks.as_deref_mut() {
            std::mem::swap(l, &mut inner.user_locks);
        }
    }

    /// Call a stored function.
    pub async fn call(&mut self, call: &crate::plan::StoredCall, args: Vec<(Value, Type)>) -> Result<Value> {
        self.swap();
        let Some(inner) = self.inner.as_deref_mut() else { return Err(Error::unsupported("a stored function here")) };
        let out = inner.function(call, args).await;
        let warnings = std::mem::take(&mut inner.warnings);
        self.swap();
        if out.is_ok() {
            warnings.kept.into_iter().for_each(|w| self.env.warnings.add(w));
        }
        out
    }
}
