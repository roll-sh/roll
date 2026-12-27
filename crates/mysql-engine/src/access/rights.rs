//! What a session may do: its account's grants and those of its active roles, and the one place that
//! says no.
//!
//! [`Rights::allow`] goes through every kind of statement and asks for what it needs before anything
//! is looked at, so that a refusal doesn't tell whether a table is there. What a query, a change of
//! rows or a stored program names is only known once it is bound: there the binder asks, with the
//! same functions ([`Rights::some_of`], [`Rights::column`], [`Rights::routine`]), as
//! the one whose rights count: the session, or the definer of the view.
//!
//! What a name in the statement means is settled here too, and only here ([`super::named`]).

use super::account::{Account, Grants, Known, Who, full};
use super::named::{Asking, Named};
use super::privilege::Privileges as P;
use crate::names::Name;
use mysql_parser::ast::{self, AlterAction, Flush, MaintenanceTask, PartitionTask, PrivilegeLevel, RoutineKind, Scope, SetItem, Show, StatementKind as S, TableElement};
use mysql_types::{Error, Result};
use std::collections::BTreeSet;
use std::sync::{Arc, RwLock};

#[derive(Clone)]
pub struct Rights {
    pub who: Who,
    /// Where the client is: some messages have it in place of the account's host.
    client: String,
    /// The roles SET ROLE turned on, granted still or not.
    pub roles: BTreeSet<Who>,
    account: Arc<Account>,
    /// The account's, and those of every role that is active, directly or not.
    grants: Grants,
    /// The roles it may grant to others.
    admin: BTreeSet<Who>,
    /// Partial revokes are on: a schema's name in a grant is no pattern.
    literal: bool,
    own: Own,
}

/// The session's temporary tables. Whoever made one may do with its rows what they like, as the
/// session or in a program it runs; a view never means one.
pub type Own = Arc<RwLock<BTreeSet<Name>>>;

/// The variables a session may set for itself only with a privilege.
const GUARDED: [&str; 8] = [
    "binlog_format", "bulk_insert_buffer_size", "character_set_filesystem", "pseudo_thread_id", "sql_log_bin", "gtid_next", "original_commit_timestamp", "pseudo_replica_mode",
];

/// 1227 with what would do: `A, B or C`.
pub fn needs_one_of(names: &str) -> Error {
    Error::new(1227, format!("Access denied; you need (at least one of) the {names} privilege(s) for this operation"))
}

impl Rights {
    pub fn new(known: &Known, account: &Arc<Account>, roles: BTreeSet<Who>, client: &str, own: Own) -> Rights {
        let mut r = Rights { roles, literal: known.settings.partial_revokes, own, ..Rights::fixed(account.clone(), client) };
        let may = known.roles_of(account);
        for a in known.closure(r.roles.intersection(&may).cloned()) {
            r.grants.with(&a.grants);
            r.admin.extend(admin_of(&a));
        }
        r
    }

    /// Those of an account by itself, whatever the catalog has: roll's own requests.
    pub fn fixed(account: Arc<Account>, client: &str) -> Rights {
        Rights { who: account.who.clone(), client: client.into(), roles: BTreeSet::new(), grants: account.grants.clone(), admin: admin_of(&account).collect(), account, literal: false, own: Own::default() }
    }

    /// Those of the definer of a view or a stored program, for one who uses it. 1449 when it is gone,
    /// and 1045 for those who couldn't have made something run as another.
    pub fn of_definer(&self, known: &Known, definer: &str) -> Result<Arc<Rights>> {
        let who = Who::parse(definer);
        let account = match known.get(&who) {
            Some(a) => a.clone(),
            // Users come from a control plane that isn't there: any of them had it all.
            None if !known.complete => Account { who, grants: full(), ..Account::default() }.into(),
            None if self.has_one_of("SUPER, SET_ANY_DEFINER") => return Err(Error::new(1449, format!("The user specified as a definer ({}) does not exist", who.quoted()))),
            None => return Err(self.no_server()),
        };
        let client = if account.who == self.who { &self.client } else { &account.who.host };
        Ok(Rights::new(known, &account, known.roles_at_login(&account), client, self.own.clone()).into())
    }

    /// The same, for what a view names.
    pub fn in_view(self: &Arc<Self>) -> Arc<Rights> {
        if self.own.read().unwrap().is_empty() { self.clone() } else { Rights { own: Own::default(), ..(**self).clone() }.into() }
    }

    /// The session's temporary tables, for whoever makes and drops them.
    pub fn own(&self) -> &Own {
        &self.own
    }

    /// The account's own, without its roles'.
    pub fn account(&self) -> &Arc<Account> {
        &self.account
    }

    /// The account's and its active roles' together.
    pub fn grants(&self) -> &Grants {
        &self.grants
    }

    // -- what there is

    pub fn global(&self) -> P {
        self.grants.global
    }

    pub fn dynamic(&self, name: &str) -> bool {
        self.grants.dynamic.contains_key(name)
    }

    pub fn schema(&self, name: &str) -> P {
        self.grants.schema(name, self.literal)
    }

    /// On the whole of a table.
    pub fn table(&self, n: &Name) -> P {
        self.granted(n) | if self.own.read().unwrap().contains(n) { P::DATA | P::DROP } else { P::NONE }
    }

    /// On what everybody calls so, whatever this session has of the name.
    fn granted(&self, n: &Name) -> P {
        self.schema(&n.schema) | self.grants.on_table(&n.schema, &n.name).map_or(P::NONE, |t| t.all)
    }

    /// On at least one of its columns, by a grant for columns.
    fn some_column(&self, n: &Name) -> P {
        self.grants.on_table(&n.schema, &n.name).map_or(P::NONE, |t| t.columns.values().fold(P::NONE, |a, c| a | *c))
    }

    /// On one column, by whatever grant.
    pub fn on_column(&self, n: &Name, column: &str) -> P {
        self.table(n) | self.column_granted(n, column)
    }

    fn column_granted(&self, n: &Name, column: &str) -> P {
        let its = self.grants.on_table(&n.schema, &n.name).and_then(|t| t.columns.iter().find(|(c, _)| crate::catalog::same_name(c, column)));
        its.map_or(P::NONE, |(_, p)| *p)
    }

    pub fn on_routine(&self, function: bool, n: &Name) -> P {
        self.schema(&n.schema) & (P::OF_ROUTINE | P::GRANT) | self.grants.on_routine(&n.schema, function, &n.name)
    }

    /// Of a list of names as the messages write it, at least one: static or dynamic.
    pub fn has_one_of(&self, names: &str) -> bool {
        let global = self.global();
        names.split(", ").flat_map(|n| n.split(" or ")).any(|n| P::named(n).map_or_else(|| self.dynamic(n), |p| global.has(p)))
    }

    // -- what is shown

    pub fn sees_schema(&self, name: &str) -> bool {
        is_shown(name) || self.global().has(P::SHOW_DATABASES) || self.enters(name)
    }

    /// USE: something in it, or a privilege on it.
    pub fn enters(&self, name: &str) -> bool {
        always(name) || !(self.schema(name) & P::OF_SCHEMA).is_empty() || self.grants.tables.contains_key(name) || self.grants.routines.iter().any(|r| r.schema == name)
    }

    /// Lists have the tables of everybody: one's own temporary table shows nothing of another's.
    pub fn sees_table(&self, n: &Name) -> bool {
        is_open(n) || !((self.granted(n) & P::OF_TABLE) | self.some_column(n)).is_empty()
    }

    pub fn is_own(&self, n: &Name) -> bool {
        self.own.read().unwrap().contains(n)
    }

    /// What `information_schema.columns` and SHOW COLUMNS say one may do with a column; empty for a
    /// column that isn't shown.
    pub fn column_shown(&self, n: &Name, column: &str) -> P {
        if is_open(n) { P::SELECT } else { (self.granted(n) | self.column_granted(n, column)) & P::OF_COLUMN }
    }

    /// Is a view's text shown?
    pub fn sees_view(&self, n: &Name) -> bool {
        self.granted(n).has(P::SHOW_VIEW)
    }

    /// Grants, passwords' age and all else in the schema `mysql`: those who may read its tables see
    /// other accounts than their own.
    pub fn sees_accounts(&self) -> bool {
        self.schema("mysql").has(P::SELECT)
    }

    // -- no

    /// 1142 for what is missing of `wanted` on a table.
    fn denied(&self, what: &str, table: &str) -> Error {
        Error::new(1142, format!("{what} command denied to user '{}'@'{}' for table '{table}'", self.who.user, self.client))
    }

    /// 1044, which has the account's host.
    pub fn no_schema(&self, name: &str) -> Error {
        Error::new(1044, format!("Access denied for user {} to database '{name}'", self.who.quoted()))
    }

    /// 1045, for what is asked of the whole server.
    pub fn no_server(&self) -> Error {
        Error::new(1045, format!("Access denied for user {} (using password: YES)", self.who.quoted()))
    }

    /// The whole of a table, which may be the session's own temporary one.
    pub fn on_table(&self, n: &Name, wanted: P) -> Result<()> {
        self.lacks(n, wanted - self.table(n))
    }

    /// The whole of a table or view that everybody calls so, whatever the session has of that name.
    pub fn on_shared(&self, n: &Name, wanted: P) -> Result<()> {
        self.lacks(n, wanted - self.granted(n))
    }

    fn lacks(&self, n: &Name, missing: P) -> Result<()> {
        match () {
            _ if missing.is_empty() || missing == P::SELECT && is_open(n) => Ok(()),
            // Nobody has more there than to read it.
            _ if always(&n.schema) => Err(self.no_schema(&n.schema)),
            _ => Err(self.denied(&missing.text(), &n.name)),
        }
    }

    /// A table a statement names, of which it changes or reads some columns. Where the answer hangs
    /// on which ones, it is `Some`: then [`Rights::column`] is asked for each.
    pub fn some_of(&self, n: &Name, wanted: P) -> Result<bool> {
        self.some_beside(n, wanted, self.table(n))
    }

    /// The same, of a table that everybody calls so.
    pub fn some_shared(&self, n: &Name, wanted: P) -> Result<()> {
        self.some_beside(n, wanted, self.granted(n)).map(|_| ())
    }

    fn some_beside(&self, n: &Name, wanted: P, whole: P) -> Result<bool> {
        let missing = wanted - whole;
        if missing.is_empty() || wanted == P::SELECT && is_open(n) {
            return Ok(false);
        }
        let never = missing - self.some_column(n);
        if never.is_empty() { Ok(true) } else { Err(self.denied(&never.text(), &n.name)) }
    }

    pub fn column(&self, n: &Name, column: &str, wanted: P) -> Result<()> {
        self.lacks_in(n, column, wanted - self.on_column(n, column))
    }

    /// Of a table that everybody calls so.
    pub fn shared_column(&self, n: &Name, column: &str, wanted: P) -> Result<()> {
        self.lacks_in(n, column, wanted - self.granted(n) - self.column_granted(n, column))
    }

    fn lacks_in(&self, n: &Name, column: &str, missing: P) -> Result<()> {
        if missing.is_empty() {
            return Ok(());
        }
        Err(Error::new(1143, format!("{} command denied to user '{}'@'{}' for column '{column}' in table '{}'", missing.text(), self.who.user, self.client, n.name)))
    }

    /// `*` over a table of which only some columns are one's own to read.
    pub fn every_column<'a>(&self, n: &Name, columns: impl IntoIterator<Item = &'a str>, wanted: P) -> Result<()> {
        match columns.into_iter().all(|c| self.on_column(n, c).has(wanted)) {
            true => Ok(()),
            false => Err(self.denied(&wanted.text(), &n.name)),
        }
    }

    /// SELECT … FOR UPDATE: to read isn't enough.
    pub fn lock_rows(&self, n: &Name) -> Result<()> {
        let its = self.table(n) | self.some_column(n);
        match (its & (P::UPDATE | P::DELETE | P::LOCK_TABLES)).is_empty() {
            true => Err(self.denied("SELECT with locking clause", &n.name)),
            false => Ok(()),
        }
    }

    /// A view may be made of what one may read or change.
    pub fn some_data(&self, n: &Name) -> Result<()> {
        let its = self.table(n) | self.some_column(n);
        match is_open(n) || !(its & P::DATA).is_empty() {
            true => Ok(()),
            false => Err(Error::new(1142, format!("ANY command denied to user {} for table '{}'", self.who.quoted(), n.name))),
        }
    }

    pub fn some_data_in(&self, n: &Name, column: &str) -> Result<()> {
        match is_open(n) || !((self.on_column(n, column) | self.table(n)) & P::DATA).is_empty() {
            true => Ok(()),
            false => Err(Error::new(1143, format!("ANY command denied to user {} for column '{column}' in table '{}'", self.who.quoted(), n.name))),
        }
    }

    /// All of a table, whichever columns are read.
    pub fn reads(&self, n: &Name) -> bool {
        is_open(n) || self.table(n).has(P::SELECT)
    }

    pub fn on_schema(&self, name: &str, wanted: P) -> Result<()> {
        if self.schema(name).has(wanted) { Ok(()) } else { Err(self.no_schema(name)) }
    }

    pub fn may_enter(&self, name: &str) -> Result<()> {
        if self.enters(name) { Ok(()) } else { Err(self.no_schema(name)) }
    }

    /// A stored program's call, change or DROP.
    pub fn routine(&self, function: bool, n: &Name, wanted: P) -> Result<()> {
        let missing = wanted - self.on_routine(function, n);
        let Some(what) = missing.names().next() else { return Ok(()) };
        let what = if what == "GRANT OPTION" { "grant" } else { &what.to_lowercase() };
        Err(Error::new(1370, format!("{what} command denied to user {} for routine '{}.{}'", self.who.quoted(), n.schema, n.name)))
    }

    /// One of these, for the whole server.
    pub fn server(&self, names: &str) -> Result<()> {
        if self.has_one_of(names) { Ok(()) } else { Err(needs_one_of(names)) }
    }

    /// SHOW COLUMNS, SHOW INDEX, DESCRIBE: for who may read it, or was granted anything on this very
    /// table.
    pub fn describe(&self, n: &Name) -> Result<()> {
        if is_open(n) || self.table(n).has(P::SELECT) || self.grants.on_table(&n.schema, &n.name).is_some() {
            return Ok(());
        }
        Err(self.denied("SELECT", &n.name))
    }

    /// SHOW CREATE VIEW, whichever way it was asked.
    pub fn show_view(&self, n: &Name) -> Result<()> {
        self.on_shared(n, P::SELECT)?;
        self.on_shared(n, P::SHOW_VIEW)
    }

    /// Of what is made to run as somebody: the maker, or anybody else for those who may choose.
    pub fn definer(&self, definer: Option<&ast::Account>, known: &Known) -> Result<Who> {
        let who = match definer {
            None | Some(ast::Account::Current) => return Ok(self.who.clone()),
            Some(a) => super::named(a, &self.who),
        };
        if who == self.who {
            return Ok(who);
        }
        self.server("SUPER or SET_ANY_DEFINER")?;
        if known.has_system_user(&who) && !self.dynamic("SYSTEM_USER") {
            return Err(needs_one_of("SYSTEM_USER"));
        }
        if known.get(&who).is_none() && !self.has_one_of("SUPER, ALLOW_NONEXISTENT_DEFINER") {
            return Err(Error::new(1449, format!("The user specified as a definer ({}) does not exist", who.quoted())));
        }
        Ok(who)
    }

    // -- each kind of statement

    /// May this session run the statement, as far as it can be told before it is bound? `here` is
    /// the current database. There is no arm for "any other": a kind that is new in the parser
    /// doesn't compile until somebody says here what it needs.
    ///
    /// The names it answers are those the statement's own work is done with.
    pub fn allow(&self, s: &S, here: Option<&str>) -> Result<Named> {
        let mut a = Asking::new(self, here);
        self.ask(s, &mut a)?;
        Ok(a.done())
    }

    fn ask(&self, s: &S, a: &mut Asking<'_>) -> Result<()> {
        match s {
            // Their tables, columns and functions are asked about where they are bound.
            S::Query(q) => match &q.into {
                Some(ast::SelectInto::OutFile { .. } | ast::SelectInto::DumpFile(_)) => self.server("FILE"),
                _ => Ok(()),
            },
            S::Insert(_) | S::Update(_) | S::Delete(_) | S::Do(_) => Ok(()),
            S::LoadData(l) => {
                if !l.local && !self.global().has(P::FILE) {
                    return Err(self.no_server());
                }
                let more = if l.duplicates == Some(ast::OnDuplicate::Replace) { P::DELETE } else { P::NONE };
                a.some_of(&l.table, P::INSERT | more)
            }
            S::Call { name, .. } => a.routine(RoutineKind::Procedure, name, P::EXECUTE),
            S::Handler(h) => match &**h {
                ast::HandlerStatement::Open { table, .. } => a.table(table, P::SELECT).map(|_| ()),
                // They name one that was opened.
                _ => Ok(()),
            },

            S::CreateDatabase { name, .. } => self.on_schema(&name.name, P::CREATE),
            S::AlterDatabase { name, .. } => self.on_schema(&a.schema(name.as_ref())?, P::ALTER),
            S::DropDatabase { name, .. } => self.on_schema(&name.name, P::DROP),
            S::CreateTable(c) => {
                if c.options.iter().any(|o| matches!(o, ast::TableOption::DataDirectory(_) | ast::TableOption::IndexDirectory(_))) && !self.global().has(P::FILE) {
                    return Err(self.no_server());
                }
                let n = match (c.temporary, &c.query) {
                    (true, _) => {
                        let n = a.later(&c.name)?;
                        self.on_schema(&n.schema, P::CREATE_TEMPORARY)?;
                        n
                    }
                    (false, Some(_)) => a.shared(&c.name, P::CREATE | P::INSERT)?,
                    (false, None) => a.shared(&c.name, P::CREATE)?,
                };
                if let Some(like) = &c.like {
                    a.table(like, P::SELECT)?;
                }
                for e in &c.elements {
                    if let TableElement::ForeignKey(f) = e {
                        a.parent(&f.references.table, &n)?;
                    }
                }
                Ok(())
            }
            S::AlterTable(t) => {
                let n = match new_name(t) {
                    Some(new) => a.rename(&t.name, new)?,
                    None => a.shared(&t.name, P::ALTER)?,
                };
                for x in &t.actions {
                    match x {
                        AlterAction::AddIndex(i) => read_by(i).iter().try_for_each(|n| self.on_shared(&Name { schema: a.schema(n.schema.as_ref())?, name: n.name.name.clone() }, P::SELECT))?,
                        AlterAction::AddForeignKey(f) => a.parent(&f.references.table, &n)?,
                        // Rows go, or change places with another table's.
                        AlterAction::DropPartitions(_) | AlterAction::Partitions { what: PartitionTask::Truncate, .. } => self.on_shared(&n, P::DROP)?,
                        AlterAction::Partitions { what: PartitionTask::Check, .. } => self.on_shared(&n, P::SELECT)?,
                        AlterAction::Partitions { what: PartitionTask::Analyze | PartitionTask::Optimize | PartitionTask::Repair, .. } => self.on_shared(&n, P::SELECT | P::INSERT)?,
                        AlterAction::ExchangePartition { table, .. } => {
                            let both = P::ALTER | P::INSERT | P::CREATE | P::DROP;
                            self.on_shared(&n, both)?;
                            a.shared(table, both)?;
                        }
                        _ => {}
                    }
                }
                Ok(())
            }
            S::RenameTable(pairs) => pairs.iter().try_for_each(|(old, new)| a.rename(old, new).map(|_| ())),
            // One's own temporary tables are one's own to drop.
            S::DropTable { temporary: true, names, .. } => names.iter().try_for_each(|n| a.later(n).map(|_| ())),
            // One goes before another of its name does.
            S::DropTable { names, .. } => names.iter().try_for_each(|n| a.table(n, P::DROP).map(|_| ())),
            S::DropView { names, .. } => names.iter().try_for_each(|n| a.shared(n, P::DROP).map(|_| ())),
            S::TruncateTable(n) => a.table(n, P::DROP).map(|_| ()),
            S::CreateIndex(c) => {
                a.shared(&c.table, P::INDEX)?;
                read_by(&c.index).iter().try_for_each(|n| self.on_shared(&Name { schema: a.schema(n.schema.as_ref())?, name: n.name.name.clone() }, P::SELECT))
            }
            S::DropIndex { table, .. } => a.shared(table, P::INDEX).map(|_| ()),
            S::CreateView(v) => {
                let n = a.shared(&v.name, P::CREATE_VIEW)?;
                if v.or_replace { self.on_shared(&n, P::DROP) } else { Ok(()) }
            }
            S::AlterView(v) => {
                let n = a.shared(&v.name, P::CREATE_VIEW)?;
                self.on_shared(&n, P::DROP)
            }
            // Its table is where the trigger is said to be, unless it says so itself.
            S::CreateTrigger(t) => {
                let schema = a.schema(t.name.schema.as_ref().or(t.table.schema.as_ref()))?;
                a.shared_in(&schema, &t.table, P::TRIGGER).map(|_| ())
            }
            // On its table: whoever drops it knows which that is ([`Rights::show_trigger`]).
            S::DropTrigger { name, .. } => a.later(name).map(|_| ()),
            S::CreateRoutine(r) => a.in_schema(&r.name, P::CREATE_ROUTINE),
            S::AlterRoutine { kind, name, .. } | S::DropRoutine { kind, name, .. } => a.routine(*kind, name, P::ALTER_ROUTINE),
            S::CreateEvent(e) => a.in_schema(&e.name, P::EVENT),
            S::AlterEvent(e) => {
                a.in_schema(&e.name, P::EVENT)?;
                e.rename.as_ref().map_or(Ok(()), |to| a.in_schema(to, P::EVENT))
            }
            S::DropEvent { name, .. } => a.in_schema(name, P::EVENT),

            S::CreateUser(c) => {
                self.server("CREATE USER")?;
                if c.default_roles.is_empty() { Ok(()) } else { self.pass_on_roles(&c.default_roles) }
            }
            S::DropUser { .. } | S::RenameUser(_) => self.server("CREATE USER"),
            S::AlterUser(u) => {
                let mine = u.users.iter().all(|u| self.is_me(&u.account));
                let only_password = u.default_role.is_none() && u.options == Default::default() && mine && u.users.iter().all(|u| !u.auth.is_empty());
                let own_roles = u.default_role.is_some() && mine;
                if only_password || own_roles { Ok(()) } else { self.server("CREATE USER") }
            }
            S::CreateRole { .. } => self.server("CREATE USER, CREATE ROLE"),
            S::DropRole { .. } => self.server("CREATE USER, DROP ROLE"),
            // Only what was granted can be turned on, which is looked at there.
            S::SetRole(_) => Ok(()),
            S::SetDefaultRole { users, .. } => if users.iter().all(|u| self.is_me(u)) { Ok(()) } else { self.server("CREATE USER") },
            S::SetPassword(p) => match &p.user {
                Some(u) if !self.is_me(u) => self.on_schema("mysql", P::UPDATE),
                _ => Ok(()),
            },
            S::Grant(g) => match &**g {
                ast::Grant::Privileges { privileges, on, .. } => self.pass_on(privileges, on, a),
                ast::Grant::Roles { roles, .. } => self.pass_on_roles(roles),
                ast::Grant::Proxy { .. } => self.proxy(),
            },
            S::Revoke(r) => match &r.what {
                ast::RevokeWhat::Privileges { privileges, on } => self.pass_on(privileges, on, a),
                ast::RevokeWhat::Everything => self.server("CREATE USER"),
                ast::RevokeWhat::Roles(roles) => self.pass_on_roles(roles),
                ast::RevokeWhat::Proxy(_) => self.proxy(),
            },

            S::Begin { .. } | S::Commit(_) | S::Rollback(_) | S::Savepoint(_) | S::RollbackTo(_) | S::ReleaseSavepoint(_) | S::UnlockTables => Ok(()),
            S::SetTransaction { scope, .. } => self.set(*scope, "transaction_isolation"),
            S::Xa(x) => match x {
                ast::Xa::Recover { .. } if !self.dynamic("XA_RECOVER_ADMIN") => {
                    Err(Error::new(1401, "XAER_RMERR: Fatal error occurred in the transaction branch - check your data for consistency"))
                }
                _ => Ok(()),
            },
            S::LockInstance | S::UnlockInstance => self.server("BACKUP_ADMIN"),
            S::LockTables(list) => list.iter().try_for_each(|l| {
                a.in_schema(&l.table, P::LOCK_TABLES)?;
                a.shared(&l.table, P::SELECT).map(|_| ())
            }),

            S::Set(items) => items.iter().try_for_each(|i| match i {
                SetItem::Variable { scope, base: None, name, .. } => self.set(*scope, &name.name),
                _ => Ok(()),
            }),
            S::Use(name) => self.may_enter(&name.name),
            // What is prepared is asked about when it runs, and a query when it is prepared too.
            S::Prepare { .. } | S::Execute { .. } | S::Deallocate(_) => Ok(()),
            // Whose connection it is is looked at there.
            S::Kill { .. } => Ok(()),

            S::Show(s) => self.ask_show(s, a),
            S::Describe { table, .. } => a.describe(table),
            S::Explain(e) => match &e.what {
                ast::ExplainWhat::Statement(s) => self.ask(&s.kind, a),
                ast::ExplainWhat::Connection(_) => Ok(()),
            },
            S::Help(_) => Ok(()),

            S::TableMaintenance(m) => {
                let wanted = match m.task {
                    MaintenanceTask::Check(_) | MaintenanceTask::Checksum { .. } => P::SELECT,
                    _ => P::SELECT | P::INSERT,
                };
                m.tables.iter().try_for_each(|t| a.some_shared(t, wanted))
            }
            S::Flush { what, .. } => what.iter().try_for_each(|f| match f {
                Flush::Tables { tables, lock } => {
                    self.server("RELOAD or FLUSH_TABLES")?;
                    if lock.is_none() {
                        return Ok(());
                    }
                    tables.iter().try_for_each(|t| {
                        a.in_schema(t, P::LOCK_TABLES)?;
                        a.shared(t, P::SELECT).map(|_| ())
                    })
                }
                Flush::Privileges => self.server("RELOAD or FLUSH_PRIVILEGES"),
                Flush::Status => self.server("RELOAD or FLUSH_STATUS"),
                Flush::UserResources => self.server("RELOAD or FLUSH_USER_RESOURCES"),
                Flush::OptimizerCosts => self.server("RELOAD or FLUSH_OPTIMIZER_COSTS"),
                Flush::Logs(_) => self.server("RELOAD"),
            }),

            // A stored program's own; each statement in it is asked about when it runs.
            S::Program(_) | S::Signal { .. } | S::GetDiagnostics(_) => Ok(()),
            // Nobody may do any of these: the answer is that there is none.
            S::Unsupported(_) => Ok(()),
        }
    }

    fn ask_show(&self, s: &Show, a: &mut Asking<'_>) -> Result<()> {
        match s {
            Show::Tables { schema: s, .. } | Show::TableStatus { schema: s, .. } | Show::Triggers { schema: s, .. } => self.may_enter(&a.schema(s.as_ref())?),
            Show::Events { schema: s, .. } => self.on_schema(&a.schema(s.as_ref())?, P::EVENT),
            Show::Columns { table, .. } | Show::Index { table, .. } => a.describe(table),
            Show::CreateDatabase { name, .. } => match self.enters(&name.name) {
                true => Ok(()),
                false => Err(Error::new(1044, format!("Access denied for user '{}'@'{}' to database '{}'", self.who.user, self.client, name.name))),
            },
            // Of a view more is asked, once it is known to be one ([`Rights::show_view`]).
            Show::CreateTable(n) => {
                let n = a.later(n)?;
                match is_open(&n) || !(self.table(&n) & P::OF_TABLE).is_empty() {
                    true => Ok(()),
                    false => Err(self.denied("SHOW", &n.name)),
                }
            }
            Show::CreateView(n) => {
                let n = a.later(n)?;
                self.show_view(&n)
            }
            Show::CreateEvent(n) => a.in_schema(n, P::EVENT),
            // Found first, and then asked about: `show_trigger`, `sees_routine`.
            Show::CreateTrigger(n) | Show::CreateRoutine { name: n, .. } | Show::RoutineCode { name: n, .. } => a.later(n).map(|_| ()),
            Show::CreateUser(u) => if self.is_me(u) { Ok(()) } else { self.on_schema("mysql", P::SELECT) },
            Show::Grants { user, .. } => match user {
                Some(u) if !self.is_me(u) => self.on_shared(&Name { schema: "mysql".into(), name: "user".into() }, P::SELECT),
                _ => Ok(()),
            },
            Show::Engine { .. } => self.server("PROCESS"),
            Show::BinaryLogs | Show::BinaryLogStatus | Show::ReplicaStatus { .. } => self.server("SUPER, REPLICATION CLIENT"),
            Show::BinlogEvents { .. } | Show::Replicas => self.server("REPLICATION SLAVE"),
            // Lists: each has only what the session may see.
            Show::Databases(_) | Show::OpenTables { .. } | Show::RoutineStatus { .. } | Show::ProcessList { .. } => Ok(()),
            // The session's own, and what is the same for everybody.
            Show::Variables { .. } | Show::Status { .. } | Show::Charsets(_) | Show::Collations(_) | Show::Engines | Show::Plugins | Show::Privileges
            | Show::Warnings(_) | Show::Errors(_) | Show::CountWarnings | Show::CountErrors | Show::Profiles | Show::Profile { .. } => Ok(()),
        }
    }

    /// A foreign key's parent, but for a table that is its own.
    pub fn parent(&self, parent: &Name, child: &Name) -> Result<()> {
        match parent == child || (self.granted(parent) | self.some_column(parent)).has(P::REFERENCES) {
            true => Ok(()),
            false => Err(self.denied("REFERENCES", &format!("{}.{}", parent.schema, parent.name))),
        }
    }

    fn set(&self, scope: Option<Scope>, name: &str) -> Result<()> {
        match scope {
            // Whoever asks is told that there is no such variable.
            _ if crate::vars::exists(name).is_err() => Ok(()),
            // roll has the server's settings, but a database's accounts are its own.
            Some(Scope::Global | Scope::Persist | Scope::PersistOnly) if super::is_setting(name) => self.server("SUPER, SYSTEM_VARIABLES_ADMIN or ROLE_ADMIN"),
            Some(Scope::PersistOnly) if !(self.dynamic("SYSTEM_VARIABLES_ADMIN") && self.dynamic("PERSIST_RO_VARIABLES_ADMIN")) => {
                Err(Error::new(3630, "Access denied; you need SYSTEM_VARIABLES_ADMIN and PERSIST_RO_VARIABLES_ADMIN privileges for this operation"))
            }
            // A dump's `SET @@GLOBAL.gtid_purged`, which changes nothing here.
            Some(Scope::Global) if crate::vars::is_taken(name) && self.dynamic("SESSION_VARIABLES_ADMIN") => Ok(()),
            Some(Scope::Global | Scope::Persist | Scope::PersistOnly) => self.server("SUPER or SYSTEM_VARIABLES_ADMIN"),
            _ => match GUARDED.iter().position(|g| g.eq_ignore_ascii_case(name)) {
                Some(at) if at < 5 => self.server("SUPER, SYSTEM_VARIABLES_ADMIN or SESSION_VARIABLES_ADMIN"),
                Some(_) => self.server("SUPER, SYSTEM_VARIABLES_ADMIN, SESSION_VARIABLES_ADMIN or REPLICATION_APPLIER"),
                None => Ok(()),
            },
        }
    }

    pub fn is_me(&self, a: &ast::Account) -> bool {
        super::named(a, &self.who) == self.who
    }

    fn proxy(&self) -> Result<()> {
        match self.global().has(P::GRANT) {
            true => Ok(()),
            false => Err(Error::new(1698, format!("Access denied for user '{}'@'{}'", self.who.user, self.client))),
        }
    }

    /// One can give, and take back, what one has WITH GRANT OPTION at that level.
    fn pass_on(&self, privileges: &[ast::Privilege], on: &PrivilegeLevel, a: &mut Asking<'_>) -> Result<()> {
        let asked = super::statements::asked(privileges, on)?;
        let wanted = asked.privileges | P::GRANT;
        match on {
            PrivilegeLevel::Global => {
                if (!asked.privileges.is_empty() || asked.dynamic.is_empty()) && !self.global().has(wanted) {
                    return Err(self.no_server());
                }
                match asked.dynamic.iter().all(|d| self.grants.dynamic.get(d) == Some(&true)) {
                    true => Ok(()),
                    false if asked.all => Err(self.no_server()),
                    false => Err(needs_one_of("GRANT OPTION")),
                }
            }
            // `*` is a pattern as `name.*` is, for the server too.
            PrivilegeLevel::CurrentDatabase | PrivilegeLevel::Database(_) => {
                let name = a.schema(if let PrivilegeLevel::Database(n) = on { Some(n) } else { None })?;
                // What a pattern gives in one schema it gives in others: one's own grant is to be for
                // all of them.
                let whole = self.global() | self.grants.schemas.get(&name).copied().unwrap_or_default();
                let has = if !self.literal && super::account::wildness(&name) > 0 { whole } else { self.schema(&name) };
                if has.has(wanted) { Ok(()) } else { Err(self.no_schema(&name)) }
            }
            PrivilegeLevel::Table(n) => {
                let columns = asked.columns.values().fold(P::NONE, |a, c| a | *c);
                a.shared(n, wanted | columns).map(|_| ())
            }
            PrivilegeLevel::Routine(kind, n) => a.routine(*kind, n, wanted),
        }
    }

    fn pass_on_roles(&self, roles: &[ast::Account]) -> Result<()> {
        let admin = |r: &ast::Account| self.admin.contains(&super::named(r, &self.who));
        match self.has_one_of("ROLE_ADMIN, SUPER") || roles.iter().all(admin) {
            true => Ok(()),
            false => Err(needs_one_of("WITH ADMIN, ROLE_ADMIN, SUPER")),
        }
    }
}

/// What is shown of stored programs.
impl Rights {
    pub fn sees_routine(&self, function: bool, n: &Name) -> bool {
        !(self.on_routine(function, n) & P::OF_ROUTINE).is_empty() || self.schema(&n.schema).has(P::CREATE_ROUTINE) || self.sees_every_body(&n.schema)
    }

    /// Is its body shown, which `definer` wrote?
    pub fn sees_body(&self, schema: &str, definer: &str) -> bool {
        self.who.plain() == definer || self.sees_every_body(schema)
    }

    /// Who may read everything, but for the schemas that are closed to them.
    fn sees_every_body(&self, schema: &str) -> bool {
        let closed = self.grants.revoked.get(schema).copied().unwrap_or_default();
        (self.global() - closed).has(P::SELECT) || self.dynamic("SHOW_ROUTINE")
    }

    pub fn sees_trigger(&self, table: &Name) -> bool {
        self.table(table).has(P::TRIGGER)
    }

    /// SHOW CREATE TRIGGER, once it is known which table it is on.
    pub fn show_trigger(&self, table: &Name) -> Result<()> {
        if self.sees_trigger(table) { Ok(()) } else { Err(needs_one_of("TRIGGER")) }
    }
}

fn admin_of(a: &Account) -> impl Iterator<Item = Who> + '_ {
    a.roles.iter().filter(|(_, admin)| *admin).map(|(r, _)| r.clone())
}

/// information_schema has for everybody what is theirs to see; no name is what SHOW … WHERE makes for
/// a moment.
fn always(schema: &str) -> bool {
    schema.is_empty() || schema.eq_ignore_ascii_case("information_schema")
}

fn is_shown(schema: &str) -> bool {
    always(schema) || schema.eq_ignore_ascii_case("performance_schema")
}

/// A table that everybody may read: of `performance_schema` those about the session itself.
fn is_open(n: &Name) -> bool {
    const OPEN: [&str; 8] = [
        "session_variables", "global_variables", "session_status", "global_status", "session_account_connect_attrs", "processlist", "persisted_variables", "variables_info",
    ];
    always(&n.schema) || n.schema.eq_ignore_ascii_case("performance_schema") && OPEN.iter().any(|o| o.eq_ignore_ascii_case(&n.name))
}

/// The name ALTER TABLE gives a table: of several RENAMEs the last one counts.
pub fn new_name(a: &ast::AlterTable) -> Option<&ast::ObjectName> {
    a.actions.iter().rev().find_map(|x| if let AlterAction::Rename(new) = x { Some(new) } else { None })
}

/// The tables that an index's expressions name, as copies: not for [`Asking`], which knows a name by its place. None may be there; whether one is isn't told to who can't read it.
fn read_by(i: &ast::IndexDef) -> Vec<ast::ObjectName> {
    struct Tables(Vec<ast::ObjectName>);
    impl crate::walk::Names for Tables {
        fn column(&mut self, _: &mut ast::ColumnName) {}
        fn table(&mut self, t: &mut ast::NamedTable) {
            self.0.push(t.name.clone());
        }
        fn items(&mut self, _: &mut Vec<ast::SelectItem>) {}
        fn join(&mut self, _: &mut ast::Join) {}
    }
    let mut found = Tables(Vec::new());
    for p in &i.parts {
        if let ast::IndexKey::Expr(e) = &p.key {
            crate::walk::expr(&mut e.clone(), &mut found);
        }
    }
    found.0
}
