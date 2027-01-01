//! What a session keeps from one statement to the next, counted in what the connections of its database
//! may hold together. What a statement can make as large as it likes (variables, prepared statements,
//! names of locks, savepoints) has to find room before it is kept; the rest is counted afterwards.

use crate::api::Killer;
use crate::exec::place::All;
use budget::{Full, Hold, Who};
use bytes::Bytes;
use mysql_types::{Error, Kind, Result, Type, Value};
use std::collections::HashMap;
use std::ops::Deref;
use std::sync::Arc;

/// The memory of the node that a database's statements and sessions share with everybody's: the server's
/// to give, which knows whose the database is.
pub trait Room: Send + Sync {
    /// Nothing yet, to be grown.
    fn hold(&self) -> Hold;
    fn who(&self) -> Who;

    /// The same with a little more, which only the users of the API find: whoever else fills the database, they get in and can
    /// look who it is.
    fn beyond(&self) -> Option<Arc<dyn Room>> {
        None
    }
}

/// What an entry of a map or a list takes beside its text, about.
pub const ENTRY: usize = 128;

/// The bytes of one part of a session, for as long as it lives.
#[derive(Default)]
pub struct Kept {
    /// `None`: nobody limits it.
    hold: Option<Hold>,
    bytes: usize,
    /// Of a statement's tree: what of it is for the plan and the rows that are made of it.
    plan: usize,
    /// How much it was to be when there was no room for it.
    refused: usize,
    full: Option<Full>,
    /// It is a part of what the statement holds.
    place: Option<(Killer, All)>,
}

/// So much is counted whether there is room or not: a name, a number, a short text. A session isn't refused them
/// because others' statements have the memory for a moment.
const LITTLE: usize = 4 << 10;

impl Kept {
    pub fn new(room: Option<Arc<dyn Room>>) -> Kept {
        Kept { hold: room.map(|r| r.hold()), bytes: 0, plan: 0, refused: 0, full: None, place: None }
    }

    /// Of the statement that the killer ends: a place that is kept for that is kept for this too, and others know that
    /// it goes when the statement does.
    pub(crate) fn of(engine: &crate::engine::Engine, killer: &Killer) -> Kept {
        Kept::in_place(killer.room(engine), killer, engine.held.clone())
    }

    pub(crate) fn in_place(room: Option<Arc<dyn Room>>, killer: &Killer, all: All) -> Kept {
        let mut k = Kept::new(room);
        k.place = Some((killer.clone(), all));
        k
    }

    /// What is counted here is somebody's who shares it with others: the statement holds it no longer, and it can go when
    /// nobody uses it.
    pub(crate) fn shared(mut self) -> Option<Hold> {
        self.bytes = 0;
        let hold = self.hold.take()?;
        let n = hold.size();
        // In this order: whoever looks between the two mustn't think that it stays.
        let hold = hold.spare();
        if let Some((killer, all)) = &self.place {
            killer.place().hands_on(n, all);
        }
        Some(hold)
    }

    /// What there was no room for, if that is why it failed.
    pub(crate) fn refused(&self) -> usize {
        self.refused
    }

    /// There was no room for it: it holds nothing now, and wanted this.
    pub(crate) fn give_up(&mut self) -> usize {
        self.is(0);
        std::mem::take(&mut self.refused)
    }

    /// What was full when there was no room for it: a parser only says that there was none.
    pub(crate) fn why(&self) -> Option<Error> {
        self.full.map(no_memory)
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn plan(&self) -> usize {
        self.plan
    }

    /// It is to be `bytes`. 1041 if there is no room for them, and nothing changed.
    pub fn set(&mut self, bytes: usize) -> Result<()> {
        if let (Some(h), true) = (&mut self.hold, bytes > self.bytes) {
            let n = bytes - self.bytes;
            let grown = match &self.place {
                Some((killer, all)) => killer.place().grow(h, n, Some(all)),
                None => h.grow(n),
            };
            if let Err(full) = grown {
                if bytes > LITTLE || self.place.is_some() {
                    (self.refused, self.full) = (bytes, Some(full));
                    return Err(no_memory(full));
                }
                h.must_grow(n);
            }
        }
        self.is(bytes);
        Ok(())
    }

    /// It is `bytes`, whether there is room or not.
    pub fn is(&mut self, bytes: usize) {
        self.bytes = bytes;
        if let Some(h) = &mut self.hold {
            match bytes.checked_sub(h.size()) {
                Some(0) => {}
                Some(more) => h.must_grow(more),
                None => match &self.place {
                    Some((killer, all)) => killer.place().give(h, h.size() - bytes, Some(all)),
                    None => h.shrink_to(bytes),
                },
            }
        }
    }
}

/// The place has it back.
impl Drop for Kept {
    fn drop(&mut self) {
        if self.place.is_some() {
            self.is(0);
        }
    }
}

pub fn no_memory(full: Full) -> Error {
    Error::new(1041, format!("Out of memory: {full}"))
}

/// A session's `@variables`.
#[derive(Default)]
pub struct UserVars {
    all: HashMap<String, (Value, Type)>,
    kept: Kept,
}

impl UserVars {
    pub fn new(room: Option<Arc<dyn Room>>) -> UserVars {
        UserVars { all: HashMap::new(), kept: Kept::new(room) }
    }

    /// Those of a session that slept.
    pub fn wake(all: HashMap<String, (Value, Type)>, room: Option<Arc<dyn Room>>) -> UserVars {
        let mut kept = Kept::new(room);
        kept.is(all.iter().map(|(n, (v, _))| size(n, v)).sum());
        UserVars { all, kept }
    }

    pub fn insert(&mut self, name: String, value: (Value, Type)) -> Result<()> {
        let mut value = (value.0.own(), value.1);
        // (`NULL` itself leaves the type that the variable was of. One that never had a value has none then.)
        if let (Type { kind: Kind::Null, .. }, Some((_, was))) = (&value.1, self.all.get(&name)) {
            value.1 = was.clone();
        }
        let before = self.all.get(&name).map_or(0, |(v, _)| size(&name, v));
        self.kept.set(self.kept.bytes() - before + size(&name, &value.0))?;
        self.all.insert(name, value);
        Ok(())
    }
}

impl Deref for UserVars {
    type Target = HashMap<String, (Value, Type)>;
    fn deref(&self) -> &Self::Target {
        &self.all
    }
}

fn size(name: &str, v: &Value) -> usize {
    name.len() + v.heap_size() + ENTRY
}

/// A statement takes so many times what its tree does: there are a plan and rows made of it.
/// (tests/memory.rs of mysql-server measures it.)
const WITH_PLAN: usize = 3;
/// A longer text counts itself too: the statement at work has a copy.
pub const LONG: usize = 64 << 10;
/// Parsing and binding one of so many bytes takes milliseconds, and hands the thread on.
pub const LONG_WORK: usize = 32 << 10;

/// Parse the first statement of `sql`, what becomes of it counted in `tree` for as long as the statement
/// runs.
pub fn parse(sql: &[u8], mode: &mysql_parser::Mode, tree: &mut Kept) -> std::result::Result<mysql_parser::Parsed, mysql_parser::ParseError> {
    // Of the first statement's length only this much is known, but it needs no parsing: one too long for its
    // copy is refused before.
    let least = memchr::memchr(b';', sql).unwrap_or(sql.len());
    let least = if least > LONG { least } else { 0 };
    let refused = |e: Error| mysql_parser::ParseError { code: e.code, sqlstate: "HY000", message: e.message };
    tree.is(0);
    tree.set(least).map_err(refused)?;
    let parsed = crate::walk::roomy(sql.len(), || mysql_parser::parse_within(sql, mode, &mut room(tree)))?;
    let text = parsed.statement.span.of(sql).len();
    tree.set(tree.bytes() - least + if text > LONG { text } else { 0 }).map_err(refused)?;
    Ok(parsed)
}

/// The bytes of literals are there once for all that is made of them.
fn room(tree: &mut Kept) -> impl FnMut(usize, usize) -> bool {
    tree.plan = 0;
    |n, literals| {
        let fits = tree.set(tree.bytes() + n * WITH_PLAN + literals).is_ok();
        tree.plan += if fits { n * (WITH_PLAN - 1) } else { 0 };
        fits
    }
}

/// [`parse`] of a text that is shared, and counted, by whoever has it: long strings are parts of it.
pub fn parse_shared(sql: &Bytes, mode: &mysql_parser::Mode, tree: &mut Kept) -> std::result::Result<mysql_parser::Parsed, mysql_parser::ParseError> {
    tree.is(0);
    crate::walk::roomy(sql.len(), || mysql_parser::parse_shared(sql, mode, &mut room(tree)))
}

/// Some rows of a long INSERT ([`mysql_parser::rows`]), counted in `tree` as a statement of them alone.
pub fn rows(sql: &Bytes, mode: &mysql_parser::Mode, most: usize, tree: &mut Kept) -> std::result::Result<(Vec<Vec<mysql_parser::ast::Expr>>, usize), mysql_parser::ParseError> {
    crate::walk::roomy(sql.len(), || mysql_parser::rows(sql, mode, most, &mut room(tree)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use budget::{Budget, Share};

    struct Of(Arc<Budget>);

    impl Room for Of {
        fn hold(&self) -> Hold {
            self.0.nothing(&self.who())
        }
        fn who(&self) -> Who {
            Who::new("a", "a")
        }
    }

    #[test]
    fn a_variable_is_kept_only_if_there_is_room_and_gives_it_back() {
        let room = Arc::new(Of(Budget::new(Share { node: 30_000, owner: 30_000, database: 30_000 })));
        let mut vars = UserVars::new(Some(room.clone()));
        let text = |n: usize| (Value::bytes(vec![b'x'; n]), Type::double());
        vars.insert("a".into(), text(20_000)).unwrap();
        assert_eq!(vars.insert("b".into(), text(10_000)).unwrap_err().code, 1041);
        assert_eq!((vars.len(), room.0.held()), (1, 20_001 + ENTRY));
        // Another value in its place needs only the difference.
        vars.insert("a".into(), text(25_000)).unwrap();
        vars.insert("a".into(), text(10)).unwrap();
        vars.insert("b".into(), text(10_000)).unwrap();
        // A part of a long text doesn't keep the text.
        let long = bytes::Bytes::from(vec![b'x'; 50_000]);
        vars.insert("b".into(), (Value::Bytes(mysql_types::Text::part_of(&long, long.slice(..9))), Type::double())).unwrap();
        assert!(long.is_unique());
        vars.insert("b".into(), text(10_000)).unwrap();
        // What woke is there already.
        let woken = UserVars::wake([("c".to_string(), text(90_000))].into(), Some(room.clone()));
        assert_eq!(vars.insert("a".into(), text(5000)).unwrap_err().code, 1041);
        drop((vars, woken));
        assert_eq!(room.0.held(), 0);
    }
}
