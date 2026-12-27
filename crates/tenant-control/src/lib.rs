//! What roll sqlite's and roll mysql's control planes share (docs/databases/README.md): the catalog
//! of databases, deleting and undeleting them, branches and restores, usage, and where a database
//! is served in a cluster. What differs (tokens or users, SQL, routes) is each product's own.
//!
//! **An idle database costs a row.** Nothing here is kept for a database that isn't in use, and no
//! job looks through the databases:
//!
//! - [`Usage`] holds counters only for databases used since its last write, and its timer runs only
//!   while it holds any.
//! - [`Control::housekeeping`] asks the catalog (never object storage) for databases whose days in
//!   the trash are over, by an index; garbage is collected only after something was written.
//! - A lease is taken by the first request that needs the data and given back once it's unused.

pub mod api;
mod catalog;
mod cluster;
mod control;
mod error;
mod limits;
pub mod sql;
mod usage;

pub use catalog::{Catalog, Database, Page};
pub use cluster::{KEPT, lease_key, run_on_owner};
pub use control::{Control, Engine, Fut, InProject, OnBranch, OnPurged, PaidBy, Payer, Settings, spawn_housekeeping};
pub use error::{Error, Result};
pub use limits::{Allowance, Allowances, For, Held, Limits};
pub use usage::{Day, Totals, Usage, Used, count};

/// What tells the two products apart here.
#[derive(Clone, Copy, Debug)]
pub struct Product {
    /// `sqlite`: the lease `sqlite:db:<id>`, the tenant `sqlite/<…>`.
    pub name: &'static str,
    /// `sq-`: what its databases' ids start with. A hyphen, not the usual underscore: an id is a
    /// host name's first label, where some clients refuse an underscore.
    pub id_prefix: &'static str,
}

pub const HISTORY_DAYS: i64 = 7;
pub const MAX_HISTORY_DAYS: i64 = 30;
/// How long a deleted database can be undeleted.
pub const RECOVER_DAYS: i64 = 7;
pub const DAY_MS: i64 = 86_400_000;

/// List prices, proposed and not decided (docs/databases/README.md, "What it costs, and proposed
/// prices" has the arithmetic).
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct Pricing {
    pub proposed: bool,
    pub usd_per_gb_month: f64,
    pub usd_per_million_rows_read: f64,
    pub usd_per_million_rows_written: f64,
}

pub const PRICING: Pricing = Pricing { proposed: true, usd_per_gb_month: 0.25, usd_per_million_rows_read: 0.001, usd_per_million_rows_written: 1.0 };

/// `n` random characters that are easy to read aloud (no `l`, `o`, `0`, `1`).
pub fn random_name(n: usize) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut bytes = vec![0u8; n];
    roll_crypto::random(&mut bytes);
    bytes.iter().map(|b| ALPHABET[(b & 31) as usize] as char).collect()
}

/// A label a person gives: 1–63 letters, digits, `-` or `_`.
pub fn check_name(name: &str) -> Result<()> {
    let ok = (1..=63).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok { Ok(()) } else { Err(Error::Invalid("name: 1-63 letters, digits, '-' or '_'".into())) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_alphabet_has_32_characters_and_none_that_look_alike() {
        let s = super::random_name(4000);
        assert!(!s.contains(['l', 'o', '0', '1']));
        assert!(super::check_name(&s[..63]).is_ok() && super::check_name(&s[..64]).is_err() && super::check_name("a b").is_err());
    }
}
