//! CREATE USER, GRANT and their like. [`super::rights::Rights::allow`] has said yes already: here is
//! what they do, and what is wrong with them whoever asks.

use super::account::{Account, Draft, Grants, Known, ROLL, RoutineGrant, Settings, TableGrant, Verifier, Who};
use super::privilege::{DYNAMIC, Privileges as P};
use super::rights::{Rights, needs_one_of};
use super::named::canonical;
use super::{named, password};
use crate::catalog::programs::Kind;
use crate::catalog::{Relation, same_name};
use crate::names::Name;
use crate::session::{Session, now_micros};
use mysql_types::error::Level;
use mysql_parser::ast::{self, AuthOption, AuthSecret, Grant, PasswordExpire, PrivilegeKind, PrivilegeLevel, RevokeWhat, RoleChoice, RoutineKind, Setting, StatementKind as S, TlsRequirement, UserOptions};
use mysql_types::{Error, Result};
use std::collections::{BTreeMap, BTreeSet};

/// What a GRANT or REVOKE names, once each is known to exist at its level.
#[derive(Default)]
pub struct Asked {
    /// `ALL PRIVILEGES`
    pub all: bool,
    pub privileges: P,
    pub columns: BTreeMap<String, P>,
    pub dynamic: Vec<String>,
}

pub fn asked(privileges: &[ast::Privilege], on: &PrivilegeLevel) -> Result<Asked> {
    let level = match on {
        PrivilegeLevel::Global => P::GLOBAL,
        PrivilegeLevel::CurrentDatabase | PrivilegeLevel::Database(_) => P::OF_SCHEMA,
        PrivilegeLevel::Table(_) => P::OF_TABLE,
        PrivilegeLevel::Routine(..) => P::OF_ROUTINE,
    };
    let illegal = || Error::new(1144, "Illegal GRANT/REVOKE command; please consult the manual to see which privileges can be used");
    let global = matches!(on, PrivilegeLevel::Global);
    let mut out = Asked::default();
    for p in privileges {
        let its = match &p.kind {
            PrivilegeKind::All => {
                out.all = true;
                if global {
                    out.dynamic = DYNAMIC.map(String::from).to_vec();
                }
                level
            }
            PrivilegeKind::Static("USAGE") => P::NONE,
            PrivilegeKind::Static(name) => P::named(name).ok_or_else(illegal)?,
            PrivilegeKind::Dynamic(name) if !global => return Err(Error::new(3619, format!("Illegal privilege level specified for {name}"))),
            PrivilegeKind::Dynamic(name) => {
                if !DYNAMIC.contains(&name.as_str()) {
                    return Err(Error::new(1149, "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use"));
                }
                if !p.columns.is_empty() {
                    return Err(illegal());
                }
                out.dynamic.push(name.clone());
                continue;
            }
        };
        if !(level | P::GRANT).has(its) {
            return Err(match level {
                P::OF_SCHEMA => Error::new(1221, "Incorrect usage of DB GRANT and GLOBAL PRIVILEGES"),
                _ => illegal(),
            });
        }
        if p.columns.is_empty() {
            out.privileges |= its;
            continue;
        }
        if !matches!(on, PrivilegeLevel::Table(_)) || !P::OF_COLUMN.has(its) {
            return Err(illegal());
        }
        for c in &p.columns {
            *out.columns.entry(c.name.clone()).or_default() |= its;
        }
    }
    Ok(out)
}

/// 1396, for all that couldn't be done.
fn failed(what: &str, who: &[Who]) -> Result<()> {
    if who.is_empty() {
        return Ok(());
    }
    Err(Error::new(1396, format!("Operation {what} failed for {}", who.iter().map(Who::quoted).collect::<Vec<_>>().join(","))))
}

/// Every account that a statement is about, in whichever place.
fn accounts_in(s: &S) -> Vec<&ast::Account> {
    fn chosen(c: &RoleChoice) -> &[ast::Account] {
        match c {
            RoleChoice::AllExcept(l) | RoleChoice::Roles(l) => l,
            RoleChoice::Default | RoleChoice::None | RoleChoice::All => &[],
        }
    }
    match s {
        S::CreateUser(c) => c.users.iter().map(|u| &u.account).chain(&c.default_roles).collect(),
        S::AlterUser(a) => a.users.iter().map(|u| &u.account).chain(a.default_role.iter().flat_map(chosen)).collect(),
        S::SetPassword(p) => p.user.iter().collect(),
        S::DropUser { users: all, .. } | S::CreateRole { roles: all, .. } | S::DropRole { roles: all, .. } => all.iter().collect(),
        S::RenameUser(pairs) => pairs.iter().flat_map(|(a, b)| [a, b]).collect(),
        S::SetDefaultRole { roles, users } => users.iter().chain(chosen(roles)).collect(),
        S::Grant(g) => match &**g {
            Grant::Privileges { to, as_user, .. } => to.iter().chain(as_user.iter().map(|(a, _)| a)).collect(),
            Grant::Roles { roles, to, .. } => roles.iter().chain(to).collect(),
            Grant::Proxy { on, to, .. } => to.iter().chain([on]).collect(),
        },
        S::Revoke(r) => match &r.what {
            RevokeWhat::Roles(roles) => r.from.iter().chain(roles).collect(),
            RevokeWhat::Proxy(on) => r.from.iter().chain([on]).collect(),
            RevokeWhat::Privileges { .. } | RevokeWhat::Everything => r.from.iter().collect(),
        },
        _ => vec![],
    }
}

fn of_roll(what: &str, who: &Who) -> Error {
    Error::new(1396, format!("Operation {what} failed for {}: roll made this user, and its name and password are changed there (the dashboard, `roll mysql` or the API)", who.quoted()))
}

fn no_grant(who: &Who) -> Error {
    Error::new(1141, format!("There is no such grant defined for user '{}' on host '{}'", who.user, who.host))
}

fn unknown_id(who: &Who) -> Error {
    Error::new(3523, format!("Unknown authorization ID {who}"))
}

fn not_granted(role: &Who, to: &Who) -> Error {
    Error::new(3530, format!("{role} is not granted to {to}"))
}

fn mandatory(role: &Who) -> Error {
    Error::new(3628, format!("The role {role} is a mandatory role and can't be revoked or dropped. The restriction can be lifted by excluding the role identifier from the global variable mandatory_roles."))
}

fn check_name(known: &Known, who: &Who) -> Result<()> {
    if who.user.is_empty() {
        return Err(Error::unsupported("anonymous users"));
    }
    if who.user == ROLL {
        return Err(Error::new(1396, format!("Operation CREATE USER failed for {}: the name is roll's own", who.quoted())));
    }
    // Whoever comes from a narrower host than `%` would be that account and not the API's, whose password they have.
    if known.accounts.values().any(|a| a.managed.is_some() && a.who.user == who.user && a.who.host != who.host) {
        return Err(Error::new(1396, format!("Operation CREATE USER failed for {}: roll made a user of this name, which is that one from every host", who.quoted())));
    }
    if who.user.contains('\0') || who.host.contains('\0') {
        return Err(Error::new(1470, "A user's name can't have the character NUL in it"));
    }
    let long = |s: &str, what: &str, most: usize| match s.chars().count() > most {
        true => Err(Error::new(1470, format!("String '{s}' is too long for {what} (should be no longer than {most})"))),
        false => Ok(()),
    };
    long(&who.user, "user name", 32)?;
    long(&who.host, "host name", 255)
}

/// Another account's id. It fits a signed 64-bit column.
fn new_id() -> u64 {
    u64::from_be_bytes(roll_crypto::random_array()) >> 1 | 1
}

fn now_ms() -> i64 {
    now_micros() / 1000
}

/// What of a user's options roll doesn't keep is refused, and none is taken without being kept to.
fn check_options(o: &UserOptions) -> Result<()> {
    let default = |s: &Option<Setting>| matches!(s, None | Some(Setting::Default));
    let what = match () {
        _ if matches!(o.require, Some(TlsRequirement::X509 | TlsRequirement::Specific { .. })) => "clients' certificates (REQUIRE X509, SUBJECT, ISSUER, CIPHER)",
        _ if [o.max_queries, o.max_updates, o.max_connections].iter().any(|n| n.is_some_and(|n| n > 0)) => "limits per hour (MAX_QUERIES_PER_HOUR and the like)",
        _ if !default(&o.password_history) || !default(&o.password_reuse_days) => "PASSWORD HISTORY and PASSWORD REUSE INTERVAL",
        _ if !matches!(o.password_require_current, None | Some(Setting::Default | Setting::Value(0))) => "PASSWORD REQUIRE CURRENT",
        _ if o.failed_login_attempts.is_some_and(|n| n > 0) || matches!(o.password_lock, Some(ast::PasswordLock::Unbounded)) || matches!(o.password_lock, Some(ast::PasswordLock::Days(n)) if n > 0) => "FAILED_LOGIN_ATTEMPTS and PASSWORD_LOCK_TIME",
        _ => return Ok(()),
    };
    Err(Error::unsupported(what))
}

/// Do these change who may log in, and how?
fn about_login(o: &UserOptions) -> bool {
    UserOptions { comment: None, attribute: None, ..o.clone() } != UserOptions::default()
}

fn set_options(a: &mut Account, o: &UserOptions) -> Result<()> {
    if let Some(r) = &o.require {
        a.require_tls = *r != TlsRequirement::None;
    }
    if let Some(n) = o.max_user_connections {
        a.max_user_connections = u32::try_from(n).unwrap_or(u32::MAX);
    }
    match o.password_expire {
        None => {}
        Some(PasswordExpire::Now) => a.expired = true,
        Some(PasswordExpire::Default) => a.lifetime_days = None,
        Some(PasswordExpire::Never) => a.lifetime_days = Some(0),
        Some(PasswordExpire::Days(n)) => a.lifetime_days = Some(u16::try_from(n).ok().filter(|n| *n > 0).ok_or_else(|| Error::new(1525, format!("Incorrect DAY value: '{n}'")))?.into()),
    }
    if let Some(l) = o.locked {
        a.locked = l;
    }
    // Both are one document, a member at a time: NULL takes one away.
    let mut more = serde_json::Map::new();
    if let Some(c) = &o.comment {
        more.insert("comment".into(), String::from_utf8_lossy(c).into());
    }
    if let Some(json) = &o.attribute {
        match serde_json::from_slice(json) {
            Ok(serde_json::Value::Object(m)) => more.extend(m),
            _ => return Err(Error::new(3140, "Invalid JSON text in argument 1 to function ATTRIBUTE: \"The document is not a JSON object.\" at position 0.")),
        }
    }
    for (k, v) in more {
        let all = a.attributes.get_or_insert_default();
        match v.is_null() {
            true => _ = all.remove(&k),
            false => _ = all.insert(k, v),
        }
    }
    Ok(())
}

/// What an `IDENTIFIED …` leaves to check a login with; `None` when none is written.
fn verifier(auth: &[AuthOption], who: &Who, kept: bool) -> Result<Option<Verifier>> {
    let one = match auth {
        [] => return Ok(None),
        [one] => one,
        _ => return Err(Error::unsupported("more than one factor of authentication")),
    };
    match one.plugin.as_deref() {
        None => {}
        Some(p) if p.eq_ignore_ascii_case("caching_sha2_password") => {}
        Some(p) => return Err(Error::new(1524, format!("Plugin '{p}' is not loaded"))),
    }
    if one.retain || one.replace.is_some() {
        return Err(Error::unsupported("RETAIN CURRENT PASSWORD and REPLACE"));
    }
    let of = |p: &[u8]| password::verifier(p, &who.user).map(|v| Some(Verifier::Is(v)));
    match &one.secret {
        None => Ok(Some(Verifier::None)),
        Some(AuthSecret::Hash(_)) => Err(Error::unsupported("IDENTIFIED WITH … AS 'hash' (give the password itself with IDENTIFIED BY: only what checks it is kept)")),
        Some(AuthSecret::Random) => Err(Error::unsupported("IDENTIFIED BY RANDOM PASSWORD")),
        Some(AuthSecret::Password(_)) if !kept => Err(Error::unsupported("passwords of users made in SQL, on a server of its own without a control plane")),
        Some(AuthSecret::Password(p)) => of(p),
    }
}

/// The roles of `… DEFAULT ROLE` and `SET ROLE` for an account.
fn chosen(known: &Known, a: &Account, choice: &RoleChoice, me: &Who) -> Result<BTreeSet<Who>> {
    let may = known.roles_of(a);
    let list = |l: &[ast::Account]| l.iter().map(|r| {
        let r = named(r, me);
        if may.contains(&r) { Ok(r) } else { Err(not_granted(&r, &a.who)) }
    }).collect::<Result<BTreeSet<_>>>();
    Ok(match choice {
        RoleChoice::None => BTreeSet::new(),
        RoleChoice::Default => known.roles_at_login(a),
        RoleChoice::All => may.clone(),
        RoleChoice::AllExcept(l) => &may - &list(l)?,
        RoleChoice::Roles(l) => list(l)?,
    })
}

impl Rights {
    /// An account that has SYSTEM_USER is only for others that have it to change, and to be anybody's role.
    fn over(&self, known: &Known, a: &Who) -> Result<()> {
        match known.has_system_user(a) && !self.dynamic("SYSTEM_USER") {
            true => Err(needs_one_of("SYSTEM_USER")),
            false => Ok(()),
        }
    }
}

impl Session {
    pub(crate) async fn change_accounts(&mut self, s: &S) -> Result<()> {
        let me = self.rights.who.clone();
        let names = |l: &[ast::Account]| l.iter().map(|a| named(a, &me)).collect::<Vec<_>>();
        if let S::SetRole(choice) = s {
            let roles = chosen(&self.accounts, self.rights.account(), choice, &me)?;
            self.take_roles(roles);
            return Ok(());
        }
        self.may_change_accounts()?;
        // What roll made runs as its own user, whatever a customer gives and takes.
        if let Some(who) = accounts_in(s).into_iter().map(|a| named(a, &me)).find(|w| w.user == ROLL) {
            return Err(Error::new(1396, format!("Operation failed for {}: this user is roll's own", who.quoted())));
        }
        if let S::AlterUser(u) = s
            && u.default_role.is_some()
            && (u.options != Default::default() || u.users.iter().any(|u| !u.auth.is_empty() || u.discard_old))
        {
            // The grammar has one or the other: to do only one of them and say OK would be a lie.
            let text = String::from_utf8_lossy(&self.text.0).into_owned();
            let near = text.to_ascii_lowercase().rfind("default").map_or("", |at| text.get(at..).unwrap_or_default());
            let near: String = near.chars().take(80).collect();
            return Err(Error::new(1064, format!("You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near '{near}' at line 1")));
        }
        let engine = self.engine.clone();
        let kept = engine.accounts.directory().is_some();
        let mut d = engine.accounts.change(&self.killer).await?;
        match s {
            S::CreateUser(c) => {
                check_options(&c.options)?;
                let roles = names(&c.default_roles);
                if let Some(r) = roles.iter().find(|r| d.new.get(r).is_none()) {
                    return Err(Error::new(3162, format!("Authorization ID {r} does not exist.")));
                }
                let mut there = vec![];
                for u in &c.users {
                    let who = named(&u.account, &me);
                    check_name(&d.new, &who)?;
                    if u.discard_old {
                        return Err(Error::unsupported("DISCARD OLD PASSWORD"));
                    }
                    let secret = verifier(&u.auth, &who, kept)?;
                    if !self.is_new(&d, &who, c.if_not_exists, &mut there) {
                        continue;
                    }
                    let mut a = Account { who: who.clone(), id: new_id(), password_ms: now_ms(), ..Account::default() };
                    set_options(&mut a, &c.options)?;
                    a.roles = roles.iter().map(|r| (r.clone(), false)).collect();
                    a.default_roles = roles.iter().cloned().collect();
                    d.new.accounts.insert(who.clone(), a.into());
                    d.login(&who, secret.unwrap_or(Verifier::None));
                }
                failed("CREATE USER", &there)?;
                self.definers(&d, "CREATE USER").await?;
            }
            S::CreateRole { if_not_exists, roles } => {
                let mut there = vec![];
                for who in names(roles) {
                    check_name(&d.new, &who)?;
                    if self.is_new(&d, &who, *if_not_exists, &mut there) {
                        let a = Account { who: who.clone(), id: new_id(), password_ms: now_ms(), locked: true, expired: true, ..Account::default() };
                        d.new.accounts.insert(who, a.into());
                    }
                }
                failed("CREATE ROLE", &there)?;
                self.definers(&d, "CREATE ROLE").await?;
            }
            S::AlterUser(u) => self.alter_users(&mut d, u, &me, kept)?,
            S::SetPassword(p) => {
                let who = p.user.as_ref().map_or(me.clone(), |u| named(u, &me));
                let auth = AuthOption { plugin: None, secret: Some(p.password.clone()), replace: p.replace.clone(), retain: p.retain };
                self.rights.over(&d.new, &who)?;
                let a = d.get(&who).ok_or_else(|| Error::new(1133, "Can't find any matching row in the user table"))?;
                if a.managed.is_some() {
                    return Err(of_roll("SET PASSWORD", &who));
                }
                let secret = verifier(&[auth], &who, kept)?;
                (a.password_ms, a.expired) = (now_ms(), false);
                d.login(&who, secret.unwrap_or(Verifier::Unchanged));
            }
            S::DropUser { if_exists, users } => self.drop_accounts(&mut d, names(users), *if_exists, "DROP USER").await?,
            S::DropRole { if_exists, roles } => self.drop_accounts(&mut d, names(roles), *if_exists, "DROP ROLE").await?,
            S::RenameUser(pairs) => self.rename_accounts(&mut d, pairs, &me).await?,
            S::SetDefaultRole { roles, users } => {
                for who in names(users) {
                    self.default_roles(&mut d, &who, roles, &me)?;
                }
            }
            S::Grant(g) => match &**g {
                Grant::Privileges { as_user: Some(_), .. } => return Err(Error::unsupported("GRANT ... AS user")),
                Grant::Privileges { privileges, on, to, with_grant_option, as_user: None } => self.grant(&mut d, privileges, on, &names(to), *with_grant_option).await?,
                Grant::Roles { roles, to, with_admin_option } => {
                    let roles = names(roles);
                    roles.iter().try_for_each(|r| self.rights.over(&d.new, r))?;
                    grant_roles(&mut d, &roles, &names(to), *with_admin_option)?
                }
                Grant::Proxy { .. } => return Err(Error::unsupported("proxy users")),
            },
            S::Revoke(r) => self.revoke(&mut d, r, &me)?,
            _ => unreachable!("a statement about accounts"),
        }
        // Whose connections must go with them: a password that is changed may have been in other hands.
        let end: Vec<Who> = d.old.accounts.iter().filter(|(who, a)| {
            d.new.accounts.get(*who).is_none_or(|n| n.id != a.id || n.locked && !a.locked || n.password_ms != a.password_ms)
        }).map(|(who, _)| who.clone()).collect();
        let own = match self.login.access {
            crate::Access::Account { id, .. } => d.password_of(id),
            _ => None,
        };
        d.commit().await?;
        self.new_password = own.or(self.new_password);
        engine.processes.end(&end, self.login().connection_id);
        self.renew_rights().await
    }

    /// Whether an account is to be made, or stands in its own way.
    fn is_new(&mut self, d: &Draft<'_>, who: &Who, if_not_exists: bool, there: &mut Vec<Who>) -> bool {
        match d.new.get(who).is_none() {
            true => return true,
            false if if_not_exists => self.remark(3163, format!("Authorization ID {} already exists.", who.quoted())),
            false => there.push(who.clone()),
        }
        false
    }

    fn is_gone(&mut self, who: &Who, if_exists: bool, missing: &mut Vec<Who>) {
        match if_exists {
            true => self.remark(3162, format!("Authorization ID {} does not exist.", who.quoted())),
            false => missing.push(who.clone()),
        }
    }

    fn alter_users(&mut self, d: &mut Draft<'_>, u: &ast::AlterUser, me: &Who, kept: bool) -> Result<()> {
        check_options(&u.options)?;
        let mut missing = vec![];
        for spec in &u.users {
            let who = named(&spec.account, me);
            if let Some(choice) = u.default_role.as_ref().filter(|_| d.new.get(&who).is_some()) {
                self.default_roles(d, &who, choice, me)?;
                continue;
            }
            if spec.discard_old {
                return Err(Error::unsupported("DISCARD OLD PASSWORD"));
            }
            let secret = verifier(&spec.auth, &who, kept)?;
            self.rights.over(&d.new, &who)?;
            let Some(a) = d.get(&who) else {
                self.is_gone(&who, u.if_exists, &mut missing);
                continue;
            };
            if a.managed.is_some() && (secret.is_some() || about_login(&u.options)) {
                return Err(of_roll("ALTER USER", &who));
            }
            if secret.is_some() {
                (a.password_ms, a.expired) = (now_ms(), false);
            }
            set_options(a, &u.options)?;
            if secret.is_some() || about_login(&u.options) {
                d.login(&who, secret.unwrap_or(Verifier::Unchanged));
            }
        }
        failed("ALTER USER", &missing)
    }

    fn default_roles(&mut self, d: &mut Draft<'_>, who: &Who, choice: &RoleChoice, me: &Who) -> Result<()> {
        let a = d.new.get(who).ok_or_else(|| Error::new(1396, format!("Operation SET DEFAULT ROLE failed for {}", who.quoted())))?;
        self.rights.over(&d.new, who)?;
        let roles = chosen(&d.new, a, choice, me)?;
        d.get(who).expect("just seen").default_roles = roles;
        Ok(())
    }

    async fn drop_accounts(&mut self, d: &mut Draft<'_>, all: Vec<Who>, if_exists: bool, what: &str) -> Result<()> {
        let mut missing = vec![];
        let mut gone = BTreeSet::new();
        for who in all {
            if d.new.is_mandatory(&who) {
                return Err(mandatory(&who));
            }
            match d.new.get(&who) {
                None => {
                    self.is_gone(&who, if_exists, &mut missing);
                    continue;
                }
                Some(a) if a.managed.is_some() => return Err(of_roll(what, &who)),
                // DROP ROLE alone is for what nobody logs in as, whatever made it.
                Some(a) if !a.locked => self.rights.server("CREATE USER")?,
                Some(_) => {}
            }
            self.rights.over(&d.new, &who)?;
            d.new.accounts.remove(&who);
            gone.insert(who);
        }
        failed(what, &missing)?;
        let held: Vec<Who> = d.new.accounts.values().filter(|a| a.roles.iter().any(|(r, _)| gone.contains(r))).map(|a| a.who.clone()).collect();
        for who in held {
            let a = d.get(&who).expect("just listed");
            a.roles.retain(|(r, _)| !gone.contains(r));
            a.default_roles.retain(|r| !gone.contains(r));
        }
        self.definers(d, what).await
    }

    async fn rename_accounts(&mut self, d: &mut Draft<'_>, pairs: &[(ast::Account, ast::Account)], me: &Who) -> Result<()> {
        let mut wrong = vec![];
        for (from, to) in pairs {
            let (from, to) = (named(from, me), named(to, me));
            check_name(&d.new, &to)?;
            if d.new.accounts.values().any(|a| a.roles.iter().any(|(r, _)| *r == from)) || d.new.is_mandatory(&from) {
                return Err(Error::new(3532, "Renaming of a role identifier is forbidden"));
            }
            let Some(a) = d.new.get(&from).filter(|_| d.new.get(&to).is_none()).cloned() else {
                wrong.push(from);
                continue;
            };
            if a.managed.is_some() {
                return Err(of_roll("RENAME USER", &from));
            }
            self.rights.over(&d.new, &from)?;
            d.new.accounts.remove(&from);
            d.new.accounts.insert(to.clone(), Account { who: to.clone(), ..(*a).clone() }.into());
            d.login(&to, Verifier::Unchanged);
        }
        failed("RENAME USER", &wrong)?;
        self.definers(d, "RENAME USER").await
    }

    /// What runs as an account that goes doesn't run any more, and what ran as one that isn't there
    /// would run as whoever gets its name. Neither is done without a word, and only by who may.
    async fn definers(&mut self, d: &Draft<'_>, what: &str) -> Result<()> {
        let of = |k: &Known| k.accounts.keys().cloned().collect::<BTreeSet<Who>>();
        let moved: BTreeSet<Who> = of(&d.old).symmetric_difference(&of(&d.new)).cloned().collect();
        if moved.is_empty() {
            return Ok(());
        }
        let catalog = &self.engine.catalog;
        let mut found = BTreeSet::new();
        for s in catalog.schemas().await? {
            for r in catalog.relations(&s.name).await? {
                match r {
                    Relation::View(v) => _ = found.insert((Who::parse(&v.definer), "a view")),
                    Relation::Table(t) => found.extend(t.triggers.iter().map(|t| (Who::parse(&t.made.definer), "a trigger"))),
                    Relation::Made(..) => {}
                }
            }
            found.extend(catalog.routines(&s.name).await?.iter().map(|r| (Who::parse(&r.made.definer), "a stored routine")));
            found.extend(catalog.events(&s.name).await?.iter().map(|e| (Who::parse(&e.made.definer), "an event")));
        }
        for (who, of) in found.iter().filter(|(who, _)| moved.contains(who)) {
            if !self.rights.has_one_of("ALLOW_NONEXISTENT_DEFINER, SUPER") {
                return Err(Error::new(4006, format!("Operation {what} failed for {} as it is referenced as a definer account in {of}.", who.quoted())));
            }
            self.warnings.push(Level::Warning, 4005, format!("User {} is referenced as a definer account in {of}.", who.quoted()));
        }
        Ok(())
    }

    async fn grant(&mut self, d: &mut Draft<'_>, privileges: &[ast::Privilege], on: &PrivilegeLevel, to: &[Who], with_grant_option: bool) -> Result<()> {
        let mut asked = asked(privileges, on)?;
        let grants = with_grant_option && (!matches!(on, PrivilegeLevel::Global) || asked.dynamic.is_empty() || !asked.privileges.is_empty());
        if grants {
            asked.privileges |= P::GRANT;
        }
        let at = self.level(on)?;
        match (on, &at) {
            (PrivilegeLevel::Table(_), Some(n)) => {
                let relation = self.engine.catalog.relation(&n.schema, &n.name).await?;
                if relation.is_none() && !asked.privileges.has(P::CREATE) && !crate::info::is_system(&n.schema) {
                    return Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", n.schema, n.name)));
                }
                if !asked.columns.is_empty() {
                    let its: Vec<String> = match relation.as_deref() {
                        Some(Relation::Table(t)) => t.columns.iter().map(|c| c.name.clone()).collect(),
                        Some(Relation::View(v)) => self.view_columns(v).await?.into_iter().map(|o| o.name).collect(),
                        _ => vec![],
                    };
                    if let Some(c) = asked.columns.keys().find(|c| !its.iter().any(|i| same_name(i, c))) {
                        return Err(Error::new(1054, format!("Unknown column '{c}' in '{}'", n.name)));
                    }
                }
            }
            (PrivilegeLevel::Routine(kind, _), Some(n)) if !self.has_routine(*kind, n).await? => {
                return Err(Error::new(1305, format!("{} {} does not exist", routine_kind(*kind), n.name)));
            }
            _ => {}
        }
        if to.iter().any(|who| d.new.get(who).is_none()) {
            return Err(Error::new(1410, "You are not allowed to create a user with GRANT"));
        }
        if asked.privileges.has(P::SUPER) && !asked.all {
            self.warnings.push(Level::Warning, 1287, "The SUPER privilege identifier is deprecated");
        }
        for who in to {
            self.rights.over(&d.new, who)?;
            let g = &mut d.get(who).expect("just seen").grants;
            match (on, &at) {
                (PrivilegeLevel::Global, _) => {
                    // Nobody gives more than they have: a schema that is closed to them stays closed
                    // to those who hadn't got it already.
                    for (s, p) in &self.rights.grants().revoked {
                        let had = g.global - g.revoked.get(s).copied().unwrap_or_default();
                        let closed = *p & (asked.privileges - had);
                        if !closed.is_empty() {
                            *g.revoked.entry(s.clone()).or_default() |= closed;
                        }
                    }
                    g.global |= asked.privileges;
                    for name in &asked.dynamic {
                        *g.dynamic.entry(name.clone()).or_default() |= with_grant_option;
                    }
                }
                (PrivilegeLevel::Table(_), Some(n)) => {
                    if !asked.privileges.is_empty() || !asked.columns.is_empty() {
                        let t = g.tables.entry(n.schema.clone()).or_default().entry(n.name.clone()).or_default();
                        t.all |= asked.privileges;
                        for (c, p) in &asked.columns {
                            let known = t.columns.keys().find(|k| same_name(k, c)).unwrap_or(c).clone();
                            *t.columns.entry(known).or_default() |= *p;
                        }
                    }
                }
                (PrivilegeLevel::Routine(kind, _), Some(n)) => {
                    let function = *kind == RoutineKind::Function;
                    let all = g.on_routine(&n.schema, function, &n.name) | asked.privileges;
                    if !all.is_empty() {
                        g.routines.replace(RoutineGrant { schema: n.schema.clone(), function, name: n.name.to_lowercase(), privileges: all });
                    }
                }
                (_, Some(n)) => {
                    let mut rest = asked.privileges;
                    // What was taken away here is given back first.
                    if let Some(r) = g.revoked.get_mut(&n.schema) {
                        let back = *r & rest;
                        *r -= back;
                        rest -= back;
                    }
                    g.revoked.retain(|_, p| !p.is_empty());
                    if !rest.is_empty() {
                        *g.schemas.entry(n.schema.clone()).or_default() |= rest;
                    }
                }
                (_, None) => unreachable!("only the global level has no name"),
            }
        }
        Ok(())
    }

    /// The schema a level is about, and its table or routine. information_schema is nobody's to give.
    fn level(&self, on: &PrivilegeLevel) -> Result<Option<Name>> {
        let n = match on {
            PrivilegeLevel::Global => return Ok(None),
            PrivilegeLevel::CurrentDatabase => {
                let schema = self.database().ok_or_else(|| Error::new(1046, "No database selected"))?;
                Name { schema: schema.into(), name: String::new() }
            }
            PrivilegeLevel::Database(s) => Name { schema: canonical(&s.name).into(), name: String::new() },
            PrivilegeLevel::Table(n) | PrivilegeLevel::Routine(_, n) => self.full_name(n)?,
        };
        if n.schema.eq_ignore_ascii_case("information_schema") {
            return Err(self.rights.no_schema("information_schema"));
        }
        Ok(Some(n))
    }

    fn revoke(&mut self, d: &mut Draft<'_>, r: &ast::Revoke, me: &Who) -> Result<()> {
        let mut from = Vec::new();
        for who in r.from.iter().map(|a| named(a, me)) {
            match d.new.get(&who) {
                Some(_) => {
                    self.rights.over(&d.new, &who)?;
                    from.push(who);
                }
                None if r.ignore_unknown_user => self.warnings.push(Level::Warning, 3162, format!("Authorization ID {} does not exist.", who.user)),
                None => return Err(match &r.what {
                    RevokeWhat::Everything => Error::new(1269, "Can't revoke all privileges for one or more of the requested users"),
                    RevokeWhat::Roles(_) => unknown_id(&who),
                    RevokeWhat::Privileges { on, .. } => self.no_such(on, &who)?,
                    RevokeWhat::Proxy(_) => no_grant(&who),
                }),
            }
        }
        match &r.what {
            RevokeWhat::Proxy(_) => return Err(Error::unsupported("proxy users")),
            RevokeWhat::Everything => {
                for who in &from {
                    d.get(who).expect("just seen").grants = Default::default();
                }
            }
            RevokeWhat::Roles(roles) => {
                for role in roles.iter().map(|a| named(a, me)) {
                    if d.new.get(&role).is_none() {
                        if !r.if_exists {
                            return Err(unknown_id(&role));
                        }
                        self.warnings.push(Level::Warning, 3523, unknown_id(&role).message);
                        continue;
                    }
                    if d.new.is_mandatory(&role) {
                        return Err(mandatory(&role));
                    }
                    for who in &from {
                        let a = d.get(who).expect("just seen");
                        a.roles.retain(|(r, _)| *r != role);
                        a.default_roles.remove(&role);
                    }
                }
            }
            RevokeWhat::Privileges { privileges, on } => {
                let asked = asked(privileges, on)?;
                let at = self.level(on)?;
                let partial = d.new.settings.partial_revokes;
                for who in &from {
                    let g = &mut d.get(who).expect("just seen").grants;
                    if !take(g, on, at.as_ref(), &asked, partial) {
                        let e = self.no_such(on, who)?;
                        if !r.if_exists {
                            return Err(e);
                        }
                        self.warnings.push(Level::Warning, e.code, e.message);
                    }
                }
            }
        }
        Ok(())
    }

    /// A REVOKE of what wasn't granted.
    fn no_such(&self, on: &PrivilegeLevel, who: &Who) -> Result<Error> {
        let (code, more) = match on {
            PrivilegeLevel::Table(n) => (1147, format!(" on table '{}'", n.name.name)),
            PrivilegeLevel::Routine(_, n) => (1403, format!(" on routine '{}'", n.name.name)),
            _ => return Ok(no_grant(who)),
        };
        Ok(Error::new(code, no_grant(who).message + &more))
    }

    async fn has_routine(&self, kind: RoutineKind, n: &Name) -> Result<bool> {
        Ok(self.engine.catalog.routine(&Kind::from(kind).name(&n.schema, &n.name)).await?.is_some())
    }

    /// Who makes a routine may call, change and drop it (`automatic_sp_privileges`). (The routine is stored already, so KILL
    /// doesn't end this.)
    pub(crate) async fn routine_made(&mut self, function: bool, n: &Name) -> Result<()> {
        if self.rights.on_routine(function, n).has(P::OF_ROUTINE) || self.accounts.get(&self.rights.who).is_none() {
            return Ok(());
        }
        let engine = self.engine.clone();
        let mut d = engine.accounts.change(&crate::api::Killer::default()).await?;
        if let Some(a) = d.get(&self.rights.who) {
            let privileges = a.grants.on_routine(&n.schema, function, &n.name) | P::OF_ROUTINE;
            a.grants.routines.replace(RoutineGrant { schema: n.schema.clone(), function, name: n.name.to_lowercase(), privileges });
        }
        d.commit().await
    }

    /// What was granted on a routine goes with it: the next one of its name is another. (It is gone already, and nobody could do
    /// this later, so KILL doesn't end it.)
    pub(crate) async fn routine_gone(&mut self, function: bool, n: &Name) -> Result<()> {
        let engine = self.engine.clone();
        let known = engine.accounts.known().await?;
        let of: Vec<Who> = known.accounts.values().filter(|a| !a.grants.on_routine(&n.schema, function, &n.name).is_empty()).map(|a| a.who.clone()).collect();
        if of.is_empty() {
            return Ok(());
        }
        let mut d = engine.accounts.change(&crate::api::Killer::default()).await?;
        for who in of {
            if let Some(a) = d.get(&who) {
                a.grants.routines.retain(|r| r.schema != n.schema || r.function != function || !r.name.eq_ignore_ascii_case(&n.name));
            }
        }
        d.commit().await
    }

    /// `SET GLOBAL partial_revokes = …` and the others that are about accounts; `None` is DEFAULT.
    pub(crate) async fn set_account_setting(&mut self, name: &str, value: Option<&str>) -> Result<()> {
        self.may_change_accounts()?;
        let engine = self.engine.clone();
        let mut d = engine.accounts.change(&self.killer).await?;
        let on = || match value.map(str::to_ascii_uppercase).as_deref() {
            None | Some("OFF" | "0" | "FALSE") => Ok(false),
            Some("ON" | "1" | "TRUE") => Ok(true),
            Some(_) => Err(Error::new(1231, format!("Variable '{name}' can't be set to the value of '{}'", value.unwrap_or_default()))),
        };
        let known = d.old.clone();
        let s = &mut d.new.settings;
        match name.to_ascii_lowercase().as_str() {
            "partial_revokes" => {
                s.partial_revokes = on()?;
                if !s.partial_revokes && d.new.accounts.values().any(|a| !a.grants.revoked.is_empty()) {
                    return Err(Error::new(3896, "At least one partial revoke exists on a database. The system variable '@@partial_revokes' must be set to ON."));
                }
            }
            "activate_all_roles_on_login" => s.activate_all_roles_on_login = on()?,
            _ => {
                let list = value.unwrap_or_default();
                let roles = Settings::roles(list).filter(|l| l.iter().all(|r| r.user != ROLL));
                let roles = roles.ok_or_else(|| Error::new(1231, format!("Variable 'mandatory_roles' can't be set to the value of '{list}'")))?;
                roles.iter().try_for_each(|r| self.rights.over(&known, r))?;
                s.mandatory_roles = list.into();
            }
        }
        d.commit().await?;
        self.renew_rights().await
    }
}

/// Take privileges away; false, and nothing taken, when one of them wasn't granted.
fn take(g: &mut Grants, on: &PrivilegeLevel, at: Option<&Name>, asked: &Asked, partial: bool) -> bool {
    match (on, at) {
        (_, None) => {
            g.global -= asked.privileges;
            g.dynamic.retain(|d, _| !asked.dynamic.contains(d));
            g.revoked.values_mut().for_each(|p| *p -= asked.privileges);
            g.revoked.retain(|_, p| !p.is_empty());
        }
        (PrivilegeLevel::Table(_), Some(n)) => {
            let Some(tables) = g.tables.get_mut(&n.schema) else { return false };
            let Some(t) = tables.get_mut(&n.name) else { return false };
            let there = t.columns.values().fold(t.all, |a, p| a | *p);
            let of_column = |c: &str| t.columns.iter().find(|(k, _)| same_name(k, c)).map_or(P::NONE, |(_, p)| *p);
            if !asked.all && !there.has(asked.privileges) || !asked.columns.iter().all(|(c, p)| of_column(c).has(*p)) {
                return false;
            }
            t.all -= asked.privileges;
            t.columns.values_mut().for_each(|p| *p -= asked.privileges);
            for (c, p) in &asked.columns {
                t.columns.iter_mut().filter(|(k, _)| same_name(k, c)).for_each(|(_, mine)| *mine -= *p);
            }
            t.columns.retain(|_, p| !p.is_empty());
            tables.retain(|_, t| *t != TableGrant::default());
            g.tables.retain(|_, t| !t.is_empty());
        }
        (PrivilegeLevel::Routine(kind, _), Some(n)) => {
            let function = *kind == RoutineKind::Function;
            let before = g.on_routine(&n.schema, function, &n.name);
            if before.is_empty() || !asked.all && !before.has(asked.privileges) {
                return false;
            }
            let one = RoutineGrant { schema: n.schema.clone(), function, name: n.name.to_lowercase(), privileges: before - asked.privileges };
            match one.privileges.is_empty() {
                true => _ = g.routines.remove(&one),
                false => _ = g.routines.replace(one),
            }
        }
        (_, Some(n)) => {
            let own = g.schemas.get(&n.schema).copied();
            let rest = asked.privileges - own.unwrap_or_default();
            let open = g.global - g.revoked.get(&n.schema).copied().unwrap_or_default();
            // What comes from the global level is closed here, where the server is told to do so. ALL
            // is all there is of it.
            let close = match (partial, asked.all) {
                (false, _) => P::NONE,
                (true, true) => rest & open,
                (true, false) => rest,
            };
            if own.is_none() && close.is_empty() || !open.has(close) || !partial && !asked.all && !rest.is_empty() {
                return false;
            }
            if let Some(p) = g.schemas.get_mut(&n.schema) {
                *p -= asked.privileges;
            }
            g.schemas.retain(|_, p| !p.is_empty());
            if !close.is_empty() {
                *g.revoked.entry(n.schema.clone()).or_default() |= close;
            }
        }
    }
    true
}

fn grant_roles(d: &mut Draft<'_>, roles: &[Who], to: &[Who], admin: bool) -> Result<()> {
    if let Some(who) = roles.iter().chain(to).find(|w| d.new.get(w).is_none()) {
        return Err(unknown_id(who));
    }
    for who in to {
        for role in roles {
            // The role, or one that comes with it, has the account already.
            if role == who || d.new.closure([role.clone()]).iter().any(|a| a.who == *who) {
                return Err(Error::new(4027, format!("User account {who} is directly or indirectly granted to the role {role}. The GRANT would create a loop")));
            }
            let a = d.get(who).expect("just seen");
            match a.roles.iter_mut().find(|(r, _)| r == role) {
                Some((_, its)) => *its |= admin,
                None => a.roles.push((role.clone(), admin)),
            }
            a.roles.sort();
        }
    }
    Ok(())
}

pub fn routine_kind(k: RoutineKind) -> &'static str {
    if k == RoutineKind::Function { "FUNCTION" } else { "PROCEDURE" }
}
