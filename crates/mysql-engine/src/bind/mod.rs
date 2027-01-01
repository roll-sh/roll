//! From the syntax tree to a plan's expressions: every name found, every node typed.
//!
//! Binding is synchronous. A table it hasn't got is [`Fail::Missing`]: the caller locks and reads
//! it, and binds again (a statement's next run finds them all).
//!
//! **Phases.** In a block that groups, names mean two things: under an aggregate and in WHERE the
//! rows that come in ([`Phase::Input`]), elsewhere the groups that go out ([`Phase::Group`]): the
//! keys, then the aggregates, in the order they were met.

pub mod change;
pub mod depends;
mod expr;
mod grown;
mod json;
pub mod numbering;
mod partitions;
mod params;
pub mod parts;
mod query;
pub mod rules;
mod view;
mod window;
pub use view::{ViewCheck, mergeable};
pub use expr::wrong_arguments;
pub(crate) use query::{counts, unbound};

/// What [`Settings::executes`] is while a statement is only described: its parameters have no values yet.
pub(crate) const PREPARE: &str = "PREPARE";
pub use grown::{Grown, Planned};

use crate::access::account::Known;
use crate::access::named::canonical;
use crate::access::privilege::Privileges;
use crate::access::rights::Rights;
use crate::catalog::{Relation, View, same_name};
use crate::kept::UserVars;
use crate::names::Name;
use crate::programs::{Frame, Functions};
use crate::table_locks::TableLocks;
use crate::plan::{Aggregate, Expr, ExprKind, Output, Query, Source, Subquery, Window};
use crate::typing::{self, Typing};
use mysql_parser::ast::{self, Ident};
use mysql_types::{Env, Error, Type, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

pub enum Fail {
    /// Relations to load, all that were met so far.
    Missing(Vec<Called>),
    Error(Error),
    /// Only parameters, of which nobody has said yet what they are; and what they are then (`params`).
    Open(Box<Type>),
}

impl From<Error> for Fail {
    fn from(e: Error) -> Fail {
        Fail::Error(e)
    }
}

pub type Bound<T> = Result<T, Fail>;

/// A system variable's value and type, by its scope and name.
pub type SystemVariables<'a> = dyn Fn(Option<ast::Scope>, &str) -> Result<(Value, Type), Error> + Sync + 'a;

/// What of the session changes what a statement means.
#[derive(Clone, Copy)]
pub struct Settings<'a> {
    pub env: &'a Env,
    pub reader: &'a Reader,
    pub database: Option<&'a str>,
    pub only_full_group_by: bool,
    /// The statement's text and where in it spans begin to count: `BINARY a` and `CAST(a AS BINARY)` are
    /// one tree. Empty where nothing is said of it any more: a view's, or a long INSERT's after its first rows.
    pub text: (&'a [u8], u32),
    /// What is old in it was said before: when a statement was prepared, or the program was made that it's in.
    pub said: bool,
    pub user_vars: &'a UserVars,
    /// What programs do with them that the statement calls or sets off. `None` if it doesn't write, or takes its rows one by one from a file.
    pub behind: Option<&'a numbering::Behind>,
    /// What they were when this was prepared.
    pub prepared_vars: Option<&'a BTreeMap<String, Option<Type>>>,
    /// What runs a prepared statement, by its name in messages.
    pub executes: &'static str,
    /// Nothing in the statement gives a user variable a value.
    pub given: bool,
    /// A system variable's value now: 1193 for a name that is none.
    pub system: &'a SystemVariables<'a>,
    /// LOCK TABLES'.
    pub locked: &'a TableLocks,
    /// Its temporary tables, which LOCK TABLES says nothing of.
    pub temporary: &'a crate::temporary::Temporary,
    /// The variables of the stored program whose statement this is, bound as constants: each run
    /// binds anew.
    pub locals: Option<&'a Frame>,
    pub functions: &'a Functions,
    /// `CURRENT_USER()`, where it isn't the session's.
    pub user: Option<&'a str>,
    pub grown: &'a Grown,
    pub looks: &'a Arc<crate::planner::Looks>,
}

/// Whose rights names are bound with: the session's, and inside a view its definer's.
pub struct Reader {
    pub rights: Arc<Rights>,
    pub known: Arc<Known>,
    /// In EXPLAIN, which shows what is behind a view: whoever asks, who may read all of that too.
    pub asker: Option<Arc<Rights>>,
}

impl Reader {
    /// Who reads what a view reads.
    fn inside(&self, v: &View) -> Result<Reader, Error> {
        let rights = if v.invoker { self.rights.clone() } else { self.rights.of_definer(&self.known, &v.definer)? };
        Ok(Reader { rights: rights.in_view(), known: self.known.clone(), asker: self.asker.as_ref().map(Rights::in_view) })
    }
}

/// What naming a table in FROM asks for.
#[derive(Clone, Copy, PartialEq)]
pub enum Naming {
    /// Nothing: a definition's own expressions, and a view's columns for who may see the view.
    Free,
    /// SELECT, on the table or on each column that is read.
    Read,
    /// Anything one may do with rows, for the query of a new view: what it reads is asked of its
    /// definer, whenever it is used.
    Any,
    /// The one table an UPDATE or DELETE changes.
    Change(Privileges),
}

/// The relations read so far. `None`: there is none of that name.
pub type Relations = HashMap<Called, Option<Arc<Relation>>>;

/// A name to look up, and where.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Called {
    pub name: Name,
    /// The table that everybody calls so, though the session has a temporary one of that name: a view
    /// means what it meant to who made it.
    pub shared: bool,
}

/// A table's alias and a column's name.
type Named = (String, String);

/// What names turned out to be, by where they stand in the text.
#[derive(Default)]
pub struct Resolved {
    pub columns: HashMap<(u32, u32), Named>,
    pub stars: HashMap<(u32, u32), Vec<Named>>,
    /// The pairs USING and NATURAL compare, by the join's right side.
    pub joins: HashMap<(u32, u32), Vec<(Named, Named)>>,
    /// Tables that are common table expressions.
    pub ctes: BTreeSet<(u32, u32)>,
}

impl Resolved {
    pub fn key(s: ast::Span) -> (u32, u32) {
        (s.start, s.end)
    }
}

/// The columns a SELECT's first items go into: what is calculated there with parameters alone is what that column wants, as in VALUES.
#[derive(Clone, Default)]
struct GoesInto {
    types: Vec<Type>,
    /// Not through the table of a UNION: what is calculated of constants keeps its digits ([`Typing::kept`]).
    at_once: bool,
}

/// Where an expression is in a condition.
#[derive(Clone, Copy, Default, PartialEq)]
enum Stands {
    /// In another expression, or in no condition at all: whether it's false or unknown makes a difference there.
    #[default]
    Within,
    /// A part of the condition where it makes none: beside OR, in HAVING, in the ON of a LEFT JOIN, before IS TRUE, as the condition of IF.
    Part,
    /// The same with a NOT before it.
    Turned,
    /// It is all of WHERE, or a part of its AND.
    Itself,
    /// The same with a NOT before it.
    Not,
}

impl Stands {
    /// What stands in a NOT there.
    fn turned(self) -> Stands {
        match self {
            Stands::Within => Stands::Within,
            Stands::Part => Stands::Turned,
            Stands::Turned => Stands::Part,
            Stands::Itself => Stands::Not,
            Stands::Not => Stands::Itself,
        }
    }
}

pub struct Binder<'a> {
    settings: Settings<'a>,
    types: Typing<'a>,
    pub relations: &'a Relations,
    /// A prepared statement's parameters. Each run binds anew with their values, as constants: the
    /// plan is the one those values ask for. PREPARE binds with none, for the columns' types.
    pub params: &'a [(Value, Type)],
    /// The items of a query that has none itself.
    pub given: Option<&'a [ast::Expr]>,
    /// The blocks around what is being bound, the outermost first.
    blocks: Vec<Block>,
    /// Binding is one piece of work: it looks for KILL, and lets others have the thread, by its expressions.
    work: mysql_types::work::Work,
    /// The columns of the catalog's tables named so far, by where the table is.
    shapes: HashMap<usize, (Arc<crate::catalog::Table>, Arc<Columns>)>,
    /// Common table expressions in sight, the nearest last.
    ctes: Vec<Cte>,
    missing: Vec<Called>,
    /// How many views deep.
    views: u32,
    /// Where those are, to know one that names itself.
    above: Vec<usize>,
    /// The nodes of other views' columns that were copied into this one's, while it is bound among its reader's
    /// tables: it can still be a table of its own. `large` once they were too many.
    copied: Option<usize>,
    large: bool,
    /// What is bound is a view's own query, though no view is around it.
    pub shared: bool,
    /// Things met so far that may differ at every evaluation (`RAND()`, `@a := 1`).
    varying: usize,
    /// Common tables named so far that may differ at every evaluation.
    varying_ctes: usize,
    /// What is bound are the columns of a table that is to be made: `CREATE TABLE … SELECT`.
    pub makes_columns: bool,
    /// So their defaults are asked for, of a view's too. `false`: there is a `:=` somewhere in the statement, and MySQL takes no query in
    /// FROM and no view into the query around it then.
    pub hands_defaults: Option<bool>,
    /// The statement has parameters at all, or variables that are like them.
    has_params: bool,
    /// What the open expression that is bound next is.
    wanted: Option<Type>,
    /// And where it stands.
    sits: params::Sits,
    /// It stands in COALESCE, IF or CASE, which don't look at each of their arguments.
    skipped: bool,
    /// What is open is calculated with as it was sent, whatever is wanted ([`Binder::expr_as_sent`]).
    as_sent: bool,
    /// What IF or CASE hands on is looked up among what a subquery found ([`params::looked_up`]), and whether a text was sent for any of it.
    looks_up: Option<bool>,
    /// What IF or CASE hands on goes to the client as it is ([`params::By::Choice`]).
    hands_out: bool,
    /// What is bound is wanted as a value, not as a condition or a part of one.
    valued: bool,
    /// Where the next SELECT's items go.
    goes_into: GoesInto,
    /// So do those of its derived tables and WITH's, on the way there. (One that is written down has the digits of its type all the same.)
    through: bool,
    /// The statement changes rows, and how. And so many subqueries of expressions stand around what is bound now.
    changes: Option<Privileges>,
    asked: usize,
    /// It has an ORDER BY or a LIMIT: what its WHERE asks a subquery is asked anew for each row ([`crate::digits`]).
    row_by_row: bool,
    /// How the next expression stands in WHERE.
    stands: Stands,
    /// The groups of the next SELECT are written nowhere: [`digits::with_all`].
    unwritten: bool,
    /// Of the next SELECT, or the next set operation's, it is only asked which values there are: IN, ANY, ALL and EXISTS.
    which: bool,
    /// The next SELECT is an EXISTS's that stands so in WHERE: [`digits::of_exists`].
    exists: Stands,
    /// What MySQL would say at prepare of each parameter.
    pub described: BTreeMap<u32, Type>,
    /// Of what was sent to be compared with a DATE, one has a time too (or is the number 0), and another one is no date. MySQL
    /// then prepares the statement anew, and so it's bound anew here: what is no date comes before all days (see [`params`]).
    pub timed: bool,
    pub unfit: bool,
    pub anew: bool,
    /// `NOT (…)` stands around the IN that is bound next.
    turned: bool,
    /// Where the statement's first SELECT stands: the only one that may have SQL_CALC_FOUND_ROWS.
    first: Option<(u32, u32)>,
    /// SELECTs, by where they stand, whose rows are one group because a query inside them asks for an aggregate of theirs:
    /// known when they are bound again.
    grouped: std::collections::HashSet<(u32, u32)>,
    /// It has given a user variable a value.
    pub assigns: bool,
    /// It names a variable that never had a value, which wasn't expected: it is bound once more, by [`Binder::open`].
    pub opens: bool,
    opened: bool,
    /// The variables it names, and what each was. `None`: it never had a value.
    pub vars: BTreeMap<String, Option<Type>>,
    /// A query in FROM of it reads the rows around it, and is made for each.
    lateral: bool,
    /// A table is changed through this view.
    through_view: Option<String>,
    /// Those that it has given a value so far.
    given_vars: BTreeMap<String, mysql_types::Collation>,
    pub naming: Naming,
    /// Warnings of what is old in the text, by where it stands: an expression may be bound more than once.
    pub notes: BTreeMap<u32, (u16, Cow<'static, str>)>,
    /// UPDATE or DELETE: a derived table is read whole before a row changes, so it may read the target.
    rereads: bool,
    /// The block that has to be bound again as groups: an aggregate in a subquery is of its rows.
    regroup: Option<usize>,
    /// How many tables of their own there are around what is bound; and the tables that subqueries outside
    /// of all of them read, by what they are called there. Kept while `rereads`.
    apart: usize,
    reread: Vec<(u32, String)>,
    /// `FOR UPDATE` or `FOR SHARE` stands somewhere in it.
    pub locks: bool,
    /// The tables bound now are those a statement changes, or what it finds their rows by.
    changing: bool,
    /// They are of the side of an outer join that may be missing.
    optional_side: bool,
    /// Queries in one another where it is, a view's too.
    level: usize,
    /// Rows of an INSERT that came before those there are: an error says which it is of.
    pub rows_before: usize,
    /// Kept for a view, which is stored with its names in full.
    pub resolved: Option<Resolved>,
    /// In a table's own definition.
    definition: Option<rules::Definition>,
}

struct Cte {
    name: String,
    what: CteIs,
}

#[derive(Clone)]
enum CteIs {
    Query(Arc<Query>),
    /// Inside a recursive one: the rows of the round before.
    Working(usize, Arc<Vec<Output>>),
}

/// One SELECT while it's bound.
#[derive(Default)]
struct Block {
    /// Its one column is one that an index can be asked for.
    indexed: bool,
    tables: Vec<Table>,
    /// Slots of an input row.
    width: usize,
    /// Slots of the input that queries inside this one read.
    lent: BTreeSet<usize>,
    phase: Phase,
    /// Inside an aggregate: names are the rows' columns, in HAVING too.
    collecting: bool,
    /// It is a SELECT's: aggregates further in can be its own.
    select: bool,
    /// The clause names are looked up for, as the server's errors call it.
    clause: &'static str,
    keys: Vec<Expr>,
    aggregates: Vec<Aggregate>,
    subqueries: Vec<Subquery>,
    /// WITH ROLLUP: any key can be NULL in a sum of groups.
    rollup: bool,
    windows: Vec<Window>,
    /// `WINDOW w AS (…)`
    window_names: Vec<(Ident, ast::WindowSpec)>,
    /// The select list, for names in GROUP BY, HAVING and ORDER BY: alias, and what it stands for.
    aliases: Vec<(String, ast::Expr)>,
    /// Of the select list's items those that hold more than plain expressions, where they stand in the text: which key
    /// one is, and what became of it, by its place in the list. A query in one is there once, however often it is named:
    /// it would be bound and run twice for each level otherwise.
    item_keys: Vec<((u32, u32), usize)>,
    made: Vec<(usize, Phase, Expr)>,
    /// Tables whose rows a MATCH ranks, by first slot: where the row's clustered key goes. And what
    /// was searched for so far: the same MATCH twice is one search.
    row_keys: BTreeMap<usize, usize>,
    searches: Vec<Arc<crate::fulltext::Search>>,
    /// Blocks further out that something in this one reads.
    reads: BTreeSet<usize>,
    /// The conditions of the views whose tables are its own now, and the join of the last one's.
    filter: Vec<Expr>,
    merged_tree: Option<crate::planner::Tree>,
    /// Its query is a table of its own where it is named: `Query::apart`. And what NO_MERGE names in it.
    apart: bool,
    /// [`Query::by_key`], [`Query::gathers`], [`Query::otherwise`]
    by_key: bool,
    /// [`Query::settled`](crate::plan::Query::settled)
    settled: crate::digits::Settled,
    /// `a STRAIGHT_JOIN b`
    straight: bool,
    gathers: bool,
    otherwise: bool,
    unmerged: Vec<String>,
    /// Conditions with a constant that was sent, or is a variable's value: [`depends`].
    sent: Vec<Expr>,
    /// The slots of an input row that the groups' keys decide, and the rules of its query as a table.
    decided: Vec<bool>,
    rules: Option<Arc<depends::Rules>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Input,
    Group,
}

/// A table in FROM.
struct Table {
    /// The relation of the catalog that it is.
    of: Option<Name>,
    /// The same, when its columns are to be asked about one by one: the reader has SELECT on some of
    /// them at most.
    asks: Option<Name>,
    /// By these names then, where a statement gave its columns others: the new row of an INSERT.
    asks_by: Option<Arc<Columns>>,
    schema: Option<String>,
    alias: String,
    columns: Arc<Columns>,
    /// Those USING made one with another table's: the name alone doesn't mean these.
    joined: BTreeSet<usize>,
    first_slot: usize,
    /// It is the side of an outer join that may be missing: all its columns can be NULL.
    optional: bool,
    /// A view's, which only the view's columns name.
    hidden: bool,
    /// A view whose tables are the block's own. It has no slots.
    merged: Option<view::Merged>,
}

/// A table's columns: one list for every place in a statement that names the table, which may be thousands.
#[derive(Default)]
struct Columns {
    list: Vec<Column>,
    /// Where they are, by their names in lower case.
    places: OnceLock<HashMap<String, Vec<usize>>>,
    _held: grown::Held,
}

impl std::ops::Deref for Columns {
    type Target = [Column];
    fn deref(&self) -> &[Column] {
        &self.list
    }
}

#[derive(Clone)]
struct Column {
    name: String,
    ty: Type,
    strength: mysql_types::Coercibility,
    nullable: bool,
    /// Without the alias, which is the table's.
    source: Option<Source>,
    /// Not in `*`: an invisible column.
    hidden: bool,
    /// As [`Output::handed`].
    handed: Option<Box<crate::plan::Handed>>,
}

impl<'a> Binder<'a> {
    fn note(&mut self, at: ast::Span, code: u16, message: impl Into<Cow<'static, str>>) {
        if !self.settings.said && !self.settings.text.0.is_empty() {
            self.notes.insert(at.start, (code, message.into()));
        }
    }

    /// Of a value that was sent: said each time it is, whatever was said of the text when it was prepared.
    fn note_sent(&mut self, at: ast::Span, code: u16, message: String) {
        self.notes.insert(at.start, (code, message.into()));
    }

    pub fn new(settings: Settings<'a>, relations: &'a Relations, params: &'a [(Value, Type)]) -> Binder<'a> {
        Binder { settings, types: Typing { env: settings.env, kept: false }, relations, params, given: None, blocks: Vec::new(), work: settings.env.work.clone(), shapes: HashMap::new(), ctes: Vec::new(), missing: Vec::new(), views: 0, above: Vec::new(), copied: None, large: false, shared: false, varying: 0, varying_ctes: 0, makes_columns: false, hands_defaults: None, has_params: !params.is_empty() || settings.executes == PREPARE, wanted: None, sits: params::Sits::Free, skipped: false, as_sent: false, looks_up: None, hands_out: false, valued: false, goes_into: GoesInto::default(), through: false, changes: None, asked: 0, row_by_row: false, stands: Stands::Within, unwritten: false, which: false, exists: Stands::Within, described: BTreeMap::new(), timed: false, unfit: false, anew: false, turned: false, first: None, grouped: Default::default(), assigns: false, opens: false, opened: false, vars: BTreeMap::new(), lateral: false, through_view: None, given_vars: BTreeMap::new(), naming: Naming::Read, notes: BTreeMap::new(), rereads: false, regroup: None, apart: 0, reread: Vec::new(), locks: false, changing: false, optional_side: false, level: 0, rows_before: 0, resolved: None, definition: None }
    }

    /// The statement names a variable that never had a value: like a parameter it has its type from what stands beside it.
    pub fn open(&mut self) {
        (self.opened, self.has_params) = (true, true);
    }

    /// `:=` stands somewhere in the statement's text.
    pub fn has_assignments(&self) -> bool {
        self.settings.text.0.windows(2).any(|w| w == b":=")
    }

    fn block(&mut self) -> &mut Block {
        self.blocks.last_mut().expect("an expression is bound in a block")
    }

    /// Whether LOCK TABLES lets the statement use a table by this name. What a view is made of was
    /// locked with it.
    fn may_use(&self, name: &Name, alias: &str, write: bool) -> Bound<()> {
        if self.views == 0 && !crate::info::is_system(&name.schema) && self.settings.temporary.get(name).is_none() {
            self.settings.locked.check(name, alias, write)?;
        }
        Ok(())
    }

    /// The database a name is in: its own, or the session's.
    fn name(&self, name: &ast::ObjectName) -> Bound<Name> {
        let schema = match (&name.schema, self.settings.database) {
            (Some(s), _) => canonical(&s.name).into(),
            (None, Some(d)) => d.to_string(),
            (None, None) => return Err(Error::new(1046, "No database selected").into()),
        };
        Ok(Name { schema, name: name.name.name.clone() })
    }

    /// What to look a name up by, as it stands here.
    fn called(&self, name: &Name) -> Called {
        Called { name: name.clone(), shared: (self.shared || self.views > 0) && self.settings.temporary.get(name).is_some() }
    }

    /// `f` with names looked up as `clause` and `phase` say.
    fn during<T>(&mut self, clause: &'static str, phase: Phase, f: impl FnOnce(&mut Self) -> Bound<T>) -> Bound<T> {
        let b = self.block();
        let before = (b.clause, b.phase);
        (b.clause, b.phase) = (clause, phase);
        let out = f(self);
        let b = self.block();
        (b.clause, b.phase) = before;
        out
    }

    /// A program's variable, or what a trigger's row has in a column that its definer may read: whoever
    /// writes to the table runs it.
    fn local(&self, name: &ast::ColumnName) -> Bound<Option<(Value, Type)>> {
        let Some(frame) = self.settings.locals else { return Ok(None) };
        let found = frame.value(name)?;
        if let (Some(_), Some(row), Some(_)) = (&found, frame.row(), &name.table) {
            self.settings.reader.rights.shared_column(&crate::family::name_of(&row.table), &name.name.name, Privileges::SELECT)?;
        }
        Ok(found)
    }

    /// The slot of a column, looked for from the innermost block out.
    fn column(&mut self, name: &ast::ColumnName) -> Bound<Expr> {
        // A program's variable goes before a column of its name.
        if let Some((v, ty)) = self.local(name)? {
            // (It holds on to its collation as a column does, whatever the client's is: `CONCAT(x, 'b')`.)
            let weight = typing::strength(&ty);
            return Ok(typing::weighing(typing::constant(v, ty), weight));
        }
        let clause = self.block().clause;
        for at in (0..self.blocks.len()).rev() {
            let own = at + 1 == self.blocks.len();
            if own && !self.blocks[at].collecting && matches!(clause, "having clause" | "order clause") {
                if let Some(found) = self.listed(name, clause)? {
                    return Ok(found);
                }
                if clause == "having clause" {
                    continue;
                }
            }
            let Some((table, column)) = find(&self.blocks[at], name, clause)? else { continue };
            self.may_read(&self.blocks[at].tables[table], column)?;
            let t = &self.blocks[at].tables[table];
            let c = &t.columns[column];
            // What `*` became stands nowhere in the text: it is in full already.
            if let Some(r) = self.resolved.as_mut().filter(|_| name.name.span.end > 0) {
                r.columns.insert(Resolved::key(name.name.span), (t.alias.clone(), c.name.clone()));
            }
            let up = self.blocks.len() - 1 - at;
            for inner in &mut self.blocks[at + 1..] {
                inner.reads.insert(at);
            }
            self.copies(at, table, column)?;
            let b = &mut self.blocks[at];
            let input = b.input(table, column);
            if up > 0 && b.phase == Phase::Input {
                b.lent.extend(input.slots());
            }
            let found = if b.phase == Phase::Group { b.of_group(input, self.settings.only_full_group_by, name)? } else { input };
            return Ok(if up == 0 { found } else { found.outer(up)? });
        }
        // Who may not read all of a table isn't told which columns it has.
        if clause != "having clause" {
            for n in self.blocks.iter().rev().flat_map(|b| &b.tables).filter_map(|t| t.asks.as_ref()) {
                self.settings.reader.rights.column(n, &name.name.name, Privileges::SELECT)?;
            }
        }
        Err(unknown_column(name, clause).into())
    }

    /// Before anything is said of a table that a query names, its being there too.
    fn may_name(&self, n: &Name) -> Bound<()> {
        let r = self.settings.reader;
        if self.naming == Naming::Any && self.settings.temporary.get(n).is_some() {
            return Err(Error::new(1352, format!("View's SELECT refers to a temporary table '{}'", n.name)).into());
        }
        match self.naming {
            Naming::Free => return Ok(()),
            Naming::Read => drop(r.rights.some_of(n, Privileges::SELECT)?),
            Naming::Any => r.rights.some_data(n)?,
            Naming::Change(p) => drop(r.rights.some_of(n, p)?),
        }
        match &r.asker {
            Some(a) if self.views > 0 && a.some_of(n, Privileges::SELECT).is_err() => Err(behind_view().into()),
            _ => Ok(()),
        }
    }

    /// Whether a table's columns are to be asked about.
    fn asks(&self, n: &Name) -> bool {
        let may = |r: &Rights| r.reads(n);
        let r = self.settings.reader;
        self.naming != Naming::Free && !(may(&r.rights) && (self.views == 0 || r.asker.as_deref().is_none_or(may)))
    }

    fn may_read(&self, t: &Table, column: usize) -> Bound<()> {
        let Some(n) = &t.asks else { return Ok(()) };
        let r = self.settings.reader;
        let c = &t.asks_by.as_ref().unwrap_or(&t.columns)[column].name;
        match self.naming {
            Naming::Any => r.rights.some_data_in(n, c)?,
            _ => r.rights.column(n, c, Privileges::SELECT)?,
        }
        match &r.asker {
            Some(a) if self.views > 0 && a.column(n, c, Privileges::SELECT).is_err() => Err(behind_view().into()),
            _ => Ok(()),
        }
    }
}

fn behind_view() -> Error {
    Error::new(1345, "EXPLAIN/SHOW can not be issued; lacking privileges for underlying table")
}

impl Binder<'_> {
    /// HAVING and ORDER BY look in the select list first, by alias. HAVING takes nothing but that and
    /// the keys of GROUP BY.
    fn listed(&mut self, name: &ast::ColumnName, clause: &'static str) -> Bound<Option<Expr>> {
        let b = self.blocks.last().unwrap();
        let named = |(alias, _): &&(String, ast::Expr)| name.table.is_none() && same_name(alias, &name.name.name);
        let mut item = if clause == "order clause" { b.aliases.iter().find(named) } else { None };
        if item.is_none() {
            let place = find(b, name, clause)?;
            let is_key = place.is_some_and(|(t, c)| {
                let input = b.input(t, c).kind;
                b.keys.iter().any(|k| k.kind == input)
            });
            if clause == "having clause" && is_key {
                let phase = b.phase;
                return self.during("field list", phase, |s| s.column(name)).map(Some);
            }
            item = b.aliases.iter().find(|i| {
                named(i) || matches!(&i.1.kind, ast::ExprKind::Column(c) if place.is_some() && find(b, c, clause).ok() == Some(place))
            });
        }
        let Some(item) = item else { return Ok(None) };
        let phase = b.phase;
        if !b.collecting && let Some((.., made)) = b.made.iter().find(|(n, p, _)| std::ptr::eq(&b.aliases[*n], item) && *p == phase) {
            return Ok(Some(made.clone()));
        }
        let item = item.1.clone();
        // A view keeps the column that is meant.
        if let (ast::ExprKind::Column(c), Some(r)) = (&item.kind, self.resolved.as_mut()) && let Some((t, c)) = find(self.blocks.last().unwrap(), c, clause)? {
            let t = &self.blocks.last().unwrap().tables[t];
            r.columns.insert(Resolved::key(name.name.span), (t.alias.clone(), t.columns[c].name.clone()));
        }
        self.during("field list", phase, |s| s.expr(&item)).map(Some)
    }
}

impl Block {
    /// An input expression as the groups have it: a key, or the group's first value.
    fn of_group(&mut self, input: Expr, strict: bool, name: &ast::ColumnName) -> Result<Expr, Error> {
        if let Some(n) = self.keys.iter().position(|k| k.kind == input.kind) {
            return Ok(Expr { kind: ExprKind::Slot(n), nullable: input.nullable || self.rollup, ..input });
        }
        if strict && !self.depends_on_keys(&input) {
            return Err(self.not_grouped(&input, name));
        }
        let (ty, nullable, strength) = (input.ty.clone(), input.nullable || self.keys.is_empty(), input.strength);
        let first = Aggregate { func: None, grouping: vec![], distinct: false, args: vec![input], order: vec![], separator: vec![], ty: ty.clone() };
        Ok(Expr { kind: ExprKind::Slot(self.keys.len() + self.aggregate(first)), ty, nullable, strength })
    }

    /// The place of an aggregate: equal ones are computed once.
    fn aggregate(&mut self, a: Aggregate) -> usize {
        self.aggregates.iter().position(|b| *b == a).unwrap_or_else(|| {
            self.aggregates.push(a);
            self.aggregates.len() - 1
        })
    }

    /// The table a slot is of.
    fn table_of(&self, slot: usize) -> &Table {
        self.tables.iter().filter(|t| t.merged.is_none()).rfind(|t| t.first_slot <= slot).expect("a slot is a table's")
    }

    /// The groups' keys decide the column ([`depends`]).
    fn depends_on_keys(&self, e: &Expr) -> bool {
        e.slots().into_iter().all(|slot| self.decided.get(slot) == Some(&true))
    }

    /// An input column's name in full.
    fn name_of(&self, slot: usize) -> String {
        let t = self.table_of(slot);
        let schema = t.schema.as_ref().map_or(String::new(), |s| format!("{s}."));
        format!("{schema}{}.{}", t.alias, t.columns[slot - t.first_slot].name)
    }

    fn not_grouped(&self, e: &Expr, name: &ast::ColumnName) -> Error {
        let column = match e.kind {
            ExprKind::Slot(slot) => self.name_of(slot),
            _ => written(name),
        };
        if self.keys.is_empty() {
            return Error::new(1140, format!("In aggregated query without GROUP BY, expression {} contains nonaggregated column '{column}'; this is incompatible with sql_mode=only_full_group_by", NTH));
        }
        Error::new(1055, format!("Expression {} is not in GROUP BY clause and contains nonaggregated column '{column}' which is not functionally dependent on columns in GROUP BY clause; this is incompatible with sql_mode=only_full_group_by", NTH))
    }
}

/// Where a message names the select item: the binder of the list puts it in.
const NTH: &str = "{nth}";

/// The table and the column of a name in one block.
fn find(b: &Block, name: &ast::ColumnName, clause: &str) -> Result<Option<(usize, usize)>, Error> {
    let mut found = None;
    for (i, t) in b.tables.iter().enumerate().filter(|(_, t)| !t.hidden) {
        let its = match (&name.table, &name.schema) {
            (Some(n), None) => n.name == t.alias,
            (Some(n), Some(s)) => n.name == t.alias && t.schema.as_deref() == Some(canonical(&s.name)),
            _ => true,
        };
        if !its {
            continue;
        }
        let mut meet = |j: usize| {
            if name.table.is_none() && t.joined.contains(&j) {
                return Ok(());
            }
            if found.is_some() {
                return Err(Error::new(1052, format!("Column '{}' in {clause} is ambiguous", written(name))));
            }
            found = Some((i, j));
            Ok(())
        };
        if t.columns.len() > WIDE {
            t.columns.places().get(&name.name.name.to_lowercase()).into_iter().flatten().try_for_each(|j| meet(*j))?;
        } else {
            (0..t.columns.len()).filter(|j| same_name(&t.columns[*j].name, &name.name.name)).try_for_each(meet)?;
        }
    }
    Ok(found)
}

/// A table with more columns has them by name: a query that names them all looks for each.
const WIDE: usize = 32;

impl Columns {
    fn new(list: Vec<Column>, held: grown::Held) -> Arc<Columns> {
        Arc::new(Columns { list, places: OnceLock::new(), _held: held })
    }

    fn places(&self) -> &HashMap<String, Vec<usize>> {
        self.places.get_or_init(|| {
            let mut all: HashMap<String, Vec<usize>> = HashMap::with_capacity(self.list.len());
            self.list.iter().enumerate().for_each(|(j, c)| all.entry(c.name.to_lowercase()).or_default().push(j));
            all
        })
    }
}

fn written(name: &ast::ColumnName) -> String {
    let part = |i: &Option<Ident>| i.as_ref().map_or(String::new(), |i| format!("{}.", i.name));
    format!("{}{}{}", part(&name.schema), part(&name.table), name.name.name)
}

/// The server puts quotes round the clause here, and none in 1052.
fn unknown_column(name: &ast::ColumnName, clause: &str) -> Error {
    Error::new(1054, format!("Unknown column '{}' in '{clause}'", written(name)))
}
