//! SHOW GRANTS, SHOW CREATE USER, SHOW PRIVILEGES: as the server writes them.

use super::account::{Account, Grants, Known, TableGrant, Who, wildness};
use super::named;
use super::privilege::{self, Privileges as P};
use crate::api::Sink;
use crate::session::Session;
use crate::show::{quoted, string};
use crate::statement::text_column;
use mysql_parser::ast::{self, Show};
use mysql_types::{Error, Result, Value};
use std::collections::BTreeSet;

/// `ALL PRIVILEGES` for all there is at the level, `USAGE` for nothing; and whether WITH GRANT OPTION.
fn list(p: P, level: P) -> (String, &'static str) {
    let own = p - P::GRANT;
    let text = match () {
        _ if own.is_empty() => "USAGE".into(),
        _ if own == level => "ALL PRIVILEGES".into(),
        _ => own.text(),
    };
    (text, if p.has(P::GRANT) { " WITH GRANT OPTION" } else { "" })
}

/// ``SELECT, SELECT (`a`, `b`), UPDATE``
fn of_table(t: &TableGrant) -> (String, &'static str) {
    let (whole, grant) = list(t.all, P::OF_TABLE);
    if t.columns.is_empty() {
        return (whole, grant);
    }
    let mut parts = Vec::new();
    for p in P::OF_TABLE.each() {
        let name = p.text();
        if t.all.has(p) {
            parts.push(name.clone());
        }
        let columns: Vec<String> = t.columns.iter().filter(|(_, its)| its.has(p)).map(|(c, _)| quoted(c)).collect();
        if !columns.is_empty() {
            parts.push(format!("{name} ({})", columns.join(", ")));
        }
    }
    (parts.join(", "), grant)
}

fn lines(who: &Who, g: &Grants, roles: &[(Who, bool)]) -> Vec<String> {
    let mut out = Vec::new();
    let grant = if g.global.has(P::GRANT) { " WITH GRANT OPTION" } else { "" };
    let global = g.global - P::GRANT;
    // Here ALL is written out.
    out.push(format!("GRANT {} ON *.* TO {who}{grant}", if global.is_empty() { "USAGE".into() } else { global.text() }));
    for (option, with) in [(false, ""), (true, " WITH GRANT OPTION")] {
        let names: Vec<&str> = g.dynamic.iter().filter(|(_, o)| **o == option).map(|(d, _)| d.as_str()).collect();
        if !names.is_empty() {
            out.push(format!("GRANT {} ON *.* TO {who}{with}", names.join(",")));
        }
    }
    let mut schemas: Vec<_> = g.schemas.iter().map(|(s, p)| (s, *p, true)).chain(g.revoked.iter().map(|(s, p)| (s, *p, false))).collect();
    schemas.sort_by_key(|(s, _, granted)| (*granted, wildness(s)));
    for (s, p, granted) in schemas {
        let (what, grant) = list(p, P::OF_SCHEMA);
        out.push(match granted {
            true => format!("GRANT {what} ON {}.* TO {who}{grant}", quoted(s)),
            false => format!("REVOKE {what} ON {}.* FROM {who}", quoted(s)),
        });
    }
    for (s, tables) in &g.tables {
        for (t, its) in tables {
            let (what, grant) = of_table(its);
            out.push(format!("GRANT {what} ON {}.{} TO {who}{grant}", quoted(s), quoted(t)));
        }
    }
    for function in [false, true] {
        for r in g.routines.iter().filter(|r| r.function == function) {
            let kind = if function { "FUNCTION" } else { "PROCEDURE" };
            // Not ALL PRIVILEGES, which is both of them.
            let what = (r.privileges - P::GRANT).text();
            let what = if what.is_empty() { "USAGE" } else { &what };
            let grant = if r.privileges.has(P::GRANT) { " WITH GRANT OPTION" } else { "" };
            out.push(format!("GRANT {what} ON {kind} {}.{} TO {who}{grant}", quoted(&r.schema), quoted(&r.name)));
        }
    }
    for (admin, with) in [(false, ""), (true, " WITH ADMIN OPTION")] {
        let names: Vec<String> = roles.iter().filter(|(_, a)| *a == admin).map(|(r, _)| r.to_string()).collect();
        if !names.is_empty() {
            out.push(format!("GRANT {} TO {who}{with}", names.join(",")));
        }
    }
    out
}

/// Everything but the password: what checks one is as good as a list to try passwords on.
fn create_user(a: &Account) -> String {
    let roles = match a.default_roles.is_empty() {
        true => String::new(),
        false => format!(" DEFAULT ROLE {}", a.default_roles.iter().map(Who::to_string).collect::<Vec<_>>().join(",")),
    };
    let limits = if a.max_user_connections > 0 { format!(" WITH MAX_USER_CONNECTIONS {}", a.max_user_connections) } else { String::new() };
    let expire = match (a.expired, a.lifetime_days) {
        (true, _) => "".into(),
        (_, None) => " DEFAULT".into(),
        (_, Some(0)) => " NEVER".into(),
        (_, Some(n)) => format!(" INTERVAL {n} DAY"),
    };
    let attributes = a.attributes.as_ref().map_or(String::new(), |m| format!(" ATTRIBUTE {}", string(&json(m))));
    format!(
        "CREATE USER {} IDENTIFIED WITH 'caching_sha2_password'{roles} REQUIRE {}{limits} PASSWORD EXPIRE{expire} ACCOUNT {} PASSWORD HISTORY DEFAULT PASSWORD REUSE INTERVAL DEFAULT PASSWORD REQUIRE CURRENT DEFAULT{attributes}",
        a.who, if a.require_tls { "SSL" } else { "NONE" }, if a.locked { "LOCK" } else { "UNLOCK" },
    )
}

/// As MySQL writes a JSON document: a space after each colon and comma, shorter names first.
pub fn json(m: &serde_json::Map<String, serde_json::Value>) -> String {
    let text = serde_json::Value::Object(m.clone()).to_string();
    let mut out = String::new();
    match mysql_types::json::Json::parse(&text) {
        Ok(j) => j.write(&mut out),
        Err(_) => out = text,
    }
    out
}

impl Session {
    pub(crate) async fn show_accounts(&mut self, s: &Show, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let me = self.rights.who.clone();
        let (title, rows) = match s {
            Show::Privileges => {
                let columns = [("Privilege", 32), ("Context", 47), ("Comment", 76)].map(|(n, w)| text_column(n, w));
                let rows = privilege::all().into_iter().map(|r| r.map(Value::str).to_vec()).collect();
                return self.table(&columns, rows, more, sink).await;
            }
            Show::CreateUser(a) => {
                let who = named(a, &me);
                let known = self.engine.accounts.known().await?;
                let a = known.get(&who).or_else(|| (who == me).then(|| self.rights.account()));
                let a = a.ok_or_else(|| Error::new(1396, format!("Operation SHOW CREATE USER failed for {}", who.quoted())))?;
                (format!("CREATE USER for {}", who.plain()), vec![create_user(a)])
            }
            Show::Grants { user, using } => {
                let who = user.as_ref().map_or(me.clone(), |u| named(u, &me));
                (format!("Grants for {}", who.plain()), self.grants_of(&who, using, &me).await?)
            }
            _ => unreachable!("a SHOW about accounts"),
        };
        let rows = rows.iter().map(|l| vec![Value::str(l)]).collect();
        self.table(&[text_column(&title, 1024)], rows, more, sink).await
    }

    async fn grants_of(&self, who: &Who, using: &[ast::Account], me: &Who) -> Result<Vec<String>> {
        if who == me && using.is_empty() {
            return Ok(lines(who, self.rights.grants(), &self.rights.account().roles));
        }
        let known = self.engine.accounts.known().await?;
        let a = known.get(who).ok_or_else(|| Error::new(1141, format!("There is no such grant defined for user '{}' on host '{}'", who.user, who.host)))?;
        let mut all = a.grants.clone();
        for r in with_roles(&known, a, using, me)? {
            all.with(&r.grants);
        }
        Ok(lines(who, &all, &a.roles))
    }
}

/// The roles of `SHOW GRANTS … USING`.
fn with_roles(known: &Known, a: &Account, using: &[ast::Account], me: &Who) -> Result<Vec<std::sync::Arc<Account>>> {
    let may: BTreeSet<Who> = known.roles_of(a);
    let roles = using.iter().map(|r| named(r, me)).map(|r| match may.contains(&r) {
        true => Ok(r),
        false => Err(Error::new(3530, format!("{r} is not granted to {}", a.who))),
    }).collect::<Result<Vec<_>>>()?;
    Ok(known.closure(roles))
}
