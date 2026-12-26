//! The names in a statement, each made whole once.
//!
//! `t` is a table of the current database, or of the one its trigger or foreign key is in. Were that
//! worked out once to ask whether the user may, and once more to do it, the two could mean two
//! tables. So [`super::rights::Rights::allow`] is what works it out: a name is written down in
//! [`Named`] by asking for it, and whatever carries the statement out takes it from there
//! ([`crate::session::Session::full_name`]). A name that nobody asked about isn't there, and is an
//! error, not a guess.

use super::privilege::Privileges as P;
use super::rights::Rights;
use crate::names::Name;
use mysql_parser::ast::{self, RoutineKind};
use mysql_types::{Error, Result};

/// By where each stands in the statement's tree, which lives as long as the statement runs.
#[derive(Debug, Default)]
pub struct Named(Vec<(usize, Name)>);

fn place(n: &ast::ObjectName) -> usize {
    std::ptr::from_ref(n).addr()
}

impl Named {
    pub fn get(&self, n: &ast::ObjectName) -> Result<Name> {
        let its = self.0.iter().find(|(at, _)| *at == place(n)).map(|(_, name)| name.clone());
        its.ok_or_else(|| Error::new(1105, format!("Unknown error: nobody asked whether '{}' may be used here", n.name.name)))
    }

    /// Was this very name asked about?
    pub fn has(&self, name: &Name) -> bool {
        self.0.iter().any(|(_, n)| n == name)
    }
}

/// A statement being asked about: for whom, and the names it had so far.
pub struct Asking<'a> {
    pub rights: &'a Rights,
    here: Option<&'a str>,
    named: Named,
}

impl<'a> Asking<'a> {
    pub fn new(rights: &'a Rights, here: Option<&'a str>) -> Asking<'a> {
        Asking { rights, here, named: Named::default() }
    }

    pub fn done(self) -> Named {
        self.named
    }

    pub fn schema(&self, n: Option<&ast::Ident>) -> Result<String> {
        let name = n.map(|n| n.name.as_str()).or(self.here);
        name.map(|n| canonical(n).into()).ok_or_else(|| Error::new(1046, "No database selected"))
    }

    fn name(&mut self, n: &ast::ObjectName) -> Result<Name> {
        let schema = self.schema(n.schema.as_ref())?;
        Ok(self.write_down(n, schema))
    }

    fn write_down(&mut self, n: &ast::ObjectName, schema: String) -> Name {
        let name = Name { schema, name: n.name.name.clone() };
        self.named.0.push((place(n), name.clone()));
        name
    }

    /// The table of a statement that takes the session's own temporary table first.
    pub fn table(&mut self, n: &ast::ObjectName, wanted: P) -> Result<Name> {
        let name = self.name(n)?;
        self.rights.on_table(&name, wanted)?;
        Ok(name)
    }

    /// The table, or view, that everybody calls so: what the session has of its own by this name
    /// gives no right to it.
    pub fn shared(&mut self, n: &ast::ObjectName, wanted: P) -> Result<Name> {
        let name = self.name(n)?;
        self.rights.on_shared(&name, wanted)?;
        Ok(name)
    }

    /// The same, of a name that is in this schema when it says nothing.
    pub fn shared_in(&mut self, schema: &str, n: &ast::ObjectName, wanted: P) -> Result<Name> {
        let schema = n.schema.as_ref().map_or(schema, |s| canonical(&s.name)).to_string();
        let name = self.write_down(n, schema);
        self.rights.on_shared(&name, wanted)?;
        Ok(name)
    }

    /// RENAME, by whichever statement. The table as it is called until then.
    pub fn rename(&mut self, old: &ast::ObjectName, new: &ast::ObjectName) -> Result<Name> {
        let old = self.shared(old, P::ALTER | P::DROP)?;
        self.shared(new, P::CREATE | P::INSERT)?;
        Ok(old)
    }

    pub fn some_shared(&mut self, n: &ast::ObjectName, wanted: P) -> Result<()> {
        let name = self.name(n)?;
        self.rights.some_shared(&name, wanted)
    }

    /// A table of which some columns are enough.
    pub fn some_of(&mut self, n: &ast::ObjectName, wanted: P) -> Result<()> {
        let name = self.name(n)?;
        self.rights.some_of(&name, wanted).map(|_| ())
    }

    pub fn describe(&mut self, n: &ast::ObjectName) -> Result<()> {
        let name = self.name(n)?;
        self.rights.describe(&name)
    }

    /// A foreign key's parent. It is where its child is, if it doesn't say.
    pub fn parent(&mut self, n: &ast::ObjectName, child: &Name) -> Result<()> {
        let schema = n.schema.as_ref().map_or(child.schema.as_str(), |s| canonical(&s.name)).to_string();
        let name = self.write_down(n, schema);
        self.rights.parent(&name, child)
    }

    pub fn routine(&mut self, kind: RoutineKind, n: &ast::ObjectName, wanted: P) -> Result<()> {
        let name = self.name(n)?;
        self.rights.routine(kind == RoutineKind::Function, &name, wanted)
    }

    /// What is asked of the schema that something is in.
    pub fn in_schema(&mut self, n: &ast::ObjectName, wanted: P) -> Result<()> {
        let name = self.name(n)?;
        self.rights.on_schema(&name.schema, wanted)
    }

    /// What it needs hangs on what it is, and is asked where that is found.
    pub fn later(&mut self, n: &ast::ObjectName) -> Result<Name> {
        self.name(n)
    }
}

/// These two are called so in any case of their letters; every other database is another one.
pub fn canonical(schema: &str) -> &str {
    ["information_schema", "performance_schema"].into_iter().find(|s| s.eq_ignore_ascii_case(schema)).unwrap_or(schema)
}
