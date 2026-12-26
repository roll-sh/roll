//! What the database keeps of a statement that can give a role its password, in the audit log, the
//! traces and the slow log, the recent warnings and Cassandra's `system.prepared_statements`.
//! Reading those is reading like any other, so no password goes in.
//!
//! No password is looked for in the text, since there's always one more way to write it: a comment,
//! JSON, a value with a name, a typo. A statement that can hold one leaves its kind and the name of
//! the role or the table, taken from what the parser made of it, and what a role got in words of
//! this module's own ([`given`]); one that doesn't parse leaves nothing of itself. Every other
//! statement stays letter for letter. (Cassandra replaces what comes after the word in its audit
//! log, `org.apache.cassandra.cql3.PasswordObfuscator`; ScyllaDB keeps the text as it was sent.)

use std::borrow::Cow;

use nosql_cql::display::maybe_quote;
use nosql_cql::{
    BatchStatement, QualifiedName, RoleName, RoleOption, RoleStatement, Statement, StatementKind,
    UserStatement,
};
use nosql_types::Dialect;

use crate::statements::Prepared;

/// What's kept of a text that isn't a statement.
const UNREADABLE: &str = "(not a statement that can be read)";

/// What's kept of `text`, sent with `keyspace` for its unqualified names.
pub(crate) fn kept<'t>(d: Dialect, keyspace: Option<&str>, text: &'t str) -> Cow<'t, str> {
    match crate::session::parse(text, d) {
        Ok(stmt) => kept_of(keyspace, &stmt, text),
        Err(_) => Cow::Borrowed(UNREADABLE),
    }
}

/// [`kept`] of a prepared statement.
pub(crate) fn kept_prepared(p: &Prepared) -> Cow<'_, str> {
    kept_of(p.keyspace.as_deref(), &p.stmt, &p.text)
}

/// [`kept`] of a text that was read as `stmt`.
pub(crate) fn kept_of<'t>(
    keyspace: Option<&str>,
    stmt: &Statement<'_>,
    text: &'t str,
) -> Cow<'t, str> {
    instead(keyspace, stmt).map_or(Cow::Borrowed(text), Cow::Owned)
}

/// What is kept in place of `stmt`'s text, and of the values bound to it: `None` when it can't hold
/// a password.
pub(crate) fn instead(keyspace: Option<&str>, stmt: &Statement<'_>) -> Option<String> {
    let on_roles = |what: &str, table: &QualifiedName<'_>| {
        holds_logins(keyspace, table).then(|| format!("{what} {table}"))
    };
    match &stmt.kind {
        StatementKind::CreateRole(s) => of_role("CREATE", s),
        StatementKind::AlterRole(s) => of_role("ALTER", s),
        StatementKind::CreateUser(s) => of_user("CREATE", s),
        StatementKind::AlterUser(s) => of_user("ALTER", s),
        StatementKind::Select(s) => on_roles("SELECT FROM", &s.table),
        StatementKind::Insert(s) => on_roles("INSERT INTO", &s.table),
        StatementKind::Update(s) => on_roles("UPDATE", &s.table),
        StatementKind::Delete(s) => on_roles("DELETE FROM", &s.table),
        StatementKind::Batch(b) => b.statements.iter().find_map(|s| {
            let table = match s {
                BatchStatement::Insert(i) => &i.table,
                BatchStatement::Update(u) => &u.table,
                BatchStatement::Delete(d) => &d.table,
            };
            on_roles("BATCH on", table)
        }),
        _ => None,
    }
}

fn of_role(what: &str, s: &RoleStatement<'_>) -> Option<String> {
    let given = s.options.iter().map(|o| given(what, o)).collect();
    Some(told(what, "ROLE", &s.name, given))
}

fn of_user(what: &str, s: &UserStatement<'_>) -> Option<String> {
    let password = s.password.is_some().then(|| password(what));
    let superuser = s.superuser.map(superuser);
    let given = password.into_iter().chain(superuser).collect();
    Some(told(what, "USER", &s.name, given))
}

/// `CREATE ROLE a (password set, login = true)`: the brackets say that it isn't the statement.
fn told(what: &str, kind: &str, name: &RoleName<'_>, given: Vec<String>) -> String {
    let name = maybe_quote(&name.name());
    match given.join(", ") {
        g if g.is_empty() => format!("{what} {kind} {name}"),
        g => format!("{what} {kind} {name} ({g})"),
    }
}

/// What an option gives a role. Only what's true or false is told; of a value somebody typed, that
/// there was one.
fn given(what: &str, option: &RoleOption<'_>) -> String {
    match option {
        RoleOption::Password(_) | RoleOption::HashedPassword(_) => password(what),
        RoleOption::Superuser(yes) => superuser(*yes),
        RoleOption::Login(yes) => format!("login = {yes}"),
        RoleOption::Options(_) => "options set".into(),
        RoleOption::AccessToAllDatacenters => "all datacenters".into(),
        RoleOption::AccessToDatacenters(_) => "datacenters set".into(),
        RoleOption::AccessFromAllCidrs => "all networks".into(),
        RoleOption::AccessFromCidrs(_) => "networks set".into(),
    }
}

fn password(what: &str) -> String {
    match what {
        "ALTER" => "password changed".into(),
        _ => "password set".into(),
    }
}

fn superuser(yes: bool) -> String {
    format!("superuser = {yes}")
}

/// Whether `table` is one the logins are in, of either database: a statement meant for the other
/// one fails, and is kept all the same.
fn holds_logins(keyspace: Option<&str>, table: &QualifiedName<'_>) -> bool {
    let name = table.name.name();
    let own = table.keyspace.as_ref().map(|k| k.name());
    match own.as_deref().or(keyspace) {
        Some(ks) => {
            ks.starts_with("system_auth")
                || [Dialect::Cassandra, Dialect::Scylla]
                    .iter()
                    .any(|d| crate::auth::tables::is_auth_table(*d, ks, &name))
        }
        None => name == "roles",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: [Dialect; 2] = [Dialect::Cassandra, Dialect::Scylla];

    #[test]
    fn a_password_never_stays() {
        for d in BOTH {
            for q in [
                "CREATE ROLE a WITH PASSWORD = 'secret' AND LOGIN = true",
                "alter role a with login = true and password='secret'",
                "CREATE USER IF NOT EXISTS a WITH PASSWORD 'secret' SUPERUSER",
                "ALTER/**/USER a WITH HASHED PASSWORD 'secret'",
                "/* it's */ CREATE -- a\r ROLE 'x''y' WITH PASSWORD = $$secret$$",
                "CREATE ROLE a WITH LOGIN = true -- AND PASSWORD = 'secret'\n",
                "CREATE ROLE a /* WITH PASSWORD = 'secret' */",
                "CREATE ROLE a WITH OPTIONS = {'pw': 'secret'}",
                // It doesn't parse.
                "CREATE ROLE a WITH PASSWORD = \"secret\"",
                "CREATE ROLE a WITH PASSWORD 'secret",
                "CREATE ROLE 'a WITH PASSWORD = 'secret'",
                "'CREATE ROLE a WITH PASSWORD = 'secret''",
                "' CREATE ROLE a WITH PASSWORD = 'secret'",
                "CREAT ROLE a WITH PASSWORD = 'secret'",
                "CREATE ROLL a WITH PASSWORD = 'secret'",
                "CREATE ROLE a WITH PASWORD = 'secret'",
                "INSRT INTO system.roles (role, salted_hash) VALUES ('a', 'secret')",
                // The tables the logins are in.
                "INSERT INTO system_auth.roles (role, salted_hash) VALUES ('a', 'secret')",
                "INSERT INTO system.roles JSON '{\"role\": \"a\", \"salted_hash\": \"secret\"}'",
                "INSERT INTO system_auth.roles JSON $${\"role\": \"a\", \"salted_hash\": \"secret\"}$$",
                "UPDATE system.roles SET \"salted_hash\" = 'secret' WHERE role = 'a'",
                "SELECT role FROM system.roles WHERE salted_hash = 'secret' ALLOW FILTERING",
                "BEGIN BATCH INSERT INTO app.t (k) VALUES (1); UPDATE system.roles SET salted_hash = 'secret' WHERE role = 'a'; APPLY BATCH",
            ] {
                let left = kept(d, Some("app"), q);
                assert!(!left.contains("secret"), "{d}: {q}: {left}");
            }
            let named = "INSERT INTO roles JSON '{\"role\": \"a\", \"salted_hash\": \"secret\"}'";
            for ks in [None, Some("system"), Some("system_auth")] {
                assert_eq!(kept(d, ks, named), "INSERT INTO roles", "{d}: {ks:?}");
            }
            assert_eq!(
                kept(d, Some("app"), named),
                named,
                "{d}: a table of their own"
            );
            for (q, left) in [
                (
                    "CREATE ROLE IF NOT EXISTS Ab WITH PASSWORD = 'b' AND LOGIN = true",
                    "CREATE ROLE ab (password set, login = true)",
                ),
                (
                    "ALTER ROLE a WITH SUPERUSER = true AND LOGIN = false",
                    "ALTER ROLE a (superuser = true, login = false)",
                ),
                ("CREATE ROLE a", "CREATE ROLE a"),
                (
                    "CREATE USER a WITH PASSWORD 'b' NOSUPERUSER",
                    "CREATE USER a (password set, superuser = false)",
                ),
                (
                    "ALTER USER 'x y' WITH PASSWORD 'b'",
                    "ALTER USER \"x y\" (password changed)",
                ),
                (
                    "UPDATE system.roles SET salted_hash = 'b' WHERE role = 'a'",
                    "UPDATE system.roles",
                ),
                ("CREAT ROLE a", UNREADABLE),
            ] {
                assert_eq!(kept(d, None, q), left, "{d}: {q}");
            }
        }
    }

    #[test]
    fn everything_else_stays_as_it_was_sent() {
        for d in BOTH {
            for q in [
                "CREATE TABLE app.user (id int PRIMARY KEY, password text)",
                "CREATE TABLE app.users (id int PRIMARY KEY, salted_hash text, n int)",
                "UPDATE app.users SET salted_hash = 'x', n = 2 WHERE id = 1",
                "SELECT password FROM app.roles WHERE id = 1",
                "INSERT INTO app.notes (k, v) VALUES (1, 'create role a with password')",
                "GRANT SELECT ON KEYSPACE app TO b /* as asked */",
                "DROP ROLE a",
                "LIST ROLES",
            ] {
                assert_eq!(kept(d, Some("app"), q), q, "{d}");
            }
        }
    }
}
