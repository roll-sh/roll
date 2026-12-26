//! A stored program's body as a list of steps.
//!
//! Blocks, loops and handlers become jumps, so that running one needs no recursion whatever its
//! nesting, can stop between any two steps, and a handler's CONTINUE and EXIT are places to go on at.
//!
//! ```text
//! BEGIN                                    0 Enter
//!   DECLARE i INT DEFAULT 0;               1 Declare i
//!   DECLARE EXIT HANDLER FOR 1146 …;       2 Jump 5      3 …the handler     4 HandlerEnd
//!   WHILE i < 3 DO …; END WHILE;           5 Unless i < 3, 8      6 …      7 Jump 5
//! END                                      8
//! ```
//!
//! Each step says how many blocks are open where it stands: a jump out of some needs no steps of
//! its own to close them.

use crate::catalog::same_name;
use mysql_parser::ast::{
    self, Block, ColumnName, ConditionValue, Expr, ExprKind, Ident, ProgramStatement as P, Query, Span, Statement, StatementKind as S,
};
use mysql_types::{Error, Result};
use std::sync::Arc;

/// What a body belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Procedure,
    Function,
    Trigger,
    Event,
}

#[derive(Debug)]
pub struct Steps {
    pub steps: Vec<Step>,
    pub groups: Vec<Group>,
}

#[derive(Debug)]
pub struct Step {
    pub what: What,
    /// Blocks open where it stands.
    pub depth: usize,
    /// Handlers at work where it stands: more than none only in a handler's own statement.
    pub handling: usize,
    /// Where a CONTINUE handler goes on when this one fails: after the statement it is a part of.
    pub after: usize,
    /// The handlers of the innermost block that has any.
    pub group: Option<usize>,
}

/// The handlers one block declares.
#[derive(Debug)]
pub struct Group {
    /// Blocks open in its block, itself counted.
    pub depth: usize,
    /// As [`Step::handling`], where the block stands.
    pub handling: usize,
    pub handlers: Vec<Handler>,
    /// That of the next block out with any.
    pub outer: Option<usize>,
}

#[derive(Debug)]
pub struct Handler {
    pub exit: bool,
    pub conditions: Vec<Condition>,
    /// Its statement's first step.
    pub start: usize,
    /// The step after its block, where EXIT goes on.
    pub end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    Code(u16),
    State([u8; 5]),
    /// SQLSTATEs that begin with 01, 02, and with neither nor 00.
    Warning,
    NotFound,
    Exception,
}

/// A cursor, by the block that declares it.
#[derive(Clone, Copy, Debug)]
pub struct CursorAt {
    /// The block's place among those open.
    pub block: usize,
    /// Its place in the block.
    pub nth: usize,
}

#[derive(Debug)]
pub enum What {
    /// A block begins, with this many cursors.
    Enter { cursors: usize },
    Declare(ast::DeclareVariables),
    /// A CASE statement's operand: a variable nobody can name.
    Operand(Expr),
    Run(Statement),
    Unless(Expr, usize),
    Jump(usize),
    Return(Expr),
    Open(CursorAt, Arc<Query>),
    Fetch(CursorAt, Vec<Ident>),
    Close(CursorAt),
    /// No branch of a CASE fits: 1339.
    NoCase,
    HandlerEnd,
}

/// `what` is a trigger or a function.
pub fn no_result(what: &str) -> Error {
    Error::new(1415, format!("Not allowed to return a result set from a {what}"))
}

/// The name of a CASE operand's variable. No name can be written so.
pub const OPERAND: &str = "\0case";

pub fn compile(body: &Statement, place: Place, params: &[String]) -> Result<Steps> {
    let mut c = Compiler {
        out: Steps { steps: Vec::new(), groups: Vec::new() },
        place,
        scopes: vec![Names { variables: params.to_vec(), ..Names::default() }],
        labels: Vec::new(),
        depth: 0,
        handling: 0,
        group: None,
    };
    c.statement(body)?;
    Ok(c.out)
}

#[derive(Default)]
struct Names {
    variables: Vec<String>,
    conditions: Vec<(String, ConditionValue)>,
    cursors: Vec<(String, Arc<Query>)>,
}

struct Label {
    name: String,
    /// Where ITERATE goes, for a loop.
    start: usize,
    /// LEAVE's jumps, whose target is known at the end.
    leaves: Vec<usize>,
}

struct Compiler {
    out: Steps,
    place: Place,
    /// The parameters, then each open block's names.
    scopes: Vec<Names>,
    labels: Vec<Label>,
    depth: usize,
    handling: usize,
    group: Option<usize>,
}

impl Compiler {
    fn here(&self) -> usize {
        self.out.steps.len()
    }

    /// One more step; alone, it is a statement by itself.
    fn step(&mut self, what: What) -> usize {
        let at = self.here();
        self.out.steps.push(Step { what, depth: self.depth, handling: self.handling, after: at + 1, group: self.group });
        at
    }

    /// Steps `parts` go on after the whole statement, which ends here.
    fn ends_here(&mut self, parts: &[usize]) {
        let here = self.here();
        for p in parts {
            self.out.steps[*p].after = here;
        }
    }

    /// The jump at `at` goes here.
    fn lands_here(&mut self, at: usize) {
        let here = self.here();
        match &mut self.out.steps[at].what {
            What::Jump(to) | What::Unless(_, to) => *to = here,
            _ => unreachable!("only jumps land"),
        }
    }

    fn statement(&mut self, s: &Statement) -> Result<()> {
        // A tree's levels are bounded, our frames are not small.
        crate::walk::deeper(|| self.statement_here(s))
    }

    fn statements(&mut self, list: &[Statement]) -> Result<()> {
        list.iter().try_for_each(|s| self.statement(s))
    }

    fn statement_here(&mut self, s: &Statement) -> Result<()> {
        let S::Program(p) = &s.kind else {
            let s = self.checked(s)?;
            self.step(What::Run(s));
            return Ok(());
        };
        match &**p {
            P::Block(b) => self.block(b)?,
            P::If { branches, otherwise } => {
                let (mut tests, mut ends) = (Vec::new(), Vec::new());
                for (condition, body) in branches {
                    let test = self.step(What::Unless(condition.clone(), 0));
                    tests.push(test);
                    self.statements(body)?;
                    ends.push(self.step(What::Jump(0)));
                    self.lands_here(test);
                }
                self.statements(otherwise.as_deref().unwrap_or_default())?;
                ends.into_iter().for_each(|e| self.lands_here(e));
                self.ends_here(&tests);
            }
            P::Case { operand, branches, otherwise } => self.case(operand.as_ref(), branches, otherwise.as_deref())?,
            P::Loop { label, body } => {
                let start = self.here();
                self.labelled(label.as_ref(), start, |c| {
                    c.statements(body)?;
                    c.step(What::Jump(start));
                    Ok(())
                })?;
            }
            P::While { label, condition, body } => {
                let start = self.here();
                self.labelled(label.as_ref(), start, |c| {
                    let test = c.step(What::Unless(condition.clone(), 0));
                    c.statements(body)?;
                    c.step(What::Jump(start));
                    c.lands_here(test);
                    c.ends_here(&[test]);
                    Ok(())
                })?;
            }
            P::Repeat { label, body, until } => {
                let start = self.here();
                self.labelled(label.as_ref(), start, |c| {
                    c.statements(body)?;
                    c.step(What::Unless(until.clone(), start));
                    Ok(())
                })?;
            }
            P::Leave(name) => {
                let at = self.step(What::Jump(0));
                // The parser knows the label is there.
                if let Some(l) = self.labels.iter_mut().rev().find(|l| same_name(&l.name, &name.name)) {
                    l.leaves.push(at);
                }
            }
            P::Iterate(name) => {
                let start = self.labels.iter().rev().find(|l| same_name(&l.name, &name.name)).map_or(0, |l| l.start);
                self.step(What::Jump(start));
            }
            P::Return(value) => {
                self.step(What::Return(value.clone()));
            }
            P::Open(name) => {
                let (at, query) = self.cursor(name)?;
                self.step(What::Open(at, query));
            }
            P::Fetch { cursor, into } => {
                let (at, _) = self.cursor(cursor)?;
                into.iter().try_for_each(|v| self.declared(v))?;
                self.step(What::Fetch(at, into.clone()));
            }
            P::Close(name) => {
                let (at, _) = self.cursor(name)?;
                self.step(What::Close(at));
            }
        }
        Ok(())
    }

    /// `f`'s steps, which `name` LEAVEs to their end.
    fn labelled(&mut self, name: Option<&Ident>, start: usize, f: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let Some(name) = name else { return f(self) };
        self.labels.push(Label { name: name.name.clone(), start, leaves: Vec::new() });
        let out = f(self);
        let label = self.labels.pop().expect("pushed above");
        label.leaves.into_iter().for_each(|l| self.lands_here(l));
        out
    }

    fn case(&mut self, operand: Option<&Expr>, branches: &[(Expr, Vec<Statement>)], otherwise: Option<&[Statement]>) -> Result<()> {
        let mut parts = Vec::new();
        if let Some(e) = operand {
            self.step(What::Enter { cursors: 0 });
            self.depth += 1;
            self.scopes.push(Names::default());
            parts.push(self.step(What::Operand(e.clone())));
        }
        let mut ends = Vec::new();
        for (when, body) in branches {
            let condition = if operand.is_some() { is_operand(when) } else { when.clone() };
            let test = self.step(What::Unless(condition, 0));
            parts.push(test);
            self.statements(body)?;
            ends.push(self.step(What::Jump(0)));
            self.lands_here(test);
        }
        match otherwise {
            Some(body) => self.statements(body)?,
            None => parts.push(self.step(What::NoCase)),
        }
        if operand.is_some() {
            self.depth -= 1;
            self.scopes.pop();
        }
        ends.into_iter().for_each(|e| self.lands_here(e));
        self.ends_here(&parts);
        Ok(())
    }

    fn block(&mut self, b: &Block) -> Result<()> {
        let start = self.here();
        self.labelled(b.label.as_ref(), start, |c| c.block_here(b))
    }

    fn block_here(&mut self, b: &Block) -> Result<()> {
        self.step(What::Enter { cursors: b.cursors.len() });
        self.depth += 1;
        self.scopes.push(Names::default());
        let outer = self.group;
        for d in &b.variables {
            self.step(What::Declare(d.clone()));
            // `DECLARE a INT DEFAULT a` reads the `a` further out.
            let names = d.names.iter().map(|n| n.name.clone());
            self.scope().variables.extend(names);
        }
        for (name, value) in &b.conditions {
            self.scope().conditions.push((name.name.clone(), value.clone()));
        }
        for c in &b.cursors {
            let query = Arc::new((*c.query).clone());
            self.scope().cursors.push((c.name.name.clone(), query));
        }
        let mut group = None;
        if !b.handlers.is_empty() {
            let at = self.out.groups.len();
            self.out.groups.push(Group { depth: self.depth, handling: self.handling, handlers: Vec::new(), outer });
            group = Some(at);
            let over = self.step(What::Jump(0));
            for h in &b.handlers {
                let mut conditions = Vec::with_capacity(h.conditions.len());
                for c in &h.conditions {
                    let c = self.condition(c)?;
                    if conditions.contains(&c) || self.out.groups[at].handlers.iter().any(|h| h.conditions.contains(&c)) {
                        return Err(Error::new(1413, "Duplicate handler declared in the same block"));
                    }
                    conditions.push(c);
                }
                let start = self.here();
                // While it works, only handlers further out do.
                self.handling += 1;
                self.statement(&h.body)?;
                self.step(What::HandlerEnd);
                self.handling -= 1;
                self.out.groups[at].handlers.push(Handler { exit: h.exit, conditions, start, end: 0 });
            }
            self.lands_here(over);
            self.group = group;
        }
        self.statements(&b.body)?;
        self.group = outer;
        self.scopes.pop();
        self.depth -= 1;
        let end = self.here();
        if let Some(at) = group {
            self.out.groups[at].handlers.iter_mut().for_each(|h| h.end = end);
        }
        Ok(())
    }

    fn scope(&mut self) -> &mut Names {
        self.scopes.last_mut().expect("the parameters' at least")
    }

    fn cursor(&self, name: &Ident) -> Result<(CursorAt, Arc<Query>)> {
        // `scopes[0]` is the parameters', which are of no block.
        for (block, s) in self.scopes[1..].iter().enumerate().rev() {
            if let Some(nth) = s.cursors.iter().position(|(n, _)| same_name(n, &name.name)) {
                return Ok((CursorAt { block, nth }, s.cursors[nth].1.clone()));
            }
        }
        Err(Error::new(1324, format!("Undefined CURSOR: {}", name.name)))
    }

    fn declared(&self, name: &Ident) -> Result<()> {
        let there = self.scopes.iter().any(|s| s.variables.iter().any(|v| same_name(v, &name.name)));
        if there { Ok(()) } else { Err(Error::new(1327, format!("Undeclared variable: {}", name.name))) }
    }

    fn named_condition(&self, name: &str) -> Result<&ConditionValue> {
        let found = self.scopes.iter().rev().flat_map(|s| &s.conditions).find(|(n, _)| same_name(n, name));
        found.map(|(_, c)| c).ok_or_else(|| Error::new(1319, format!("Undefined CONDITION: {name}")))
    }

    fn condition(&self, c: &ConditionValue) -> Result<Condition> {
        Ok(match c {
            ConditionValue::ErrorCode(n) => Condition::Code(u16::try_from(*n).unwrap_or(u16::MAX)),
            ConditionValue::SqlState(s) => Condition::State(*s),
            ConditionValue::SqlWarning => Condition::Warning,
            ConditionValue::NotFound => Condition::NotFound,
            ConditionValue::SqlException => Condition::Exception,
            // A condition's value is never a name itself.
            ConditionValue::Named(n) => self.condition(&self.named_condition(&n.name)?.clone())?,
        })
    }

    /// A statement that isn't the program's own: what may not be here is refused when it's made.
    fn checked(&self, s: &Statement) -> Result<Statement> {
        let inside = matches!(self.place, Place::Function | Place::Trigger);
        let what = if self.place == Place::Trigger { "trigger" } else { "function" };
        match &s.kind {
            S::Use(_) => return Err(Error::new(1314, "USE is not allowed in stored procedures")),
            S::LockTables(_) => return Err(Error::new(1314, "LOCK TABLES is not allowed in stored procedures")),
            S::UnlockTables => return Err(Error::new(1314, "UNLOCK TABLES is not allowed in stored procedures")),
            S::CreateRoutine(_) | S::CreateTrigger(_) | S::CreateEvent(_) => {
                let what = match &s.kind {
                    S::CreateRoutine(r) if r.returns.is_some() => "FUNCTION",
                    S::CreateRoutine(_) => "PROCEDURE",
                    S::CreateTrigger(_) => "TRIGGER",
                    _ => "EVENT",
                };
                return Err(Error::new(1303, format!("Can't create a {what} from within another stored routine")));
            }
            S::Set(items) => {
                for i in items {
                    if let ast::SetItem::Variable { scope: None, base: None, name, .. } = i {
                        if self.declared(name).is_err() {
                            crate::vars::exists(&name.name)?;
                        }
                    }
                }
            }
            S::LoadData(_) => return Err(Error::new(1314, "LOAD DATA is not allowed in stored procedures")),
            S::Query(q) => match &q.into {
                None if inside => return Err(no_result(what)),
                Some(ast::SelectInto::Vars(vars)) => {
                    for v in vars {
                        if let ast::IntoVar::Local(name) = v {
                            self.declared(name)?;
                        }
                    }
                }
                _ => {}
            },
            S::Show(_) | S::Describe { .. } | S::Explain(_) | S::Help(_) | S::TableMaintenance(_) if inside => {
                return Err(no_result(what));
            }
            S::Prepare { .. } | S::Execute { .. } | S::Deallocate(_) if inside => {
                return Err(Error::new(1336, "Dynamic SQL is not allowed in stored function or trigger"));
            }
            _ if inside && commits(&s.kind) => {
                return Err(super::ends_transaction());
            }
            S::Signal { resignal, condition: Some(ConditionValue::Named(name)), items } => {
                let condition = self.named_condition(&name.name)?.clone();
                if !matches!(condition, ConditionValue::SqlState(_)) {
                    return Err(Error::new(1646, "SIGNAL/RESIGNAL can only use a CONDITION defined with SQLSTATE"));
                }
                let kind = S::Signal { resignal: *resignal, condition: Some(condition), items: items.clone() };
                return Ok(Statement { kind, span: s.span });
            }
            _ => {}
        }
        Ok(s.clone())
    }
}

/// Statements that end a transaction, by themselves or because they define something.
pub fn commits(s: &S) -> bool {
    matches!(
        s,
        S::Begin { .. } | S::Commit(_) | S::Rollback(_) | S::Xa(_) | S::CreateDatabase { .. } | S::AlterDatabase { .. } | S::DropDatabase { .. }
            | S::CreateTable(_) | S::AlterTable(_) | S::DropTable { .. } | S::TruncateTable(_) | S::RenameTable(_) | S::CreateIndex(_)
            | S::DropIndex { .. } | S::CreateView(_) | S::AlterView(_) | S::DropView { .. } | S::CreateTrigger(_) | S::DropTrigger { .. }
            | S::CreateRoutine(_) | S::AlterRoutine { .. } | S::DropRoutine { .. } | S::CreateEvent(_) | S::AlterEvent(_)
            | S::DropEvent { .. } | S::CreateUser(_) | S::AlterUser(_) | S::DropUser { .. } | S::RenameUser(_) | S::CreateRole { .. }
            | S::DropRole { .. } | S::SetPassword(_) | S::Grant(_) | S::Revoke(_) | S::LockTables(_) | S::Flush { .. }
    )
}

/// `operand = when`
fn is_operand(when: &Expr) -> Expr {
    let name = Ident { name: OPERAND.into(), span: Span::default() };
    let operand = Expr { kind: ExprKind::Column(ColumnName { schema: None, table: None, name }), span: when.span };
    let kind = ExprKind::Binary { op: ast::BinaryOp::Eq, left: Box::new(operand), right: Box::new(when.clone()) };
    Expr { kind, span: when.span }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(body: &str) -> Result<Steps> {
        let sql = format!("CREATE PROCEDURE p() {body}");
        let parsed = mysql_parser::parse(sql.as_bytes(), &Default::default()).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let S::CreateRoutine(r) = parsed.statement.kind else { panic!("{sql}") };
        compile(&r.body, Place::Procedure, &[])
    }

    /// The steps by kind, with where each jumps.
    fn shape(body: &str) -> String {
        let s = steps(body).unwrap();
        let one = |s: &Step| match &s.what {
            What::Enter { .. } => "enter".into(),
            What::Declare(_) => "declare".into(),
            What::Operand(_) => "operand".into(),
            What::Run(_) => "run".into(),
            What::Unless(_, to) => format!("unless>{to}"),
            What::Jump(to) => format!("jump>{to}"),
            What::Return(_) => "return".into(),
            What::Open(..) => "open".into(),
            What::Fetch(..) => "fetch".into(),
            What::Close(_) => "close".into(),
            What::NoCase => "nocase".into(),
            What::HandlerEnd => "end".into(),
        };
        s.steps.iter().map(one).collect::<Vec<String>>().join(" ")
    }

    #[test]
    fn loops_and_branches_are_jumps() {
        assert_eq!(shape("IF 1 THEN DO 1; ELSEIF 2 THEN DO 2; ELSE DO 3; END IF"), "unless>3 run jump>7 unless>6 run jump>7 run");
        assert_eq!(shape("WHILE 1 DO DO 1; END WHILE"), "unless>3 run jump>0");
        assert_eq!(shape("REPEAT DO 1; UNTIL 1 END REPEAT"), "run unless>0");
        assert_eq!(shape("a: LOOP LEAVE a; ITERATE a; END LOOP"), "jump>3 jump>0 jump>0");
        assert_eq!(shape("a: BEGIN DO 1; LEAVE a; DO 2; END"), "enter run jump>4 run");
        assert_eq!(shape("CASE 1 WHEN 1 THEN DO 1; END CASE"), "enter operand unless>5 run jump>6 nocase");
    }

    #[test]
    fn a_handler_stands_before_the_body_and_knows_where_its_block_ends() {
        let body = "BEGIN DECLARE i INT; DECLARE EXIT HANDLER FOR NOT FOUND DO 9; BEGIN DO 1; END; DO 2; END";
        assert_eq!(shape(body), "enter declare jump>5 run end enter run run");
        let s = steps(body).unwrap();
        let h = &s.groups[0].handlers[0];
        assert_eq!((h.start, h.end, h.exit), (3, 8, true));
        assert_eq!(s.steps.iter().map(|s| s.depth).collect::<Vec<_>>(), [0, 1, 1, 1, 1, 1, 2, 1]);
        assert_eq!(s.steps.iter().map(|s| s.handling).collect::<Vec<_>>(), [0, 0, 0, 1, 1, 0, 0, 0]);
        // The handler's own statement isn't handled by it, the inner block's is.
        assert_eq!((s.steps[3].group, s.steps[6].group), (None, Some(0)));
    }

    #[test]
    fn names_that_are_not_there_are_refused_when_it_is_made() {
        for (body, code) in [
            ("BEGIN OPEN c; END", 1324),
            ("BEGIN DECLARE c CURSOR FOR SELECT 1; FETCH c INTO x; END", 1327),
            ("BEGIN SELECT 1 INTO x; END", 1327),
            ("BEGIN DECLARE a CONDITION FOR 1062; SIGNAL a; END", 1646),
            ("BEGIN DECLARE CONTINUE HANDLER FOR 1062 DO 1; DECLARE CONTINUE HANDLER FOR 1062 DO 1; END", 1413),
            ("USE d", 1314),
        ] {
            assert_eq!(steps(body).unwrap_err().code, code, "{body}");
        }
    }
}
