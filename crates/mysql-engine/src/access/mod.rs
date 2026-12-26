//! Users, roles and privileges (docs/databases/mysql-users.md).
//!
//! ```text
//!   statement ─▶ Rights::allow ─▶ bind ─▶ Rights::{some_of, column, routine} ─▶ run
//!                     │                         │ of the session, or a view's definer
//!                     └── account: what each was granted, in the tenant's store
//! ```

pub mod account;
pub mod named;
pub mod password;
pub mod privilege;
pub mod rights;
mod show;
mod statements;
mod tables;
#[cfg(test)]
mod tests;

pub use tables::rows as table;

use account::Who;
use mysql_parser::ast;

/// The account a statement names. A host is lower case, and `%` when it isn't said.
pub fn named(a: &ast::Account, me: &Who) -> Who {
    match a {
        ast::Account::Current => me.clone(),
        ast::Account::Named { user, host, .. } => Who::new(user, host.as_deref().unwrap_or("%").to_lowercase()),
    }
}

/// The global variables that are the accounts' of a database, not the server's.
const SETTINGS: [&str; 3] = ["activate_all_roles_on_login", "mandatory_roles", "partial_revokes"];

pub fn is_setting(name: &str) -> bool {
    SETTINGS.iter().any(|s| s.eq_ignore_ascii_case(name))
}
