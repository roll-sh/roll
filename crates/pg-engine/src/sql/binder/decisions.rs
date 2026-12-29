//! What a stored definition's names mean, decided once.
//!
//! PostgreSQL stores a view, policy, CHECK, default, index expression, rule or SQL-standard body as
//! a tree of oids: nothing in it is looked up again. The engine stores its SQL, and with it this
//! table: every question binding the text asked of the catalog when the definition was made (which
//! function, operator, cast, collation, type, relation), and the answer. While a stored definition
//! is bound NOTHING IS LOOKED UP BY NAME AND NOTHING IS CHOSEN BY TYPE MATCHING: each question is
//! read from the table. One the table has no answer to is an internal error, in every build: a
//! search there could find an object somebody else made since. (A question that differs from those in
//! the table only by its inputs' domains takes their answer, if they have one: `but_for_domains`.)
//!
//! The mode is the binder's (`Mode`) and ends where the definition ends: the string body of a
//! function it calls is `Free` (its caller's path, or its SET), a view or SQL-standard body
//! reached from it has its own table (`Binder::with_mode`).
//!
//! An answer names a user's object by its oid, which is never handed out again
//! (`catalog::shared::OidGen`), and a built-in by its name and argument types: the engine's own
//! oids for those without a pg_proc row differ between builds. An object that is gone is an error
//! where it is used, never a reason to look for another.

use crate::error::{Error, Result, code};
use crate::types::cast::CastContext;
use crate::types::text::{FormatCtx, format_value, parse_value_ex};
use crate::types::{DataType, Value};
use serde::{Deserialize, Serialize};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The questions this build asks. A table of an older one is made again when its database is
/// opened, choosing only among the objects it already names.
pub const DECISIONS_VERSION: u32 = 1;

/// Of the engine's own definitions (system views, information_schema's domains): their names are all
/// built in, and read so (`binder::pin`).
const ENGINE_VERSION: u32 = u32::MAX;

/// An input of a call, an operator or a cast: its type and, when it is declared as one, its domain
/// (0: none). An untyped literal has type `unknown`, which is a different question from a value of
/// any type it could become.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Input(pub u32, #[serde(default, skip_serializing_if = "is_zero")] pub u32);

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Routine {
    Function,
    /// Of a name `Ask::Aggregate` said is an aggregate's; with WITHIN GROUP, its direct arguments
    /// first.
    Aggregate,
    /// CALL.
    Procedure,
}

/// A question: everything its answer depended on. The name (and schema) as written.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Ask {
    Routine {
        kind: Routine,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schema: Option<String>,
        name: String,
        args: Vec<Input>,
        /// Named arguments (empty: none is).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        named: Vec<Option<String>>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        variadic: bool,
    },
    /// `left`: None for a prefix operator. One a construct implies (IN, BETWEEN, IS DISTINCT FROM,
    /// NULLIF, CASE x WHEN, USING) is found as one written without a schema.
    Operator {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schema: Option<String>,
        name: String,
        left: Option<Input>,
        right: Input,
    },
    /// Whether a call of the name is an aggregate's: by the name alone, before its arguments are
    /// bound.
    Aggregate { schema: Option<String>, name: String },
    /// Whether the name is a range type's constructor: the type.
    Constructor { schema: Option<String>, name: String },
    /// The handler function of a TABLESAMPLE method.
    Sample { name: String },
    /// Whether a call with OVER is of a window function a user made (LANGUAGE internal).
    Window { schema: Option<String>, name: String },
    /// Whether users' functions have the name, and whether a type has it (a call may be a cast):
    /// asked before the arguments are bound, which would bind them once more at each level of
    /// nested calls.
    Users { schema: Option<String>, name: String },
    TypeNamed { schema: Option<String>, name: String },
    /// `name(x)` of one argument: whether it is a cast to the type of that name.
    CastCall { schema: Option<String>, name: String, from: Input },
    Cast { from: u32, to: u32, how: CastContext },
    Type { schema: Option<String>, name: String },
    Collation { schema: Option<String>, name: String },
    /// A btree operator class (ON CONFLICT's).
    Opclass { schema: Option<String>, name: String },
    Relation { schema: Option<String>, name: String },
    /// ON CONFLICT ON CONSTRAINT: the constraint of relation `rel`.
    Constraint { rel: u32, name: String },
    /// The columns of the table a CHECK, policy, index expression, ... is of (`Answer::Columns`).
    Own,
    /// The columns of a user's composite type, or of a relation's row type: a ROW() becomes them, a
    /// literal is read as them, and `(x).f` names one.
    Fields { ty: u32 },
    /// A label of an enum in a literal.
    Label { ty: u32, name: String },
    /// What a column reference is: where it stands in the text, and which of the readings of its names is
    /// asked for (`parts`: how many of them are the column's and its relation's; 0: whether an ORDER BY name
    /// is an output's; from `ROW` on: a relation's row).
    Column { at: i32, parts: u8 },
    /// What a literal of a reg* type (or an array of one) names: the type's oid, and the literal.
    Object { class: u32, name: String },
    /// The value of a literal (or a part of one) of a type whose input follows a setting, the clock or the
    /// search path (`Literals`). `typmod`: an interval's.
    Value { ty: u32, typmod: i32, text: String },
}

/// What a question was answered with when the definition was made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    /// The user's object with this oid.
    User(u32),
    /// The built-in with this name and these argument types.
    Builtin(String, Vec<u32>),
    /// To `Ask::Aggregate`: whether pg_catalog's aggregates of the name were meant, and the users'
    /// ones considered with them.
    Aggregates { builtin: bool, users: Vec<u32> },
    Yes,
    /// A cast's method, when it isn't a user's function (`User`): the built-in conversion, or that
    /// of a CREATE CAST WITHOUT FUNCTION or WITH INOUT. (The cast itself isn't kept: as in
    /// PostgreSQL, what uses its function outlives a DROP CAST.)
    Conversion,
    Relabel,
    InOut,
    /// The user's type, domain or system relation's row type with this oid, or the array of it.
    Type { oid: u32, array: bool },
    /// A relation, with its columns' numbers: one added later isn't seen, so it can't make a name
    /// ambiguous, or take the place of a function written `t.name`.
    Relation(u32, Vec<i16>),
    /// By their names: a child's or a copy's have other numbers.
    Columns(Vec<String>),
    /// To `Ask::Fields`: as they were, their names, types and numbers.
    Fields(Vec<(String, crate::types::DataType, i16)>),
    /// The label with this oid, which a RENAME VALUE keeps.
    Label(u32),
    /// To `Ask::Column`: the column (`Nothing`: none).
    Column(ColumnIs),
    /// To `Ask::Column`: an argument of the function whose body it is, or a field of one.
    Argument,
    /// To `Ask::Column`: the row of the relation so named (None: of the definition's own table, or of the
    /// statement's target).
    Row(Option<String>),
    /// To `Ask::Value`: as text that says the same under every setting (UTC, ISO), or an object's oid.
    Value(String),
    /// The objects a literal names (or the operator class), whoever's (None: a NULL).
    Objects(Vec<Option<u32>>),
    /// Nothing there: what the caller did without it (tried the next kind of object) stands.
    Nothing,
}

/// What `Decisions::usable` says.
pub(super) const UNUSABLE: &str = "a definition stored by an older version can't be used, because what it means can't be told";

/// `Ask::Column::parts` of a whole row named with n names: this and n.
pub const ROW: u8 = 100;

/// Which column a reference is. A rename doesn't change it: the text keeps names, but what they say isn't
/// looked for by them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnIs {
    /// The FROM item's name, which it keeps; None: the definition's own table, or the statement's target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<String>,
    /// A column of the table the definition is of, by its name: a child's or a copy's have other numbers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own: bool,
    /// The relation (a table's, a view's, a composite type's) and the column's number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<(u32, i16)>,
    /// Which of the FROM item's columns with that number, where it has several (a join, under one name, of a relation
    /// with itself): 0 the first.
    #[serde(default, skip_serializing_if = "is_first")]
    pub nth: u16,
    /// Without a number: a name the definition gives it itself, or its own table's column's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

fn is_first(nth: &u16) -> bool {
    *nth == 0
}

/// How many of `r`'s columns before `c` have its number.
fn nth(r: &super::ScopeRel, c: &super::ScopeCol) -> u16 {
    let before = r.cols.iter().take_while(|x| !std::ptr::eq(*x, c));
    before.filter(|x| !x.hidden && number(r, x) == number(r, c)).count() as u16
}

impl ColumnIs {
    pub(super) fn new(r: &super::ScopeRel, c: &super::ScopeCol) -> ColumnIs {
        let (of, own) = whose(r);
        let number = number(r, c);
        let nth = if number.is_some() { nth(r, c) } else { 0 };
        ColumnIs { of: of.map(str::to_string), own, number, nth, name: number.is_none().then(|| c.name.clone()) }
    }

    pub(super) fn is(&self, r: &super::ScopeRel, c: &super::ScopeCol) -> bool {
        // (What USING merges is reached through the merged column.)
        if c.hidden || r.anonymous && c.merged {
            return false;
        }
        let number = number(r, c);
        number == self.number
            && if number.is_some() { self.nth == nth(r, c) } else { self.name.as_deref() == Some(&c.name) }
            && whose(r) == (self.of.as_deref(), self.own)
    }

    /// `is` for the printer of trees, which builds its scopes itself.
    pub(super) fn may_be(&self, r: &super::ScopeRel, c: &super::ScopeCol) -> bool {
        let there = !c.hidden && self.of.as_ref().is_none_or(|of| *of == r.alias);
        there
            && match self.number {
                Some(n) => ((c.table, c.attnum) == n || c.rowtype_col == Some(n)) && (self.nth == 0 || self.nth == nth(r, c)),
                None => self.name.as_deref() == Some(&c.name) && self.own == r.own,
            }
    }
}

/// Whose row `r` is: the name it goes by (None: the definition's own table or the statement's target, which
/// a rename gives another), and whether it is that of the table the definition is of.
pub(super) fn whose(r: &super::ScopeRel) -> (Option<&str>, bool) {
    // (Not by its name alone: the statement's table can be called so by now. A rule's OLD and NEW have no table here.)
    let named = || r.qualified_only || r.excluded || r.table.is_none() && !r.target && matches!(r.alias.as_str(), "old" | "new");
    let target = || r.cols.first().is_some_and(|c| c.src == Some(-1)) && !named();
    // (A trigger's OLD and NEW are the table's too, without its schema.)
    let nameless = if r.own { r.schema.is_some() } else { target() };
    ((!nameless).then_some(r.alias.as_str()), r.own)
}

/// The number of a column of the FROM item's relation, or of an attribute's.
fn number(r: &super::ScopeRel, c: &super::ScopeCol) -> Option<(u32, i16)> {
    if r.own || r.anonymous {
        None
    } else if (c.renamed || c.src.is_some_and(|s| s >= -1)) && c.table >= crate::catalog::FIRST_USER_OID && c.attnum > 0 {
        // (Nobody renames a system relation's.)
        Some((c.table, c.attnum))
    } else {
        // (Two functions of one type in ROWS FROM have each twice.)
        c.rowtype_col.filter(|n| r.cols.iter().filter(|x| x.rowtype_col == Some(*n)).count() == 1)
    }
}

/// A stored definition's table, in the order the questions came up.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decisions {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    answers: Vec<(Ask, Answer)>,
    /// The answers to `Ask::Column`, by its fields: there is one for each reference in the text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    columns: Vec<(i32, u8, Answer)>,
    /// The made casts that types were matched with (`CastWorld::Frozen`): source, target, context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub casts: Vec<(u32, u32, CastContext)>,
    /// Why it can't be used: an older build's, and what it means can't be told (`catalog::old_defs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    broken: Option<String>,
    #[serde(skip)]
    pub(super) tree: KeptTree,
}

/// The tree of the text this is the table of, while the parse cache has it (`Def::look`): the text needn't be
/// looked for there by each statement that uses the definition. No part of what the table says.
#[derive(Default)]
pub struct KeptTree(parking_lot::RwLock<Option<(Box<str>, std::sync::Weak<crate::sql::parse::Trees>)>>);

impl KeptTree {
    /// (A rename binds a text with the table of the one it was made of.)
    pub(super) fn of(&self, sql: &str) -> Option<Arc<crate::sql::parse::Trees>> {
        self.0.read().as_ref().filter(|(text, _)| **text == *sql).and_then(|(_, tree)| tree.upgrade())
    }

    pub(super) fn keep(&self, sql: &str, tree: &Arc<crate::sql::parse::Trees>) {
        *self.0.write() = Some((sql.into(), Arc::downgrade(tree)));
    }
}

impl Clone for KeptTree {
    fn clone(&self) -> KeptTree {
        KeptTree::default()
    }
}

impl PartialEq for KeptTree {
    fn eq(&self, _: &KeptTree) -> bool {
        true
    }
}

impl Eq for KeptTree {}

impl std::fmt::Debug for KeptTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("..")
    }
}

impl Decisions {
    pub fn recording() -> Decisions {
        Decisions { version: DECISIONS_VERSION, ..Default::default() }
    }

    /// Of one of the engine's own definitions.
    pub fn engine() -> Decisions {
        Decisions { version: ENGINE_VERSION, ..Default::default() }
    }

    /// Whether it says what the names mean.
    pub fn is_made(&self) -> bool {
        self.version != 0 && self.version != ENGINE_VERSION
    }

    /// Whether it is an older build's definition's, never given one (`catalog::old_defs`): not to be read
    /// but there. One can come after its database was upgraded, with a transaction prepared before.
    fn is_missing(&self) -> bool {
        self.version == 0 && !crate::catalog::old_defs::reading()
    }

    pub fn broken(why: String) -> Decisions {
        Decisions { broken: Some(why), ..Decisions::recording() }
    }

    /// The error a broken definition's use is.
    pub fn usable(&self) -> Result<()> {
        let why = match &self.broken {
            Some(why) => why.clone(),
            None if self.is_missing() => "What its names mean was never stored.".to_string(),
            None => return Ok(()),
        };
        Err(crate::error::Error::new(
            crate::error::code::OBJECT_NOT_IN_PREREQUISITE_STATE,
            UNUSABLE,
        )
        .detail(why)
        .hint("Create the object it belongs to again."))
    }

    /// Why it can't be used, for whoever is shown its text all the same (pg_dump).
    pub fn trouble(&self) -> Option<Error> {
        self.usable().err()
    }

    pub fn is_broken(&self) -> bool {
        self.broken.is_some() || self.is_missing()
    }

    /// Give a bare name the answer the same name in pg_catalog has: how an older build's definition is
    /// read (`binder::pin`).
    pub fn also_bare(&mut self) {
        for (ask, answer) in self.answers.clone() {
            let mut bare = ask;
            if let Some(schema) = bare.schema_mut()
                && schema.as_deref() == Some("pg_catalog")
            {
                *schema = None;
                match self.answers.iter_mut().find(|(a, _)| *a == bare) {
                    Some((_, known)) => *known = answer,
                    None => self.answers.push((bare, answer)),
                }
            }
        }
    }

    fn find(&self, ask: &Ask) -> Option<&Answer> {
        if let Ask::Column { at, parts } = ask {
            return self.columns.binary_search_by_key(&(*at, *parts), |c| (c.0, c.1)).ok().map(|i| &self.columns[i].2);
        }
        self.answers.iter().find(|(a, _)| a == ask).map(|(_, x)| x)
    }

    /// Record `answer`. The same question has one answer: were there two, the key would leave out
    /// something the answer depends on, and the table couldn't be trusted.
    pub fn record(&mut self, ask: Ask, answer: Answer) -> Result<()> {
        match self.find(&ask) {
            Some(known) if *known == answer => Ok(()),
            Some(known) => Err(crate::error::internal(format!(
                "a definition's {ask:?} was answered with {known:?} and with {answer:?}"
            ))),
            None => {
                match ask {
                    Ask::Column { at, parts } => {
                        let i = self.columns.partition_point(|c| (c.0, c.1) < (at, parts));
                        self.columns.insert(i, (at, parts, answer));
                    }
                    ask => self.answers.push((ask, answer)),
                }
                Ok(())
            }
        }
    }

    /// The columns its text names: of the table it is over by their names, of others by relation and number. None: one of a relation's
    /// row as a whole.
    pub fn columns_read(&self) -> impl Iterator<Item = Option<&ColumnIs>> {
        self.columns.iter().filter_map(|(_, _, a)| match a {
            Answer::Column(c) => Some(Some(c)),
            Answer::Row(_) => Some(None),
            _ => None,
        })
    }

    /// The answer to `ask` but for the domains of its inputs, where every question here of its names and types has the same one. A text
    /// that is bound again asks what was asked when it was stored, and no search is made for it; but whether a value is known to be of a
    /// domain differs: a parameter can be a constant by now, and builds learn more of it.
    fn but_for_domains(&self, ask: &Ask) -> Option<&Answer> {
        let plain = ask.but_for_domains()?;
        let mut same = self.answers.iter().filter(|(a, _)| a.but_for_domains().as_ref() == Some(&plain)).map(|(_, x)| x);
        let one = same.next()?;
        same.all(|x| x == one).then_some(one)
    }

    /// Whether a question here has another answer for a value of a domain than for one of its base type, or of another domain.
    pub fn tells_domains_apart(&self) -> bool {
        self.answers.iter().any(|(a, _)| a.but_for_domains().is_some() && self.but_for_domains(a).is_none())
    }

    pub fn answer(&self, ask: &Ask) -> Result<&Answer> {
        self.find(ask).or_else(|| self.but_for_domains(ask)).ok_or_else(|| {
            missed(format!("a stored definition has no answer to {ask:?}"))
        })
    }

    /// With the columns of the table it is over called what `now` says, those left out that are gone; None when it says so
    /// already, or knows of no table. (Whether or not its text names one: `t.*` names them all.)
    pub fn own_columns_now(&self, now: &dyn Fn(&str) -> Option<String>) -> Option<Decisions> {
        let Some(Answer::Columns(known)) = self.find(&Ask::Own) else { return None };
        let to: Vec<String> = known.iter().filter_map(|c| now(c)).collect();
        if to == *known {
            return None;
        }
        let mut d = self.clone();
        d.answers.iter_mut().filter(|(a, _)| *a == Ask::Own).for_each(|(_, x)| *x = Answer::Columns(to.clone()));
        Some(d)
    }

    /// Take what `was` was asked and this wasn't.
    pub fn keep(&mut self, was: &Decisions) {
        for (ask, answer) in &was.answers {
            if self.find(ask).is_none() {
                self.answers.push((ask.clone(), answer.clone()));
            }
        }
        for c in &was.casts {
            if !self.casts.contains(c) {
                self.casts.push(*c);
            }
        }
    }

    /// This table with the answers another gives to the questions both have; None when they are the same.
    /// (Not to what a literal says: the texts were written under different settings.)
    pub fn answered_as(&self, was: &Decisions) -> Option<Decisions> {
        let mut now = self.clone();
        for (ask, answer) in now.answers.iter_mut().filter(|(a, _)| !matches!(a, Ask::Own | Ask::Value { .. })) {
            if let Some(x) = was.find(ask) {
                *answer = x.clone();
            }
        }
        now.casts.clone_from(&was.casts);
        (now != *self).then_some(now)
    }

    /// Whether the same text means the same with it as with another table: no question has another
    /// answer there. (Not the columns of the relations they are over, which are what differs.)
    pub fn same_as(&self, other: &Decisions) -> bool {
        let columns = |a: &Decisions, b: &Decisions| a.columns.iter().all(|(at, parts, v)| b.find(&Ask::Column { at: *at, parts: *parts }).is_none_or(|x| x == v));
        self.version == other.version && columns(self, other) && self.answers.iter().filter(|(a, _)| *a != Ask::Own).all(|(a, v)| other.find(a).is_none_or(|x| x == v))
    }

    /// The user's relation a name in the text is.
    pub fn relation(&self, schema: Option<&str>, name: &str) -> Option<u32> {
        match self.find(&Ask::Relation { schema: schema.map(str::to_string), name: name.to_string() })? {
            Answer::Relation(oid, _) => Some(*oid),
            _ => None,
        }
    }

    /// The operator an expression of one operator means: a user's (its oid) or a built-in (None). None: it isn't known.
    pub fn operator(&self) -> Option<Option<u32>> {
        self.answers.iter().find_map(|(ask, answer)| match (ask, answer) {
            (Ask::Operator { .. }, Answer::User(oid)) => Some(Some(*oid)),
            (Ask::Operator { .. }, Answer::Builtin(..)) => Some(None),
            _ => None,
        })
    }

    /// The questions a built-in answered.
    pub fn builtins(&self) -> impl Iterator<Item = &Ask> {
        self.answers.iter().filter(|(a, x)| matches!(a, Ask::Routine { .. } | Ask::Operator { .. }) && matches!(x, Answer::Builtin(..))).map(|(a, _)| a)
    }

    /// Whether a new definition can have it.
    pub fn storable(&self) -> Result<()> {
        for (ask, answer) in &self.answers {
            let Ask::Object { class, name } = ask else { continue };
            match answer {
                Answer::Nothing => return Err(crate::error::unsupported(format!("a stored definition with the array literal {name:?} of objects"))),
                // (find_expr_references: a role isn't in this database.)
                Answer::Objects(v) if *class == crate::types::DataType::Regrole.oid() && v.iter().any(Option::is_some) => {
                    return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "constant of the type regrole cannot be used here"));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The user objects it uses, as pg_depend has them: (class, oid).
    pub fn objects(&self) -> impl Iterator<Item = (u32, u32)> {
        use crate::catalog::depend;
        let of = |ask: &Ask, answer: &Answer| match (ask, answer) {
            (_, Answer::Relation(oid, _)) => Some((depend::REL, *oid)),
            (_, Answer::Type { oid, .. }) => Some((depend::TYPE, *oid)),
            (Ask::Fields { ty }, _) => Some((depend::TYPE, *ty)),
            (Ask::Operator { .. }, Answer::User(oid)) => Some((depend::OPERATOR, *oid)),
            // (find_expr_references: of a constant, not of an array of them.)
            (Ask::Object { class, .. }, Answer::Objects(v)) => {
                let class = match class {
                    2205 => depend::REL,
                    24 | 2202 => depend::PROC,
                    2203 | 2204 => depend::OPERATOR,
                    2206 => depend::TYPE,
                    4191 => depend::COLLATION,
                    3734 => depend::TSCONFIG,
                    3769 => depend::TSDICT,
                    4089 => depend::NAMESPACE,
                    _ => return None,
                };
                v.first().copied().flatten().map(|oid| (class, oid))
            }
            (Ask::Collation { .. }, Answer::User(oid)) => Some((depend::COLLATION, *oid)),
            (Ask::Opclass { .. }, Answer::User(oid)) => Some((depend::OPCLASS, *oid)),
            (Ask::Routine { .. } | Ask::Window { .. } | Ask::Sample { .. } | Ask::Cast { .. }, Answer::User(oid)) => Some((depend::PROC, *oid)),
            _ => None,
        };
        self.answers.iter().filter_map(move |(ask, answer)| of(ask, answer)).filter(|(_, oid)| *oid >= crate::catalog::FIRST_USER_OID)
    }

    /// The literals whose value it keeps: type, typmod, text and the value.
    pub fn values(&self) -> impl Iterator<Item = (u32, i32, &str, &str)> {
        self.answers.iter().filter_map(|(ask, answer)| match (ask, answer) {
            (Ask::Value { ty, typmod, text }, Answer::Value(v)) => Some((*ty, *typmod, text.as_str(), v.as_str())),
            _ => None,
        })
    }

    /// Whether every name `was` has an answer for means the same here. (Its literals' values aside; and a literal that is read
    /// when it is used now asks nothing of its composite type's fields or its enum's labels here.)
    pub fn means_what(&self, was: &Decisions) -> bool {
        was.answers.iter().filter(|(a, _)| !matches!(a, Ask::Value { .. })).all(|(ask, answer)| {
            let name = ask.name();
            let mut here = self.answers.iter().filter(|(a, _)| std::mem::discriminant(a) == std::mem::discriminant(ask) && a.name() == name).peekable();
            matches!(ask, Ask::Fields { .. } | Ask::Label { .. }) && here.peek().is_none() || here.any(|(_, x)| x == answer)
        })
    }

    /// Whether column `attnum` of relation `oid` was there when the definition was made (one it doesn't name: yes).
    pub fn knows_column(&self, oid: u32, attnum: i16) -> bool {
        let known = self.answers.iter().find_map(|(_, a)| if let Answer::Relation(o, cols) = a { (*o == oid).then_some(cols) } else { None });
        known.is_none_or(|cols| cols.contains(&attnum))
    }

    /// The composite types whose columns it knows.
    pub fn rows(&self) -> impl Iterator<Item = u32> {
        self.answers.iter().filter_map(|(ask, _)| if let Ask::Fields { ty } = ask { Some(*ty) } else { None })
    }

    /// The user objects it uses (pg_depend's rows come from here).
    pub fn users(&self) -> impl Iterator<Item = (&Ask, u32)> {
        self.answers.iter().filter_map(|(ask, a)| match a {
            Answer::User(oid) | Answer::Relation(oid, _) | Answer::Type { oid, .. } => Some((ask, *oid)),
            _ => None,
        })
    }
}

thread_local! {
    static MISSED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Whether the error is that of a definition nobody can tell the meaning of.
pub(crate) fn is_unusable(e: &crate::error::Error) -> bool {
    e.message == UNUSABLE
}

impl Decisions {
    /// To bind a definition whose table this is.
    pub fn stored(&self) -> Mode {
        Mode::Stored(Arc::new(Reading::Table(Arc::new(self.clone()))))
    }
}

impl Mode {
    /// Whether a rename's definitions are being compared.
    pub fn renames(&self) -> bool {
        matches!(self, Mode::Stored(r) if !matches!(**r, Reading::Table(_)))
    }

    /// A stored definition's. (`is_missing` answers nothing: everything it asks is an error.)
    pub fn of(uses: &Arc<Decisions>) -> Mode {
        if uses.is_made() || uses.is_missing() { Mode::Stored(Arc::new(Reading::Table(uses.clone()))) } else { Mode::Free }
    }

    /// Of a routine's body: a string's names are looked for when it runs.
    pub fn of_body(f: &crate::catalog::Function) -> Mode {
        if f.sql_body.is_some() { Mode::of(&f.uses) } else { Mode::Free }
    }
}

/// How the parts of a literal of a definition are read that a setting (TimeZone, DateStyle, IntervalStyle,
/// xmloption), the clock ('now') or a name in the catalog has a say in: PostgreSQL stores the literal's
/// value, so they say what they said when the definition was made. (`FormatCtx::literals`.)
pub struct Literals {
    cat: Arc<crate::catalog::Catalog>,
    /// None: the definition is being made, and what they say is noted.
    known: Option<Arc<Reading>>,
    noted: Mutex<Vec<(Ask, Answer)>>,
}

impl Literals {
    pub(crate) fn new(cat: Arc<crate::catalog::Catalog>, known: Option<Arc<Reading>>) -> Literals {
        Literals { cat, known, noted: Mutex::new(Vec::new()) }
    }

    pub(crate) fn noted(&self) -> Vec<(Ask, Answer)> {
        std::mem::take(&mut *self.noted.lock())
    }

    /// Whether literals of the type have such parts. (Of the reg* types and arrays of them, see
    /// `Binder::object_literal`.)
    pub(crate) fn matter_in(t: &DataType) -> bool {
        use DataType as T;
        match t {
            T::Date | T::Time(_) | T::Timetz(_) | T::Timestamp(_) | T::Timestamptz(_) | T::Interval(_) => true,
            T::Enum(..) | T::Row(_) | T::Xml | T::TsQuery => true,
            T::Array(e) => Self::matter_in(e),
            T::Range(r) | T::Multirange(r) => Self::matter_in(&r.subtype),
            T::Base(b) => b.repr.as_ref().is_some_and(|r| Self::matter_in(r)),
            _ => false,
        }
    }

    /// The value of `s`, a literal or a part of one, of type `ty`. None: `parse_value_ex` reads it.
    pub(crate) fn read(&self, s: &str, ty: &DataType, ctx: &FormatCtx) -> Result<Option<Value>> {
        use DataType as T;
        let name = || s.to_string();
        Ok(match (ty, &self.known) {
            (T::Enum(oid, ..), None) => {
                let label = self.cat.enums.get(oid).and_then(|e| Some(e.label_oid(e.labels.iter().position(|l| l == s)?)));
                self.noted.lock().push((Ask::Label { ty: *oid, name: name() }, label.map_or(Answer::Nothing, Answer::Label)));
                None
            }
            (T::Enum(oid, ..), Some(d)) => match d.answer(&Ask::Label { ty: *oid, name: name() })? {
                Answer::Label(label) => {
                    let e = self.cat.enums.get(oid).ok_or_else(|| gone("type", *oid))?;
                    let i = (0..e.labels.len()).find(|i| e.label_oid(*i) == *label).ok_or_else(|| gone("enum label", *label))?;
                    Some(Value::text(e.labels[i].as_str()))
                }
                _ => None,
            },
            // (Checked, and what is to be said about it said, when it was made.)
            (T::Xml, Some(_)) => Some(Value::Text(s.into())),
            (T::TsQuery, Some(_)) => Some(Value::TsQuery(Arc::new(crate::types::tsearch::parse_tsquery_text(s, &mut |_| ())?))),
            (T::Date | T::Time(_) | T::Timetz(_) | T::Timestamp(_) | T::Timestamptz(_) | T::Interval(_), known) => {
                // (What an interval's text says depends on its fields: '5' minute.)
                let whole = if matches!(ty, T::Interval(_)) { ty.clone() } else { ty.without_typmod() };
                let ask = Ask::Value { ty: ty.oid(), typmod: whole.typmod(), text: name() };
                let plain = FormatCtx::default();
                match known {
                    None => {
                        let mut ctx = FormatCtx { literals: None, ..ctx.clone() };
                        let v = match parse_value_ex(s, &whole, &ctx, false) {
                            Ok(v) => v,
                            // (An older build's that its owner's settings can't read, '25/12/2020': what it says under the only
                            // ones that can, if that is one thing.)
                            Err(e) => {
                                let mut read = if crate::catalog::old_defs::reading() { crate::catalog::old_defs::readings(s, &whole, &ctx) } else { Vec::new() };
                                let (Some((v, f)), true) = (read.pop(), read.is_empty()) else { return Err(e) };
                                ctx = f;
                                v
                            }
                        };
                        self.noted.lock().push((ask, Answer::Value(format_value(&v, &whole, &plain))));
                        Some(parse_value_ex(s, ty, &ctx, false)?)
                    }
                    Some(d) => match d.answer(&ask)? {
                        Answer::Value(v) if matches!(ty, T::Interval(_)) => Some(parse_value_ex(v, &DataType::INTERVAL, &plain, false)?),
                        Answer::Value(v) => Some(parse_value_ex(v, ty, &plain, false)?),
                        a => return Err(missed(format!("a stored definition answers {ask:?} with {a:?}"))),
                    },
                }
            }
            // (In a composite; by itself it is an `Ask::Object`.)
            (
                T::Regclass | T::Regtype | T::Regproc | T::Regprocedure | T::Regoper | T::Regoperator | T::Regnamespace | T::Regrole | T::Regconfig
                | T::Regdictionary | T::Regcollation,
                known,
            ) => {
                let ask = Ask::Value { ty: ty.oid(), typmod: -1, text: name() };
                Some(match known {
                    None => {
                        let v = parse_value_ex(s, ty, &FormatCtx { literals: None, ..ctx.clone() }, false)?;
                        let Value::Oid(oid) = v else { return Err(crate::error::internal("an object's name that is no oid")) };
                        self.noted.lock().push((ask, Answer::Value(oid.to_string())));
                        v
                    }
                    Some(d) => match d.answer(&ask)? {
                        Answer::Value(v) => parse_value_ex(v, &DataType::Oid, ctx, false)?,
                        a => return Err(missed(format!("a stored definition answers {ask:?} with {a:?}"))),
                    },
                })
            }
            _ => None,
        })
    }
}

/// The internal error `what` is, remembered for what drops errors (`take_missed`).
pub(crate) fn missed(what: String) -> Error {
    if std::env::var_os("ROLL_SEAL_TRACE").is_some() {
        eprintln!("MISSED {what}\n{}", std::backtrace::Backtrace::force_capture());
    }
    MISSED.with(|m| m.borrow_mut().get_or_insert_with(|| what.clone()).len());
    crate::error::internal(what)
}

/// The question without an answer, or the search, met since the last call, for what drops errors (the
/// printers).
pub(crate) fn take_missed() -> Option<String> {
    MISSED.with(|m| m.borrow_mut().take())
}

/// How a binder finds what a name means.
#[derive(Clone, Debug, Default)]
pub enum Mode {
    /// By the search path: a statement, or a function's string body.
    #[default]
    Free,
    /// By the search path of the definition's author, writing each answer down.
    Record(Decisions),
    /// A stored definition: from its table.
    Stored(Arc<Reading>),
}

/// How a stored definition's table is read.
#[derive(Debug)]
pub enum Reading {
    Table(Arc<Decisions>),
    /// Each question and its answer written down in the order they come up.
    Trace(Arc<Decisions>, Mutex<Vec<(Ask, Answer)>>),
    /// The same text after a rename: its questions come up in the same order and differ in names
    /// only, so each has the answer of the one at its place in the trace. They make its table.
    Follow { trace: Vec<(Ask, Answer)>, at: AtomicUsize, casts: Vec<(u32, u32, CastContext)>, table: Mutex<Decisions> },
}

impl Reading {
    pub fn casts(&self) -> &[(u32, u32, CastContext)] {
        match self {
            Reading::Table(d) | Reading::Trace(d, _) => &d.casts,
            Reading::Follow { casts, .. } => casts,
        }
    }

    /// The table read (None: it is being made).
    pub fn decisions(&self) -> Option<&Decisions> {
        match self {
            Reading::Table(d) | Reading::Trace(d, _) => Some(d),
            Reading::Follow { .. } => None,
        }
    }

    /// `Decisions::tells_domains_apart`.
    pub fn tells_domains_apart(&self) -> bool {
        match self {
            Reading::Table(d) | Reading::Trace(d, _) => d.tells_domains_apart(),
            Reading::Follow { .. } => true,
        }
    }

    /// `answer`, None when there is none: of what a printer asks beyond what binding does.
    pub fn known(&self, ask: &Ask) -> Result<Option<&Answer>> {
        let there = match self {
            Reading::Table(d) | Reading::Trace(d, _) => d.answer(ask).is_ok(),
            Reading::Follow { trace, at, .. } => trace.get(at.load(Ordering::Relaxed)).is_some_and(|(was, _)| was.unnamed() == ask.unnamed()),
        };
        there.then(|| self.answer(ask)).transpose()
    }

    pub fn answer(&self, ask: &Ask) -> Result<&Answer> {
        match self {
            Reading::Table(d) => d.answer(ask),
            Reading::Trace(d, seen) => {
                let answer = d.answer(ask)?;
                seen.lock().push((ask.clone(), answer.clone()));
                Ok(answer)
            }
            Reading::Follow { trace, at, table, .. } => {
                let i = at.fetch_add(1, Ordering::Relaxed);
                match trace.get(i) {
                    Some((was, answer)) if was.unnamed() == ask.unnamed() => {
                        table.lock().record(ask.clone(), answer.clone())?;
                        Ok(answer)
                    }
                    was => Err(crate::error::internal(format!("a renamed definition asks {ask:?} where it asked {:?}", was.map(|w| &w.0)))),
                }
            }
        }
    }
}

impl Ask {
    /// The question without its inputs' domains; None for one that has no inputs.
    fn but_for_domains(&self) -> Option<Ask> {
        let mut a = self.clone();
        match &mut a {
            Ask::Routine { args, .. } => args.iter_mut().for_each(|i| i.1 = 0),
            Ask::Operator { left, right, .. } => left.iter_mut().chain([right]).for_each(|i| i.1 = 0),
            Ask::CastCall { from, .. } => from.1 = 0,
            _ => return None,
        }
        Some(a)
    }

    fn schema_mut(&mut self) -> Option<&mut Option<String>> {
        match self {
            Ask::Routine { schema, .. }
            | Ask::Operator { schema, .. }
            | Ask::Aggregate { schema, .. }
            | Ask::Constructor { schema, .. }
            | Ask::Window { schema, .. }
            | Ask::Users { schema, .. }
            | Ask::TypeNamed { schema, .. }
            | Ask::CastCall { schema, .. }
            | Ask::Type { schema, .. }
            | Ask::Collation { schema, .. }
            | Ask::Opclass { schema, .. }
            | Ask::Relation { schema, .. } => Some(schema),
            Ask::Sample { .. } | Ask::Object { .. } | Ask::Constraint { .. } | Ask::Cast { .. } | Ask::Own | Ask::Fields { .. } | Ask::Label { .. } | Ask::Value { .. } | Ask::Column { .. } => None,
        }
    }

    /// What it is about, for a message.
    pub fn name(&self) -> String {
        match self {
            Ask::Routine { name, .. }
            | Ask::Operator { name, .. }
            | Ask::Aggregate { name, .. }
            | Ask::Constructor { name, .. }
            | Ask::Window { name, .. }
            | Ask::Users { name, .. }
            | Ask::TypeNamed { name, .. }
            | Ask::CastCall { name, .. }
            | Ask::Type { name, .. }
            | Ask::Collation { name, .. }
            | Ask::Opclass { name, .. }
            | Ask::Relation { name, .. }
            | Ask::Sample { name }
            | Ask::Constraint { name, .. }
            | Ask::Object { name, .. } => format!("\"{name}\""),
            Ask::Cast { .. } => "a cast".into(),
            Ask::Own | Ask::Fields { .. } => "its columns".into(),
            Ask::Label { name, .. } => format!("\"{name}\""),
            Ask::Value { text, .. } => format!("'{text}'"),
            Ask::Column { .. } => "a column".into(),
        }
    }

    /// Its name, when it was written without a schema.
    pub fn bare(&self) -> Option<&str> {
        match self {
            Ask::Routine { schema: None, name, .. }
            | Ask::Operator { schema: None, name, .. }
            | Ask::Type { schema: None, name }
            | Ask::Collation { schema: None, name }
            | Ask::Relation { schema: None, name } => Some(name),
            _ => None,
        }
    }

    /// Whether it is a call's.
    pub fn is_call(&self) -> bool {
        matches!(self, Ask::Routine { .. })
    }

    /// The question without the names a rename changes.
    fn unnamed(&self) -> Ask {
        let mut a = self.clone();
        match &mut a {
            Ask::Routine { schema, name, named, .. } => {
                named.iter_mut().flatten().for_each(String::clear);
                (*schema, *name) = (None, String::new());
            }
            Ask::Operator { schema, name, .. }
            | Ask::Aggregate { schema, name }
            | Ask::Constructor { schema, name }
            | Ask::Window { schema, name }
            | Ask::Users { schema, name }
            | Ask::TypeNamed { schema, name }
            | Ask::CastCall { schema, name, .. }
            | Ask::Type { schema, name }
            | Ask::Collation { schema, name }
            | Ask::Opclass { schema, name }
            | Ask::Relation { schema, name } => (*schema, *name) = (None, String::new()),
            Ask::Object { name, .. } | Ask::Sample { name } | Ask::Constraint { name, .. } | Ask::Label { name, .. } | Ask::Value { text: name, .. } => {
                name.clear();
            }
            // (Its place moves with what is before it.)
            Ask::Column { at, .. } => *at = 0,
            Ask::Cast { .. } | Ask::Own | Ask::Fields { .. } => {}
        }
        a
    }
}

/// A relation's live columns, for `Answer::Relation`.
pub fn columns_of(r: &crate::catalog::Relation) -> Vec<i16> {
    use crate::catalog::Relation;
    match r {
        Relation::Table(t) => {
            (t.columns.iter().enumerate()).filter(|(_, c)| !c.dropped).map(|(i, _)| i as i16 + 1).collect()
        }
        Relation::View(v) => (1..=v.columns.len() as i16).collect(),
        Relation::Sequence(_) => vec![1, 2, 3],
        _ => Vec::new(),
    }
}

/// The error of a stored definition that uses an object that is gone (PostgreSQL's cache lookup
/// failure).
pub fn gone(what: &str, oid: u32) -> Error {
    Error::new(code::INTERNAL_ERROR, format!("cache lookup failed for {what} {oid}"))
}

thread_local! {
    /// The next subquery's number while `check_statement` binds (None: it doesn't).
    static CHECKING: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn checking() -> bool {
    CHECKING.get().is_some()
}

/// A printed plan without the numbers other counters gave its joins.
fn without_numbers(mut plan: String) -> String {
    for field in ["lifted_by: ", "pw: Some("] {
        let mut at = 0;
        while let Some(i) = plan[at..].find(field) {
            at += i + field.len();
            let digits = plan[at..].bytes().take_while(u8::is_ascii_digit).count();
            plan.replace_range(at..at + digits, "_");
        }
    }
    plan
}

/// Without what a scan's columns are called in the text (a stored one writes the names out).
fn without_aliases(mut plan: String) -> String {
    let (field, next) = ("col_aliases: ", ", written: ");
    let mut at = 0;
    while let Some(i) = plan[at..].find(field) {
        at += i + field.len();
        let Some(end) = plan[at..].find(next) else { break };
        plan.replace_range(at..at + end, "_");
    }
    plan
}

/// Its sub-selects and CTEs numbered in the order they are printed: one binding may have made, and dropped,
/// more of them than another.
fn numbered_as_printed(plan: String) -> String {
    let (mut out, mut known, mut rest) = (String::with_capacity(plan.len()), Vec::new(), plan.as_str());
    while let Some(i) = rest.find(|c: char| c.is_ascii_digit()) {
        let digits = rest[i..].bytes().take_while(u8::is_ascii_digit).count();
        let (number, after) = (&rest[i..i + digits], &rest[i + digits..]);
        out.push_str(&rest[..i]);
        // (`checking_id`'s, and the range table's made of one: far above any oid.)
        match number.parse::<u64>() {
            Ok(n) if n >= 1 << 40 => {
                let at = known.iter().position(|k| *k == n).unwrap_or_else(|| {
                    known.push(n);
                    known.len() - 1
                });
                out.push_str(&format!("no{at}"));
            }
            _ => out.push_str(number),
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The numbers `check_statement`'s subqueries get: the same at each binding.
pub(crate) fn checking_id() -> Option<usize> {
    let id = CHECKING.get()?;
    CHECKING.set(Some(id + 1));
    Some(id)
}

/// With `ROLL_DECISIONS_CHECK=<file>` set, bind each SELECT as a definition too: its table written
/// down, then bound from the table alone. A question that was forgotten, and a plan that differs,
/// is appended to the file. Off, it costs one cached lookup.
pub(crate) fn check_statement(b: &super::Binder, n: &pg_query::protobuf::Node) {
    static FILE: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let Some(path) = FILE.get_or_init(|| std::env::var_os("ROLL_DECISIONS_CHECK").map(Into::into)) else { return };
    if !matches!(n.node, Some(pg_query::NodeEnum::SelectStmt(_)))
        || !matches!(b.mode, Mode::Free)
        || b.levels.len() != 1 || !b.view_stack.is_empty() || b.deparse
        || checking()
    {
        return;
    }
    let bind = |mode: Mode| {
        CHECKING.set(Some(1 << 40));
        let mut x = super::Binder::new(b.ctx, b.params.clone());
        x.cat = b.cat.clone();
        let (r, mode) = x.with_mode(mode, |x| x.bind_statement(n));
        (r.map(|q| without_numbers(format!("{:?}", q.plan))), mode)
    };
    let (first, mode) = bind(Mode::Record(Decisions::recording()));
    let line = match (first, mode) {
        (Ok(plan), Mode::Record(table)) => match bind(Mode::Stored(Arc::new(Reading::Table(Arc::new(table))))).0 {
            Ok(again) if again == plan => Some("ok".to_string()),
            // (A plan that isn't the same twice says nothing: a function folded that counts, a
            // number given by the thread.)
            Ok(_) if let Ok(twice) = bind(Mode::Free).0 && twice != plan => {
                let at = plan.bytes().zip(twice.bytes()).position(|(a, b)| a != b).unwrap_or(0);
                let from = plan[..at].char_indices().rev().take(60).last().map_or(0, |c| c.0);
                Some(format!("unsteady: {}", plan[from..].chars().take(75).collect::<String>()))
            }
            Ok(_) => Some("plan differs".to_string()),
            Err(e) => Some(format!("stored: {}", e.message)),
        },
        // (What fails as a definition fails as a statement, but for a question with two answers.)
        (Err(e), _) => e.message.contains("was answered with").then(|| e.message.to_string()),
        _ => None,
    };
    CHECKING.set(None);
    if let Some(line) = line {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let sql = super::ast::deparse_stmt(n).unwrap_or_default().replace('\n', " ");
            let _ = f.write_all(format!("{}\t{sql}\n", line.replace('\n', " ")).as_bytes());
        }
    }
}

/// Whether definitions are compared with what was written as they are stored (`as_written`): in a build with
/// debug assertions, and with `ROLL_WRITTEN_CHECK=<file>` set, which gets what differs instead of an error.
pub(crate) fn compares_written() -> bool {
    cfg!(debug_assertions) || written_file().is_some()
}

fn written_file() -> Option<&'static std::path::PathBuf> {
    static FILE: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    FILE.get_or_init(|| std::env::var_os("ROLL_WRITTEN_CHECK").map(Into::into)).as_ref()
}

/// What was just stored says what was written: `written`, bound by the statement's search path, and `stored`,
/// bound by the definition's own table, are the same expression or plan, no call inlined and nothing folded. A
/// definition stored as another one that gives the same today (an index on `f(a)` as one on `a`) differs.
pub(crate) fn as_written<'b, 'a>(
    ctx: &'b crate::exec::ExecCtx<'a>,
    cat: &Arc<crate::catalog::Catalog>,
    what: &dyn Fn() -> String,
    written: &dyn Fn(&mut super::Binder<'b, 'a>) -> Result<String>,
    stored: &dyn Fn(&mut super::Binder<'b, 'a>) -> Result<String>,
) -> Result<()> {
    if !compares_written() || checking() {
        return Ok(());
    }
    let bind = |f: &dyn Fn(&mut super::Binder<'b, 'a>) -> Result<String>| {
        CHECKING.set(Some(1 << 40));
        let mut b = super::Binder::new(ctx, Vec::new());
        b.cat = cat.clone();
        (b.skip_procs, b.nothing_runs, b.deparse) = (true, true, true);
        let r = f(&mut b).map(without_numbers).map(without_aliases).map(numbered_as_printed);
        CHECKING.set(None);
        r
    };
    let (was, is) = ctx.unheard(|| (bind(written), bind(stored)));
    let differs = match (&was, &is) {
        // (What doesn't bind has failed, or will, by itself.)
        (Err(_), _) => None,
        (Ok(w), Ok(s)) if w == s => None,
        (Ok(w), Ok(s)) => {
            let at = w.bytes().zip(s.bytes()).position(|(a, b)| a != b).unwrap_or(w.len().min(s.len()));
            let part = |t: &str| t.chars().skip(at.saturating_sub(60)).take(200).collect::<String>();
            Some(format!("{} | {}", part(w), part(s)))
        }
        (Ok(_), Err(e)) => Some(e.message.to_string()),
    };
    if let Some(path) = written_file() {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let line = differs.map_or("same".into(), |d| format!("{}\t{d}", what()));
            let _ = f.write_all(format!("{}\n", line.replace('\n', " ")).as_bytes());
        }
        return Ok(());
    }
    match differs {
        Some(d) => Err(crate::error::internal(format!("{} isn't stored as it was written: {d}", what()))),
        None => Ok(()),
    }
}

/// With `ROLL_DECISIONS_SEARCH=<file>` set, look for what the names of the stored definition `d` mean by the
/// search path too, as builds before the table did, and append each that differs from its table to the
/// file: over a database where nobody hides anything, none does. Off, it costs one cached lookup.
pub(crate) fn beside_the_search(b: &super::Binder, d: &crate::catalog::Def, bind: impl FnOnce(&mut super::Binder) -> Result<()>) {
    static FILE: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    thread_local! {
        static SEARCHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    let Some(path) = FILE.get_or_init(|| std::env::var_os("ROLL_DECISIONS_SEARCH").map(Into::into)) else { return };
    if !d.uses.is_made() || d.uses.version == ENGINE_VERSION || SEARCHING.replace(true) {
        return;
    }
    let mut x = super::Binder::new(b.ctx, b.params.clone());
    x.cat = b.cat.clone();
    (x.skip_procs, x.nothing_runs) = (true, true);
    let (r, mode) = b.ctx.unheard(|| x.with_mode(Mode::Record(Decisions::recording()), bind));
    SEARCHING.set(false);
    let mut lines = Vec::new();
    if let Err(e) = r {
        lines.push(format!("fails: {}", e.message));
    }
    if let Mode::Record(found) = mode {
        for (ask, now) in found.answers.iter().filter(|(a, _)| *a != Ask::Own) {
            match d.uses.find(ask) {
                Some(was) if was == now => {}
                was => lines.push(format!("{ask:?}: {was:?}, found {now:?}")),
            }
        }
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(b"bound\n");
        for l in lines {
            let _ = f.write_all(format!("{}\t{}\t{}\n", l.replace('\n', " "), d.sql.replace('\n', " "), b.ctx.sess.database).as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn equals(left: u32, right: u32) -> Ask {
        Ask::Operator { schema: None, name: "=".into(), left: Some(Input(left, 0)), right: Input(right, 0) }
    }

    #[test]
    fn a_question_has_one_answer_and_no_answer_is_an_error() {
        let mut d = Decisions::recording();
        d.record(equals(23, 23), Answer::Builtin("=".into(), vec![23, 23])).unwrap();
        d.record(equals(23, 23), Answer::Builtin("=".into(), vec![23, 23])).unwrap();
        assert!(d.record(equals(23, 23), Answer::User(16_400)).is_err());
        // An untyped literal, a schema: other questions.
        d.record(equals(23, 705), Answer::User(16_400)).unwrap();
        // Of a domain: the same one, until the table has an answer that differs by it.
        let of_domain = |d: u32| {
            let Ask::Operator { schema, name, right, .. } = equals(23, 23) else { unreachable!() };
            Ask::Operator { schema, name, left: Some(Input(23, d)), right }
        };
        assert_eq!(d.answer(&of_domain(16_500)).unwrap(), &Answer::Builtin("=".into(), vec![23, 23]));
        assert!(!d.tells_domains_apart());
        let mut apart = d.clone();
        apart.record(of_domain(16_500), Answer::User(16_401)).unwrap();
        assert!(apart.tells_domains_apart());
        assert_eq!(apart.answer(&of_domain(16_500)).unwrap(), &Answer::User(16_401));
        assert!(apart.answer(&of_domain(16_600)).unwrap_err().message.contains("no answer"));
        let Ask::Operator { name, left, right, .. } = equals(23, 23) else { unreachable!() };
        assert!(d.answer(&Ask::Operator { schema: Some("s".into()), name, left, right }).is_err());
        assert_eq!(d.users().map(|u| u.1).collect::<Vec<_>>(), [16_400]);
        // Stored and read back.
        let text = serde_json::to_string(&d).unwrap();
        assert_eq!(serde_json::from_str::<Decisions>(&text).unwrap(), d);
    }
}
