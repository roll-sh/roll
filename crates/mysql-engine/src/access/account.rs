//! The accounts of a database: users and roles, and what each was granted.
//!
//! **Where they are.** What an account is and may do is in the tenant's own store, beside its
//! tables, so that a branch and a restore have the accounts their views and routines run as. What
//! checks a password is not: it is in the control plane's catalog ([`Directory`]), where a login is
//! refused without waking the database, and where no copy of the data takes it along.
//! docs/databases/mysql-users.md has the whole of it.
//!
//! One engine has a tenant at a time (the store fences the others), so what is read once is what is
//! there: sessions compare [`Accounts::version`] before each statement.

#[cfg(test)]
use super::privilege::DYNAMIC;
use super::privilege::Privileges as P;
use crate::api::Killer;
use crate::catalog::Definition;
use crate::catalog::keys::{ACCOUNT, ACCOUNT_SETTINGS};
use crate::catalog::store::parse;
use crate::error::from_store;
use async_trait::async_trait;
use kv_store::{Db, KeyRange, ScanOptions, Span, TxOptions};
use mysql_types::{Collation, Error, Kind, Result, Type, Value};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Accounts of one database, and what one of them takes as it is stored.
const MAX_ACCOUNTS: usize = 1000;
const MAX_BYTES: usize = 1 << 20;

/// `'user'@'host'`
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Who {
    pub user: String,
    pub host: String,
}

impl Who {
    pub fn new(user: impl Into<String>, host: impl Into<String>) -> Who {
        Who { user: user.into(), host: host.into() }
    }

    /// `'user'@'host'`, as most messages have it.
    pub fn quoted(&self) -> String {
        format!("'{}'@'{}'", self.user, self.host)
    }

    /// `user@host`: CURRENT_USER(), a definer.
    pub fn plain(&self) -> String {
        format!("{}@{}", self.user, self.host)
    }

    /// The account [`Who::plain`] wrote.
    pub fn parse(plain: &str) -> Who {
        let (user, host) = plain.rsplit_once('@').unwrap_or((plain, "%"));
        Who::new(user, host)
    }
}

/// `` `user`@`host` ``, as SHOW GRANTS and the messages about roles have it.
impl fmt::Display for Who {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", crate::show::quoted(&self.user), crate::show::quoted(&self.host))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub who: Who,
    /// Another one for every CREATE USER, whatever the name: a login names the account it was
    /// checked for, and one that is gone lets nobody in.
    pub id: u64,
    /// Made through roll's API, at this moment: its name and password are kept there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed: Option<i64>,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub expired: bool,
    #[serde(default)]
    pub password_ms: i64,
    /// `PASSWORD EXPIRE INTERVAL n DAY`; 0 is NEVER.
    #[serde(default)]
    pub lifetime_days: Option<u32>,
    #[serde(default)]
    pub require_tls: bool,
    #[serde(default)]
    pub max_user_connections: u32,
    /// `ATTRIBUTE '{…}'`, where COMMENT is the member `comment`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attributes: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default)]
    pub grants: Grants,
    /// Roles granted to it, and whether WITH ADMIN OPTION.
    #[serde(default)]
    pub roles: Vec<(Who, bool)>,
    #[serde(default)]
    pub default_roles: BTreeSet<Who>,
    /// Which accounts those roles are ([`Account::identity`]): another one of the name isn't granted.
    #[serde(default)]
    pub role_ids: Vec<(Who, u64)>,
}

impl Definition for Account {}
impl Definition for Settings {}

impl Account {
    /// What no other account ever has, made in SQL or through the API.
    fn identity(&self) -> u64 {
        self.managed.map_or(self.id, |at| at as u64 | 1 << 63)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grants {
    pub global: P,
    /// And whether WITH GRANT OPTION.
    pub dynamic: BTreeMap<String, bool>,
    /// Partial revokes: what `global` doesn't give in a schema.
    pub revoked: BTreeMap<String, P>,
    /// By schema, whose name is a pattern.
    pub schemas: BTreeMap<String, P>,
    /// By schema, then table.
    pub tables: BTreeMap<String, BTreeMap<String, TableGrant>>,
    pub routines: BTreeSet<RoutineGrant>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TableGrant {
    pub all: P,
    pub columns: BTreeMap<String, P>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineGrant {
    pub schema: String,
    pub function: bool,
    /// Lower case: routines are named without it.
    pub name: String,
    pub privileges: P,
}

/// One for each routine.
impl Ord for RoutineGrant {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        (&self.schema, self.function, &self.name).cmp(&(&o.schema, o.function, &o.name))
    }
}

impl PartialOrd for RoutineGrant {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

/// Where a pattern's first wildcard is, or the `\` before one, and 0 for none: the server looks
/// through the patterns of a user in this order, and the first that fits is the one that counts.
pub fn wildness(pattern: &str) -> usize {
    pattern.find(['%', '_', '\\']).map_or(0, |at| at + 1)
}

/// A schema's name under a pattern of GRANT: `%`, `_`, and `\` before either.
pub fn fits(pattern: &str, name: &str) -> bool {
    mysql_types::collation::Like::new(pattern.as_bytes(), Some('\\'), mysql_types::Collation::by_name("utf8mb3_bin").expect("a collation there is")).matches(name.as_bytes())
}

impl Grants {
    /// What it gives on everything in a schema.
    pub fn schema(&self, name: &str, literal: bool) -> P {
        let global = self.global - self.revoked.get(name).copied().unwrap_or_default();
        let own = match self.schemas.get(name) {
            Some(p) => *p,
            // With partial revokes a pattern is a name like any other.
            None if literal => P::NONE,
            None => {
                let found = self.schemas.iter().filter(|(p, _)| wildness(p) > 0 && fits(p, name)).min_by_key(|(p, _)| wildness(p));
                found.map_or(P::NONE, |(_, p)| *p)
            }
        };
        global | own
    }

    pub fn on_table(&self, schema: &str, table: &str) -> Option<&TableGrant> {
        self.tables.get(schema)?.get(table)
    }

    pub fn on_routine(&self, schema: &str, function: bool, name: &str) -> P {
        self.routines.iter().find(|r| r.schema == schema && r.function == function && r.name.eq_ignore_ascii_case(name)).map_or(P::NONE, |r| r.privileges)
    }

    /// With what others have: roles that are active together.
    pub fn with(&mut self, o: &Grants) {
        // A schema is closed off only as far as none of them gives it.
        let schemas: BTreeSet<&String> = self.revoked.keys().chain(o.revoked.keys()).collect();
        let revoked = schemas.into_iter().filter_map(|s| {
            let of = |g: &Grants| g.global - g.revoked.get(s).copied().unwrap_or_default();
            let gone = (self.global | o.global) - of(self) - of(o);
            (!gone.is_empty()).then(|| (s.clone(), gone))
        }).collect();
        self.revoked = revoked;
        self.global |= o.global;
        for (d, grant) in &o.dynamic {
            *self.dynamic.entry(d.clone()).or_default() |= *grant;
        }
        for (s, p) in &o.schemas {
            *self.schemas.entry(s.clone()).or_default() |= *p;
        }
        for (s, tables) in &o.tables {
            for (t, g) in tables {
                let mine = self.tables.entry(s.clone()).or_default().entry(t.clone()).or_default();
                mine.all |= g.all;
                for (c, p) in &g.columns {
                    *mine.columns.entry(c.clone()).or_default() |= *p;
                }
            }
        }
        for r in &o.routines {
            let before = self.on_routine(&r.schema, r.function, &r.name);
            self.routines.replace(RoutineGrant { privileges: r.privileges | before, ..r.clone() });
        }
    }
}

/// A user of roll's API: the control plane has its password, its name, and whether it is there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Managed {
    pub name: String,
    pub read_only: bool,
    pub created_ms: i64,
}

/// What a login of an account made in SQL is checked with, before its database wakes.
#[derive(Clone, PartialEq, Eq)]
pub struct LoginRecord {
    /// The account's: what [`crate::Access::Account`] is given.
    pub id: u64,
    pub user: String,
    /// `%`, an address, a pattern of one or a network: [`LoginRecord::choose`] knows.
    pub host: String,
    /// `SHA256(SHA256(password))`. Never shown or logged: with it a weak password can be guessed, and
    /// with it and one login seen on the wire, whoever has both can log in.
    pub verifier: Verifier,
    pub locked: bool,
    pub require_tls: bool,
    /// 0: as many as the database may have.
    pub max_connections: u32,
    /// The API made it: the database's owner did, or somebody who may for them.
    pub owners: bool,
    /// The password before this one. It lets nobody in.
    pub before: Option<Before>,
}

/// A password that was replaced lately. An application may go on with it, which then isn't taken for somebody who guesses. (No `Debug`.)
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Before {
    pub verifier: [u8; 32],
    /// When somebody tried it last, or it was replaced. (Within hours: not every try is written.)
    pub tried_ms: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Verifier {
    /// The one that is kept for this `id` stays.
    Unchanged,
    /// Nobody logs in: a role, or a user made without a password.
    None,
    Is([u8; 32]),
}

impl fmt::Debug for LoginRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let verifier = match self.verifier {
            Verifier::Unchanged => "unchanged",
            Verifier::None => "none",
            Verifier::Is(_) => "…",
        };
        write!(f, "LoginRecord({} '{}'@'{}' {verifier} locked: {} tls: {} connections: {})", self.id, self.user, self.host, self.locked, self.require_tls, self.max_connections)
    }
}

impl LoginRecord {
    /// Of a user's accounts the one for a client from this address: the narrowest host that fits.
    pub fn choose(records: &[LoginRecord], from: IpAddr) -> Option<&LoginRecord> {
        records.iter().filter(|r| host_fits(&r.host, from)).min_by_key(|r| host_order(&r.host))
    }
}

/// Exact ones first, then networks, the smallest first (`/8` before a mask written out), then patterns, the
/// longest beginning first. Of two that begin alike the server takes the one made first or last; here it is
/// always the same. Last is everybody: `/0`, with which nobody gets into the server, then `%` and none.
fn host_order(host: &str) -> (u8, std::cmp::Reverse<(usize, &str)>) {
    let (kind, narrow) = match (wildness(host), network(host)) {
        _ if host.is_empty() => (6, 0),
        _ if host == "%" => (5, 0),
        (_, Some((_, 0))) => (4, 0),
        (_, Some((_, bits))) => (1 + host.split_once('/').is_some_and(|h| h.1.contains('.')) as u8, bits.count_ones() as usize),
        (0, None) => (0, 0),
        (n, None) => (3, n),
    };
    (kind, std::cmp::Reverse((narrow, host)))
}

/// `10.0.0.0/8` or `10.0.0.0/255.0.0.0`: its address and mask.
fn network(host: &str) -> Option<(u32, u32)> {
    let (net, mask) = host.split_once('/')?;
    let bits = match mask.parse::<u32>() {
        Ok(n) if n <= 32 => u32::MAX.checked_shl(32 - n).unwrap_or(0),
        _ => mask.parse::<Ipv4Addr>().ok()?.to_bits(),
    };
    Some((net.parse::<Ipv4Addr>().ok()?.to_bits(), bits))
}

/// No address is looked up as a name: a client on this machine is `localhost`, any other its address.
fn host_fits(host: &str, from: IpAddr) -> bool {
    let from = from.to_canonical();
    if host.is_empty() || host == "%" {
        return true;
    }
    if host == "localhost" {
        return from.is_loopback();
    }
    if host.contains('/') {
        return matches!((network(host), from), (Some((net, bits)), IpAddr::V4(ip)) if ip.to_bits() & bits == net);
    }
    host.parse::<IpAddr>().map_or_else(|_| fits(host, &from.to_string()), |h| h.to_canonical() == from)
}

/// The control plane's side of one database's users. The engine that has the database loaded calls
/// it, a statement at a time.
#[async_trait]
pub trait Directory: Send + Sync {
    /// The users made through the API, now.
    async fn managed(&self) -> Result<Vec<Managed>>;

    /// Keep what a login is checked with, in place of what was there for the same `id` or the same
    /// user and host.
    async fn put(&self, login: LoginRecord) -> Result<()>;

    async fn remove(&self, id: u64) -> Result<()>;
}

/// The global variables that are about accounts, each database's own.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub partial_revokes: bool,
    pub activate_all_roles_on_login: bool,
    /// As it was written.
    pub mandatory_roles: String,
}

impl Settings {
    /// As a system variable.
    pub fn value(&self, name: &str) -> (Value, Type) {
        let on = |b: bool| (Value::Int(b as i64), Type::int(Kind::BigInt, false));
        match name {
            "partial_revokes" => on(self.partial_revokes),
            "activate_all_roles_on_login" => on(self.activate_all_roles_on_login),
            _ => (Value::str(&self.mandatory_roles), Type::varchar(self.mandatory_roles.chars().count() as u32, Collation::DEFAULT)),
        }
    }

    /// As SHOW VARIABLES has it.
    pub fn text(&self, name: &str) -> String {
        let on = |b: bool| if b { "ON" } else { "OFF" }.to_string();
        match name {
            "partial_revokes" => on(self.partial_revokes),
            "activate_all_roles_on_login" => on(self.activate_all_roles_on_login),
            _ => self.mandatory_roles.clone(),
        }
    }

    /// `mandatory_roles`, read: names with a host or without, between commas. `None` for what isn't a
    /// list of names.
    pub fn roles(list: &str) -> Option<Vec<Who>> {
        fn name<'a>(s: &mut &'a str) -> Option<String> {
            let quote = s.chars().next().filter(|c| matches!(c, '`' | '\'' | '"'));
            let (found, rest): (&'a str, &'a str) = match quote {
                Some(q) => s[1..].split_once(q)?,
                None => s.split_at(s.find(['@', ',']).unwrap_or(s.len())),
            };
            *s = rest.trim_start();
            let found = if quote.is_some() { found } else { found.trim_end() };
            (!found.is_empty()).then(|| found.to_string())
        }
        let mut rest = list.trim();
        let mut out = Vec::new();
        while !rest.is_empty() {
            let user = name(&mut rest)?;
            let host = match rest.strip_prefix('@') {
                Some(r) => {
                    rest = r;
                    name(&mut rest)?.to_ascii_lowercase()
                }
                None => "%".into(),
            };
            out.push(Who { user, host });
            match rest.strip_prefix(',') {
                Some(r) if !r.trim().is_empty() => rest = r.trim_start(),
                None if rest.is_empty() => {}
                _ => return None,
            }
        }
        Some(out)
    }
}

/// All accounts, as of one version.
#[derive(Clone, Debug, Default)]
pub struct Known {
    pub version: u64,
    /// The control plane told of its users. A server of its own has nobody to: there an account that
    /// isn't known is one of those.
    pub complete: bool,
    pub accounts: BTreeMap<Who, Arc<Account>>,
    pub settings: Settings,
}

impl Known {
    pub fn get(&self, who: &Who) -> Option<&Arc<Account>> {
        self.accounts.get(who)
    }

    pub fn is_mandatory(&self, who: &Who) -> bool {
        Settings::roles(&self.settings.mandatory_roles).unwrap_or_default().contains(who)
    }

    /// The roles an account may turn on: those it was granted, and the mandatory ones there are.
    pub fn roles_of(&self, a: &Account) -> BTreeSet<Who> {
        let mandatory = Settings::roles(&self.settings.mandatory_roles).unwrap_or_default();
        let its = a.roles.iter().map(|(r, _)| r.clone()).chain(mandatory);
        its.filter(|r| *r != a.who && r.user != ROLL && self.accounts.contains_key(r)).collect()
    }

    /// By a grant of its own, or through a role.
    pub fn has_system_user(&self, who: &Who) -> bool {
        self.closure([who.clone()]).iter().any(|a| a.grants.dynamic.contains_key("SYSTEM_USER"))
    }

    fn role_ids(&self, a: &Account) -> Vec<(Who, u64)> {
        a.roles.iter().filter_map(|(r, _)| Some((r.clone(), self.accounts.get(r)?.identity()))).collect()
    }

    /// Those it has on when it logs in, or a view runs as it.
    pub fn roles_at_login(&self, a: &Account) -> BTreeSet<Who> {
        let all = self.roles_of(a);
        if self.settings.activate_all_roles_on_login {
            return all;
        }
        all.intersection(&a.default_roles).cloned().collect()
    }

    /// The roles, and the roles they were granted, and so on.
    pub fn closure(&self, roles: impl IntoIterator<Item = Who>) -> Vec<Arc<Account>> {
        let mut seen = BTreeSet::new();
        let mut next: Vec<Who> = roles.into_iter().collect();
        let mut out = Vec::new();
        while let Some(who) = next.pop() {
            let Some(a) = self.accounts.get(&who).filter(|_| seen.insert(who)) else { continue };
            next.extend(a.roles.iter().map(|(r, _)| r.clone()));
            out.push(a.clone());
        }
        out
    }
}

/// The user roll itself is in every database: whoever uses it over the HTTP API. What it makes runs as
/// it, whichever of the database's users come and go.
pub const ROLL: &str = "roll";

fn roll() -> Account {
    Account { who: Who::new(ROLL, "%"), managed: Some(0), locked: true, grants: full(), ..Account::default() }
}

/// What the first user of a database has, and every other the API makes with full access: all that a
/// customer may do. Not there: files (FILE), the server's own process and settings (SHUTDOWN, SUPER,
/// SYSTEM_VARIABLES_ADMIN), replication and its logs, tablespaces.
pub fn full() -> Grants {
    const THEIRS: [&str; 15] = [
        "ALLOW_NONEXISTENT_DEFINER", "APPLICATION_PASSWORD_ADMIN", "BACKUP_ADMIN", "CONNECTION_ADMIN", "FLUSH_OPTIMIZER_COSTS", "FLUSH_PRIVILEGES", "FLUSH_STATUS",
        "FLUSH_TABLES", "FLUSH_USER_RESOURCES", "OPTIMIZE_LOCAL_TABLE", "ROLE_ADMIN", "SESSION_VARIABLES_ADMIN", "SET_ANY_DEFINER", "SHOW_ROUTINE", "XA_RECOVER_ADMIN",
    ];
    // (REPLICATION CLIENT asks about replicas: there are none, and mydumper asks.)
    let global = (P::GLOBAL - P::FILE - P::SHUTDOWN - P::SUPER - P::REPLICATION_SLAVE - P::CREATE_TABLESPACE) | P::GRANT;
    Grants { global, dynamic: THEIRS.iter().map(|d| (d.to_string(), true)).collect(), ..Grants::default() }
}

/// A user of the API that may only read.
pub fn read_only() -> Grants {
    Grants { global: P::SELECT | P::SHOW_VIEW | P::SHOW_DATABASES, ..Grants::default() }
}

/// Everything there is: what a real server's `root` has, and nobody in a customer's database.
#[cfg(test)]
pub fn root() -> Grants {
    Grants { global: P::GLOBAL | P::GRANT, dynamic: DYNAMIC.iter().map(|d| (d.to_string(), true)).collect(), ..Grants::default() }
}

/// An account roll's API made.
pub fn managed(m: &Managed) -> Account {
    let grants = if m.read_only { read_only() } else { full() };
    Account { who: Who::new(&m.name, "%"), managed: Some(m.created_ms), password_ms: m.created_ms, grants, ..Account::default() }
}

pub struct Accounts {
    db: Db,
    directory: Option<Arc<dyn Directory>>,
    read: Arc<Read>,
    /// One statement changes accounts at a time.
    turn: Arc<tokio::sync::Mutex<()>>,
}

/// What was read, and is as it's stored until a change of it is.
struct Read {
    known: Mutex<Option<Arc<Known>>>,
    version: AtomicU64,
}

/// A change's commit has this, and lets go of it as soon as others see it, also if nobody waits for that any more: a right that was
/// taken away is gone then. After an error too: whether it was stored isn't sure. And only then it's the next change's turn: one that
/// was made of the accounts from before would give that right back.
struct Forgets {
    read: Arc<Read>,
    _turn: tokio::sync::OwnedMutexGuard<()>,
}

impl Drop for Forgets {
    fn drop(&mut self) {
        self.read.forget();
    }
}

impl Read {
    fn forget(&self) {
        // (Both under the lock: whoever puts a list there looks whether it is still what was read.)
        // (While a commit unwinds a second panic would end the process.)
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        self.version.fetch_add(1, Ordering::AcqRel);
        *known = None;
    }
}

pub fn key(who: &Who) -> Vec<u8> {
    [&[ACCOUNT], who.user.as_bytes(), &[0], who.host.as_bytes()].concat()
}

fn broken(e: serde_json::Error) -> Error {
    Error::new(1033, format!("Incorrect information in the catalog: an account: {e}"))
}

impl Accounts {
    pub fn new(db: Db, directory: Option<Arc<dyn Directory>>) -> Accounts {
        Accounts { db, directory, read: Arc::new(Read { known: Mutex::default(), version: AtomicU64::new(1) }), turn: Arc::default() }
    }

    /// Is there somebody to keep passwords?
    pub fn directory(&self) -> Option<&Arc<dyn Directory>> {
        self.directory.as_ref()
    }

    /// Moves with every change.
    pub fn version(&self) -> u64 {
        self.read.version.load(Ordering::Acquire)
    }

    /// The control plane's users changed, or what is known may be wrong: read again when next asked.
    pub fn forget(&self) {
        self.read.forget();
    }

    pub async fn known(&self) -> Result<Arc<Known>> {
        if let Some(k) = &*self.read.known.lock().unwrap() {
            return Ok(k.clone());
        }
        let _turn = self.turn.lock().await;
        self.load().await
    }

    /// With the turn.
    async fn load(&self) -> Result<Arc<Known>> {
        loop {
            if let Some(k) = &*self.read.known.lock().unwrap() {
                return Ok(k.clone());
            }
            let version = self.version();
            let mut known = Known { version, complete: self.directory.is_some(), ..Known::default() };
            let managed = match &self.directory {
                Some(d) => d.managed().await?,
                None => vec![],
            };
            let tx = self.db.begin(TxOptions::default()).map_err(from_store)?;
            if let Some(b) = tx.get(&[ACCOUNT_SETTINGS]).await.map_err(from_store)? {
                known.settings = parse(&b)?;
            }
            let mut rows = tx.scan(KeyRange::from(Span::prefix(vec![ACCOUNT])), ScanOptions::default()).map_err(from_store)?;
            loop {
                let batch = rows.next_batch().await.map_err(from_store)?;
                if batch.is_empty() {
                    break;
                }
                for (_, v) in batch.iter() {
                    let a: Account = parse(v)?;
                    // What SQL granted to a user of the API goes with that user.
                    let there = a.managed.is_none_or(|at| managed.iter().any(|m| m.name == a.who.user && m.created_ms == at));
                    if there {
                        known.accounts.insert(a.who.clone(), Arc::new(a));
                    }
                }
            }
            tx.rollback().await.map_err(from_store)?;
            for m in &managed {
                let a = managed_or_known(m, &known);
                known.accounts.insert(a.who.clone(), a);
            }
            known.accounts.insert(roll().who, roll().into());
            // A role that was an account of the API goes with it, though there is a new one of its name.
            let gone: Vec<Arc<Account>> = known.accounts.values().filter(|a| known.role_ids(a) != a.role_ids || a.roles.len() != a.role_ids.len()).cloned().collect();
            for a in gone {
                let mut a = (*a).clone();
                let there = known.role_ids(&a);
                a.role_ids.retain(|r| there.contains(r));
                a.roles.retain(|(r, _)| a.role_ids.iter().any(|(its, _)| its == r));
                a.default_roles.retain(|r| a.role_ids.iter().any(|(its, _)| its == r) || known.is_mandatory(r));
                known.accounts.insert(a.who.clone(), a.into());
            }
            let known = Arc::new(known);
            let mut at = self.read.known.lock().unwrap();
            // Somebody said meanwhile that it changed: once more.
            if self.version() == version {
                *at = Some(known.clone());
                return Ok(known);
            }
        }
    }

    /// Begin a change. Nobody else's goes on until it is dropped or stored. `killer`: of the statement whose it is, which may wait
    /// for others here and for storage at its end.
    pub async fn change(&self, killer: &Killer) -> Result<Draft<'_>> {
        let turn = killer.wait("Waiting for another change of users", std::pin::pin!(self.turn.clone().lock_owned())).await?;
        let known = self.load().await?;
        Ok(Draft { accounts: self, turn, new: (*known).clone(), old: known, put: Vec::new(), killer: killer.clone() })
    }
}

fn managed_or_known(m: &Managed, known: &Known) -> Arc<Account> {
    let a = managed(m);
    match known.accounts.get(&a.who) {
        Some(k) if k.managed == a.managed => k.clone(),
        _ => Arc::new(a),
    }
}

/// Accounts as one statement leaves them: all of it, or nothing.
pub struct Draft<'a> {
    accounts: &'a Accounts,
    turn: tokio::sync::OwnedMutexGuard<()>,
    pub old: Arc<Known>,
    pub new: Known,
    /// For the control plane.
    put: Vec<LoginRecord>,
    killer: Killer,
}

impl Draft<'_> {
    pub fn get(&mut self, who: &Who) -> Option<&mut Account> {
        self.new.accounts.get_mut(who).map(Arc::make_mut)
    }

    /// What the control plane is to check a login of this account with from now on.
    pub fn login(&mut self, who: &Who, verifier: Verifier) {
        let Some(a) = self.new.accounts.get(who).filter(|a| a.managed.is_none()) else { return };
        self.put.retain(|l| l.id != a.id);
        self.put.push(LoginRecord {
            id: a.id, user: who.user.clone(), host: who.host.clone(), verifier, locked: a.locked, require_tls: a.require_tls, max_connections: a.max_user_connections, owners: false, before: None,
        });
    }

    /// The new password of the account `id`, if this gives it one.
    pub fn password_of(&self, id: u64) -> Option<[u8; 32]> {
        self.put.iter().find(|l| l.id == id).and_then(|l| match l.verifier {
            Verifier::Is(v) => Some(v),
            _ => None,
        })
    }

    /// Store it. Whatever fails between the two stores lets nobody in: a login needs the control
    /// plane's record and the account it names, so a record comes before its account and goes after.
    pub async fn commit(mut self) -> Result<()> {
        if self.new.accounts.len() > MAX_ACCOUNTS {
            return Err(Error::unsupported(format!("more than {MAX_ACCOUNTS} users and roles in a database")));
        }
        for a in self.new.accounts.values().cloned().collect::<Vec<_>>() {
            let role_ids = self.new.role_ids(&a);
            if role_ids != a.role_ids {
                self.new.accounts.insert(a.who.clone(), Account { role_ids, ..(*a).clone() }.into());
            }
        }
        let gone: Vec<u64> = {
            let ids: BTreeSet<u64> = self.new.accounts.values().map(|a| a.id).collect();
            self.old.accounts.values().filter(|a| a.managed.is_none() && !ids.contains(&a.id)).map(|a| a.id).collect()
        };
        // Counted, whether there is room or not: whoever fills the database must not keep others from throwing them out. It stays
        // little: one change at a time, and past `tx_memory` it goes to disk.
        let grow = kv_store::Grow(Arc::new(|hold, n| {
            hold.must_grow(n);
            Ok(())
        }));
        // KILL ends it while it waits for room. Not once the control plane has been told of a password: then it goes to its end.
        let (killer, told) = (self.killer.clone(), Arc::new(AtomicBool::new(false)));
        let is_told = told.clone();
        let ends = kv_store::Ends(Arc::new(move || {
            let (killer, is_told) = (killer.clone(), is_told.clone());
            Box::pin(async move {
                if is_told.load(Ordering::Acquire) {
                    std::future::pending::<()>().await;
                }
                killer.ended().await.into()
            })
        }));
        let tx = self.accounts.db.begin(TxOptions { grow: Some(grow), ends: Some(ends), ..TxOptions::default() }).map_err(from_store)?;
        for who in self.old.accounts.keys().filter(|w| !self.new.accounts.contains_key(w)) {
            tx.load(key(who).into(), None).await.map_err(from_store)?;
        }
        for (who, a) in &self.new.accounts {
            if self.old.accounts.get(who).is_some_and(|o| Arc::ptr_eq(o, a) || o == a) {
                continue;
            }
            let bytes = serde_json::to_vec(&**a).map_err(broken)?;
            if bytes.len() > MAX_BYTES {
                return Err(Error::unsupported(format!("an account with more than {MAX_BYTES} bytes of grants")));
            }
            tx.load(key(who).into(), Some(bytes.into())).await.map_err(from_store)?;
        }
        if self.new.settings != self.old.settings {
            let bytes = serde_json::to_vec(&self.new.settings).map_err(broken)?;
            tx.load(vec![ACCOUNT_SETTINGS].into(), Some(bytes.into())).await.map_err(from_store)?;
        }
        if let Some(d) = &self.accounts.directory {
            if !self.put.is_empty() {
                self.killer.check()?;
                told.store(true, Ordering::Release);
            }
            for l in self.put.drain(..) {
                d.put(l).await?;
            }
        }
        // (Whoever asks next reads them again.)
        tx.commit_holding(Forgets { read: self.accounts.read.clone(), _turn: self.turn }).await.map_err(from_store)?;
        if let Some(d) = &self.accounts.directory {
            for id in gone {
                // A record nobody has an account for opens nothing, and the next of its name replaces it.
                let _ = d.remove(id).await;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(host: &str) -> LoginRecord {
        LoginRecord { id: 1, user: "u".into(), host: host.into(), verifier: Verifier::Is([7; 32]), locked: false, require_tls: false, max_connections: 0, owners: false, before: None }
    }

    #[test]
    fn the_narrowest_host_that_fits_is_the_accounts() {
        let all = ["%", "10.%", "10.1.%", "10.1.2.3", "192.168.1.0/255.255.255.0", "172.16.0.0/12", "localhost", "db.example.com"].map(record);
        let host = |from: &str| LoginRecord::choose(&all, from.parse().unwrap()).unwrap().host.clone();
        assert_eq!(host("10.1.2.3"), "10.1.2.3");
        assert_eq!(host("::ffff:10.1.2.3"), "10.1.2.3");
        assert_eq!(host("10.1.9.9"), "10.1.%");
        assert_eq!(host("10.9.9.9"), "10.%");
        assert_eq!(host("192.168.1.77"), "192.168.1.0/255.255.255.0");
        assert_eq!(host("172.31.0.1"), "172.16.0.0/12");
        assert_eq!(host("127.0.0.1"), "localhost");
        assert_eq!(host("2001:db8::1"), "%");
        // Of networks the smallest, in whatever order they come.
        let mut nets = ["10.0.0.0/8", "10.1.0.0/255.255.0.0", "10.1.0.0/16", "10.1.2.0/24", "10.%"].map(record);
        for _ in 0..nets.len() {
            nets.rotate_left(1);
            let host = |from: &str| LoginRecord::choose(&nets, from.parse().unwrap()).unwrap().host.clone();
            assert_eq!([host("10.1.2.3"), host("10.1.3.3"), host("10.2.3.4")], ["10.1.2.0/24", "10.1.0.0/16", "10.0.0.0/8"]);
        }
        // The real server's order, in which each was dropped when it had been the one.
        let order = ["127.1.2.3", "127.1.2.3/32", "127.1.2.0/24", "127.0.0.0/8", "127.1.2.3/255.255.255.255", "127.0.0.0/255.0.0.0", "127.1.2.%", "127.1.%.3", "127.1.%", "127.%", "%.3", "%", ""];
        for back in [false, true] {
            let mut left: Vec<LoginRecord> = order.map(record).into();
            if back {
                left.reverse();
            }
            for host in order {
                assert_eq!(LoginRecord::choose(&left, "127.1.2.3".parse().unwrap()).unwrap().host, host);
                left.retain(|r| r.host != host);
            }
        }
        // Everybody comes last, however that is written.
        for all in ["0.0.0.0/0", "0.0.0.0/0.0.0.0"] {
            for narrow in ["10.1.2.3", "10.0.0.0/8", "10.0.0.0/255.0.0.0", "10.1.%", "1%", "%.3", "_0.1.2.3"] {
                assert_eq!(LoginRecord::choose(&[record(all), record(narrow)], "10.1.2.3".parse().unwrap()).unwrap().host, narrow);
            }
            assert_eq!(LoginRecord::choose(&[record("%"), record(all), record("")], "10.1.2.3".parse().unwrap()).unwrap().host, all);
        }
        assert!(LoginRecord::choose(&all[1..], "8.8.8.8".parse().unwrap()).is_none());
        assert!(!format!("{:?}", all[0]).contains('7'), "a verifier isn't shown");
    }

    #[test]
    fn of_the_patterns_that_fit_a_schema_the_first_counts() {
        let schemas = [("a%", P::INSERT), ("app", P::SELECT), ("app\\_x", P::DELETE)].map(|(s, p)| (s.to_string(), p)).into();
        let g = Grants { schemas, ..Grants::default() };
        assert_eq!(g.schema("app", false), P::SELECT);
        assert_eq!(g.schema("abc", false), P::INSERT);
        assert_eq!(g.schema("app_x", false), P::INSERT, "the wildcard comes first in a%");
        assert_eq!(g.schema("abc", true), P::NONE, "with partial revokes a pattern is a name");
    }

    #[test]
    fn a_schema_closed_to_one_role_is_open_when_another_gives_it() {
        let closed = |p| Grants { global: p, revoked: [("hr".to_string(), p)].into(), ..Grants::default() };
        let mut g = closed(P::SELECT | P::INSERT);
        g.with(&Grants { global: P::SELECT, ..Grants::default() });
        assert_eq!(g.schema("hr", true), P::SELECT);
        assert_eq!(g.revoked["hr"], P::INSERT);
        let mut g = closed(P::SELECT);
        g.with(&closed(P::SELECT));
        assert_eq!(g.schema("hr", true), P::NONE);
    }

    #[test]
    fn mandatory_roles_are_names_between_commas() {
        let read = |s: &str| Settings::roles(s).map(|l| l.iter().map(Who::plain).collect::<Vec<_>>());
        assert_eq!(read("a, `b c`@'H', d@10.%").unwrap(), ["a@%", "b c@h", "d@10.%"]);
        assert_eq!(read("").unwrap(), [""; 0]);
        assert_eq!(read("a b").unwrap(), ["a b@%"]);
        assert!(read("a,").is_none() && read("`a").is_none() && read("`a` b").is_none());
    }
}
