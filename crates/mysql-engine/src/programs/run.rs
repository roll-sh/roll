//! Running a program: one step after the other, and which handler an error goes to.

use super::conditions::{NO_DATA, class_of};
use super::steps::{self, Condition, Place, Step, Steps, What};
use super::{Body, Cursor, Entry, Frame, Handling, Program, Scope, Variable};
use crate::access::privilege::Privileges;
use crate::api::{Column, Done, Sink, Sure};
use crate::catalog::programs::Kind;
use crate::catalog::shelf::Compiled;
use crate::catalog::{Made, ParamMode, Routine};
use crate::ddl;
use crate::family::name_of;
use crate::names::Mode;
use crate::plan::{Origin, Output, StoredCall};
use crate::session::Session;
use crate::statement::asks_about_the_last;
use async_trait::async_trait;
use futures::future::BoxFuture;
use mysql_parser::ast::{self, ExprKind, Ident, IntoVar, StatementKind};
use mysql_types::error::{Level, Warning};
use mysql_types::{Coercibility, Error, Result, Row, Type, Value, cast};
use std::pin::Pin;
use std::task::{Context, Poll};

/// Steps between two looks at what else the node has to do.
const TURN: u32 = 256;

/// Where a program's results go.
pub struct Answers<'a> {
    to: To<'a>,
    /// A result's columns were sent, and its end not yet.
    open: bool,
    /// The client is gone: no handler is for that.
    gone: bool,
}

enum To<'a> {
    /// CALL's: each result, and one more answer at the end.
    Client(&'a mut dyn Sink),
    /// A trigger or a function has nobody to answer.
    Nobody(&'static str),
}

impl Answers<'_> {
    /// For a function or a trigger, by that name.
    pub fn nobody(what: &'static str) -> Self {
        Answers { to: To::Nobody(what), open: false, gone: false }
    }

    fn sent(&mut self, out: Result<()>) -> Result<()> {
        self.gone |= out.is_err();
        out
    }
}

#[async_trait]
impl Sink for Answers<'_> {
    async fn columns(&mut self, columns: &[Column]) -> Result<()> {
        let out = match &mut self.to {
            To::Client(s) => s.columns(columns).await,
            To::Nobody(what) => return Err(steps::no_result(what)),
        };
        self.open = true;
        self.sent(out)
    }

    async fn rows(&mut self, rows: &[Vec<Value>]) -> Result<()> {
        let out = match &mut self.to {
            To::Client(s) => s.rows(rows).await,
            To::Nobody(_) => Ok(()),
        };
        self.sent(out)
    }

    async fn rows_of(&mut self, rows: &[Vec<Value>], sure: Sure<'_>) -> Result<()> {
        let out = match &mut self.to {
            To::Client(s) => s.rows_of(rows, sure).await,
            To::Nobody(_) => Ok(()),
        };
        self.sent(out)
    }

    /// The end of a result. A statement without one is no answer of CALL's.
    async fn done(&mut self, done: &Done) -> Result<()> {
        let To::Client(s) = &mut self.to else { return Ok(()) };
        if !std::mem::take(&mut self.open) {
            return Ok(());
        }
        let mut done = done.clone();
        done.status.more_results = true;
        let out = s.done(&done).await;
        self.sent(out)
    }
}

/// A future whose polls have stack enough, however many programs are in each other.
struct Deep<'a, T>(BoxFuture<'a, T>);

impl<T> Future for Deep<'_, T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        // One program's statement at work is many futures in each other, hundreds of kilobytes in a debug
        // build. The next program begins with as much again.
        crate::walk::stack(crate::walk::STEP_STACK, crate::walk::MORE_STACK, || self.0.as_mut().poll(cx))
    }
}

enum Next {
    /// The step to go on with; and whether this one warned, for a handler of warnings.
    Step(usize, bool),
    /// RETURN's value.
    Returned(Value),
}

impl Body for Routine {
    fn compiled(&self) -> &Compiled {
        &self.program
    }

    fn made(&self) -> &Made {
        &self.made
    }

    fn source(&self) -> Vec<u8> {
        let (kind, returns) = if self.returns.is_some() { ("FUNCTION", " RETURNS INT") } else { ("PROCEDURE", "") };
        format!("CREATE {kind} p({}){returns} {}", self.params_text, self.body).into_bytes()
    }

    fn steps(&self, s: &StatementKind) -> Result<Steps> {
        let StatementKind::CreateRoutine(c) = s else { return Err(broken()) };
        let names: Vec<String> = self.params.iter().map(|p| p.name.clone()).collect();
        let place = if self.returns.is_some() { Place::Function } else { Place::Procedure };
        steps::compile(&c.body, place, &names)
    }
}

pub fn broken() -> Error {
    Error::new(1457, "Failed to load a stored program: its definition in the catalog can't be read")
}

/// Where an OUT parameter's value goes.
enum Target<'a> {
    User(&'a Ident),
    Local(Option<&'a Ident>, &'a Ident),
    /// `?`: the variable that `EXECUTE … USING` gave for it, or a row of its own for the client.
    Param(u32),
}

impl Session {
    /// `CALL name(args)`
    pub(crate) async fn call(&mut self, name: &ast::ObjectName, args: &[ast::Expr], params: &[(Value, Type)], more: bool, sink: &mut dyn Sink) -> Result<()> {
        let using = self.programs.using.take();
        let n = self.full_name(name)?;
        let key = Kind::Procedure.name(&n.schema, &n.name);
        let held = self.lock_name(key.clone(), Mode::Use).await?;
        let r = self.engine.catalog.routine(&key).await?;
        let r = r.ok_or_else(|| Error::new(1305, format!("PROCEDURE {}.{} does not exist", n.schema, n.name)))?;
        if r.params.len() != args.len() {
            return Err(crate::bind::wrong_arguments(&r, args.len()));
        }
        let mut given = Vec::with_capacity(args.len());
        let mut back = Vec::new();
        for (at, (p, a)) in r.params.iter().zip(args).enumerate() {
            let ty = p.ty.to_type()?;
            if p.mode != ParamMode::In {
                let target = self.target(a).ok_or_else(|| Error::new(1414, format!("OUT or INOUT argument {} for routine {} is not a variable or NEW pseudo-variable in BEFORE trigger", at + 1, r.full_name())))?;
                if let (Target::Local(Some(_), column), Some(row)) = (&target, self.programs.locals().and_then(|f| f.row.as_ref())) {
                    self.rights.shared_column(&name_of(&row.table), &column.name, Privileges::UPDATE)?;
                }
                back.push((at, target));
            }
            let value = match p.mode {
                ParamMode::Out => Value::Null,
                _ => {
                    let (v, from) = self.value_kept(a, params).await?;
                    self.converted(&v, &from, &ty, &p.name)?
                }
            };
            given.push(Variable { name: p.name.clone(), ty, value });
        }
        let program = self.compiled(&*r).await?;
        let entry = Entry { name: key, procedure: Some(&r.name), made: &r.made, schema: &r.schema, invoker: r.invoker, returns: None, held: Some(held) };
        self.enter(entry, program, Frame::with(given)?)?;
        self.row_count = 0;
        // What the arguments warned of is the CALL's own, whatever its statements say after.
        let mut warnings = self.warnings.clone();
        let mut answers = Answers { to: To::Client(sink), open: false, gone: false };
        let out = self.steps(&mut answers).await;
        let mut frame = self.leave();
        out?;
        if warnings.count > 0 {
            warnings.count += self.warnings.count - self.warnings.kept.len() as u64;
            std::mem::take(&mut self.warnings).kept.into_iter().for_each(|w| warnings.add(w));
            self.warnings = warnings;
        }
        // What the last statement said of its rows is what CALL says.
        let affected = self.row_count.max(0);
        let mut for_client = Vec::new();
        for (at, target) in back {
            let name = frame.scopes[0].variables[at].name.clone();
            let v = &mut frame.scopes[0].variables[at];
            let (value, ty) = (std::mem::replace(&mut v.value, Value::Null), v.ty.clone());
            match target {
                Target::User(name) => self.give(&IntoVar::User(name.clone()), value, ty)?,
                Target::Local(base, name) => self.assign(base, name, &value, &ty)?,
                Target::Param(n) => match using.as_ref().map(|u| u.get(n as usize)) {
                    Some(v) => self.give(&IntoVar::User(v.ok_or_else(broken)?.clone()), value, ty)?,
                    None => for_client.push((Output { name, strength: Coercibility::Implicit, ty, nullable: true, source: None, origin: Origin::Computed, handed: None }, value)),
                },
            }
        }
        if !for_client.is_empty() {
            let (titles, mut row): (Vec<Output>, Row) = for_client.into_iter().unzip();
            let results = self.vars.results();
            let titles: Vec<_> = titles.iter().map(|o| crate::statement::column(o, results)).collect();
            let env = self.env();
            row.iter_mut().zip(&titles).for_each(|(v, c)| crate::statement::shown(v, &c.ty, results.map(|r| r.charset()), &env));
            sink.columns(&titles).await?;
            sink.rows(&[row]).await?;
            let mut done = self.done(true);
            done.status.out_params = true;
            sink.done(&done).await?;
        }
        self.row_count = affected;
        sink.done(&Done { affected_rows: affected as u64, ..self.done(more) }).await
    }

    fn target<'a>(&self, e: &'a ast::Expr) -> Option<Target<'a>> {
        match &e.kind {
            ExprKind::UserVar(name) => Some(Target::User(name)),
            ExprKind::Param(n) => Some(Target::Param(*n)),
            ExprKind::Column(c) if c.schema.is_none() && self.programs.has(c.table.as_ref(), &c.name) => Some(Target::Local(c.table.as_ref(), &c.name)),
            _ => None,
        }
    }

    /// A stored function's answer, in the [`Session::nested`] session of the statement that calls it.
    pub(super) fn function<'s>(&'s mut self, call: &'s StoredCall, args: Vec<(Value, Type)>) -> BoxFuture<'s, Result<Value>> {
        Box::pin(async move {
            let r = &*call.routine;
            let mut given = Vec::with_capacity(args.len());
            for (p, (v, from)) in r.params.iter().zip(args) {
                let ty = p.ty.to_type()?;
                let value = self.converted(&v, &from, &ty, &p.name)?;
                given.push(Variable { name: p.name.clone(), ty, value });
            }
            let returns = r.returns.as_ref().ok_or_else(broken)?.to_type()?;
            let entry = Entry {
                name: Kind::Function.name(&r.schema, &r.name), procedure: None, made: &r.made, schema: &r.schema, invoker: r.invoker,
                returns: Some((returns, call.text.clone())), held: None,
            };
            let (id, rows) = (self.last_insert_id, self.row_count);
            // In a view it is the view's definer who calls it.
            let caller = call.by.as_ref().map(|by| self.rights.of_definer(&self.accounts, by)).transpose()?;
            let before = caller.map(|c| std::mem::replace(&mut self.rights, c));
            let entered = self.called(r).await.and_then(|p| self.enter(entry, p, Frame::with(given)?));
            let out = match entered {
                Ok(()) => {
                    let out = self.steps(&mut Answers::nobody("function")).await;
                    self.leave();
                    out
                }
                Err(e) => Err(e),
            };
            if let Some(b) = before {
                self.rights = b;
            }
            (self.last_insert_id, self.row_count) = (id, rows);
            out?.ok_or_else(|| Error::new(1321, format!("FUNCTION {} ended without RETURN", r.name)))
        })
    }

    /// Run the program that was entered last. A function's answer, or `None` at the end.
    pub(super) fn steps<'s>(&'s mut self, sink: &'s mut Answers<'_>) -> BoxFuture<'s, Result<Option<Value>>> {
        Box::pin(Deep(Box::pin(async move {
            let program = self.programs.call().program.clone();
            let steps = &program.steps;
            let mut at = 0;
            let mut turn = 0;
            while let Some(step) = steps.steps.get(at) {
                self.killer.check()?;
                turn += 1;
                if turn % TURN == 0 {
                    tokio::task::yield_now().await;
                }
                self.programs.call().frame.close_to(step.depth + 1);
                let (cause, resume) = match self.step(&program, step, at, sink).await {
                    Ok(Next::Returned(v)) => return Ok(Some(v)),
                    Ok(Next::Step(next, warned)) => {
                        at = next;
                        if !warned {
                            continue;
                        }
                        let found = self.warnings.kept.iter().filter(|w| w.level != Level::Note).find(|w| handler(steps, step.group, w).is_some());
                        let Some(w) = found else { continue };
                        (w.clone(), next)
                    }
                    Err(e) => {
                        if !self.noted(&e) {
                            self.warnings = self.fresh_warnings();
                            self.note(&e);
                        }
                        // Nor that the statement around it begins again for want of memory.
                        if e.code == 1041 && self.programs.nested.is_some() && self.killer.place().begins_again().is_some() {
                            return Err(e);
                        }
                        // Nobody handles that the statement was killed, or that its time is over.
                        if sink.gone || matches!(e.code, 1053 | 1317 | 1927 | 3024) {
                            return Err(e);
                        }
                        let w = Warning { level: Level::Error, code: e.code, message: e.message.clone(), signal: e.signal.clone() };
                        if handler(steps, step.group, &w).is_none() {
                            return Err(e);
                        }
                        (w, step.after)
                    }
                };
                // A result that broke off ends here for the client.
                if sink.open {
                    sink.done(&self.done(true)).await?;
                }
                let (group, h) = handler(steps, step.group, &cause).expect("looked for above");
                let stacked = self.warnings.clone();
                self.counts_now.1 = 0;
                let frame = &mut self.programs.call().frame;
                let inside = frame.scopes.split_off(group.depth + 1);
                let exit = h.exit.then_some((h.end, group.handling));
                frame.handling.push(Handling { inside, resume, exit, cause, stacked });
                at = h.start;
            }
            Ok(None)
        })))
    }

    async fn step(&mut self, program: &Program, step: &Step, at: usize, sink: &mut Answers<'_>) -> Result<Next> {
        let next = at + 1;
        // A statement of the program's own replaces what is known of warnings only when it has some.
        let before = match &step.what {
            What::Run(s) => {
                self.run(s, bytes::Bytes::copy_from_slice(s.span.of(&program.source)), &[], true, sink).await?;
                let warned = !asks_about_the_last(&s.kind) && self.warnings.count > 0;
                return Ok(Next::Step(next, warned));
            }
            _ => {
                // (What the server says to IF and DECLARE is of some statement long ago.)
                self.counts_before = self.counts_now;
                let fresh = self.fresh_warnings();
                std::mem::replace(&mut self.warnings, fresh)
            }
        };
        let mut to = next;
        match &step.what {
            What::Run(_) => unreachable!("run above"),
            What::Enter { cursors } => {
                let cursors = (0..*cursors).map(|_| None).collect();
                self.programs.call().frame.scopes.push(Scope { variables: vec![], cursors });
            }
            What::Declare(d) => {
                let name = &d.names[0].name;
                let (ty, _) = ddl::data_type(&d.ty, name, self.vars.collation("collation_database"), &mut self.env())?;
                let value = match &d.default {
                    None => Ok(Value::Null),
                    Some(e) => self.value_kept(e, &[]).await.and_then(|(v, from)| self.converted(&v, &from, &ty, name)),
                };
                // Without a default it's declared all the same, for whoever handles that.
                for n in &d.names {
                    let v = value.as_ref().map_or(Value::Null, Value::clone);
                    self.programs.call().frame.declare(&n.name, ty.clone(), v)?;
                }
                value?;
            }
            What::Operand(e) => {
                let (v, ty) = self.value(e).await?;
                self.programs.call().frame.declare(steps::OPERAND, ty, v)?;
            }
            What::Unless(e, other) => {
                let (v, ty) = self.value(e).await?;
                let mut env = self.env();
                let truth = cast::to_bool(&v, &ty, &mut env);
                self.keep_env(env);
                if truth? != Some(true) {
                    to = *other;
                }
            }
            What::Jump(other) => to = *other,
            What::Return(e) => {
                let (v, from) = self.value_kept(e, &[]).await?;
                let (ty, text) = self.programs.call().returns.clone().ok_or_else(broken)?;
                // What it warns of is the caller's to know.
                return self.converted(&v, &from, &ty, &text).map(Next::Returned);
            }
            What::Open(c, q) => {
                if self.cursor(*c).is_some() {
                    return Err(Error::new(1325, "Cursor is already open"));
                }
                let (rows, columns) = self.small_query(q, &[], Default::default(), usize::MAX).await?;
                let bytes = rows.iter().map(|r| crate::exec::work::row_size(r)).sum();
                self.programs.call().frame.charge(bytes)?;
                *self.cursor(*c) = Some(Cursor { rows: rows.into_iter(), types: columns.into_iter().map(|c| c.ty).collect(), bytes });
            }
            What::Fetch(c, into) => {
                let cursor = self.cursor(*c).as_mut().ok_or_else(not_open)?;
                if cursor.types.len() != into.len() {
                    return Err(Error::new(1328, "Incorrect number of FETCH variables"));
                }
                let row = cursor.rows.next().ok_or_else(|| Error::new(1329, NO_DATA))?;
                let types = cursor.types.clone();
                for ((name, v), ty) in into.iter().zip(row).zip(types) {
                    // (A cursor keeps its rows, and a number in them has the digits of its column.)
                    let v = match v {
                        Value::Decimal(d) if ty.scale <= 30 => Value::Decimal(d.round(ty.scale).unwrap_or(d)),
                        v => v,
                    };
                    self.assign(None, name, &v, &ty)?;
                }
            }
            What::Close(c) => {
                let closed = self.cursor(*c).take().ok_or_else(not_open)?;
                let frame = &mut self.programs.call().frame;
                frame.give(closed.bytes);
            }
            What::NoCase => return Err(Error::new(1339, "Case not found for CASE statement")),
            What::HandlerEnd => {
                let frame = &mut self.programs.call().frame;
                let h = frame.handling.pop().expect("a handler is at work");
                to = match h.exit {
                    Some((end, handling)) => {
                        frame.handling.truncate(handling);
                        h.inside.iter().for_each(|s| frame.forget(s));
                        end
                    }
                    None => {
                        frame.scopes.extend(h.inside);
                        h.resume
                    }
                };
                // What was handled is over; what the handler's own statements said stays.
                self.warnings = if before.kept == h.stacked.kept { self.fresh_warnings() } else { before };
                return Ok(Next::Step(to, false));
            }
        }
        if self.warnings.count > 0 {
            return Ok(Next::Step(to, true));
        }
        self.warnings = before;
        Ok(Next::Step(to, false))
    }

    async fn value(&mut self, e: &ast::Expr) -> Result<(Value, Type)> {
        Ok(self.values(std::slice::from_ref(e), &[]).await?.pop().expect("one value"))
    }

    fn cursor(&mut self, c: steps::CursorAt) -> &mut Option<Cursor> {
        // The parameters are before the first block.
        &mut self.programs.call().frame.scopes[c.block + 1].cursors[c.nth]
    }
}

impl Frame {
    fn with(mut params: Vec<Variable>) -> Result<Frame> {
        let mut f = Frame::default();
        params.iter_mut().for_each(|p| p.value.keep());
        f.charge(params.iter().map(|p| p.value.holds()).sum())?;
        f.scopes.push(Scope { variables: params, cursors: vec![] });
        Ok(f)
    }
}

fn not_open() -> Error {
    Error::new(1326, "Cursor is not open")
}

/// The handler for a condition: of the innermost block that has one for it, and there the one that
/// names it most closely.
fn handler<'a>(steps: &'a steps::Steps, group: Option<usize>, w: &Warning) -> Option<(&'a steps::Group, &'a steps::Handler)> {
    let state = w.sqlstate();
    let closeness = |c: &Condition| {
        let fits = match c {
            Condition::Code(n) => return (*n == w.code).then_some(0),
            Condition::State(s) => return (&s[..] == state.as_bytes()).then_some(1),
            Condition::NotFound => class_of(state) == "02",
            Condition::Warning => class_of(state) == "01" || w.level == Level::Warning && class_of(state) != "02",
            Condition::Exception => w.level == Level::Error && !matches!(class_of(state), "00" | "01" | "02"),
        };
        fits.then_some(2)
    };
    let mut at = group;
    while let Some(g) = at {
        let g = &steps.groups[g];
        let best = g.handlers.iter().filter_map(|h| Some((h.conditions.iter().filter_map(closeness).min()?, h))).min_by_key(|(c, _)| *c);
        if let Some((_, h)) = best {
            return Some((g, h));
        }
        at = g.outer;
    }
    None
}
