//! How many databases an account may have, and how much they may store: its plan's, for roll sqlite and roll
//! mysql together (docs/databases/README.md, "What an account may have"). Past the number nothing new is made;
//! past the storage nothing grows, and what is there is read and deleted as before.
//!
//! Who pays for a database is its project's account, which can change. The catalog keeps whose it was when it
//! was made or last opened: counting asks nobody else, and one that sleeps is found by an index.

use crate::{Catalog, Error, Result};
use code_sql::{OptionalExtension, params};

/// One plan's, for all databases of an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Not deleted.
    pub databases: i64,
    /// Their history and those in the trash included: what is on their bills.
    pub stored_bytes: i64,
}

const MB: i64 = 1_000_000;
const GB: i64 = 1_000 * MB;

/// **Proposed**, as the prices are: the numbers are the user's to decide. A plan that isn't here has no limit
/// (`enterprise`, whose contract says it, and roll's own).
const PLANS: [(&str, Limits); 4] = [
    ("free", Limits { databases: 100, stored_bytes: 500 * MB }),
    ("pro", Limits { databases: 1_000, stored_bytes: 50 * GB }),
    ("team", Limits { databases: 10_000, stored_bytes: 500 * GB }),
    ("scale", Limits { databases: 100_000, stored_bytes: 5_000 * GB }),
];

/// Deleted ones are there for some days more. So many times the number, they and the others together: who makes
/// and deletes without end doesn't fill the catalog.
const WITH_TRASH: i64 = 3;

impl Limits {
    pub fn of(plan: &str) -> Option<Limits> {
        PLANS.iter().find(|p| p.0 == plan).map(|p| p.1)
    }
}

/// What an account has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub databases: i64,
    /// In the trash, or being made.
    pub deleted: i64,
    pub stored_bytes: i64,
}

impl std::ops::Add for Held {
    type Output = Held;
    fn add(self, o: Held) -> Held {
        Held { databases: self.databases + o.databases, deleted: self.deleted + o.deleted, stored_bytes: self.stored_bytes.saturating_add(o.stored_bytes) }
    }
}

/// An account, its plan, and what it has of the other product.
#[derive(Clone, Debug, Default)]
pub struct Allowance {
    pub account: String,
    pub plan: String,
    /// `None`: as many as it likes.
    pub limits: Option<Limits>,
    pub elsewhere: Held,
}

impl Allowance {
    /// Whether one more may be made. `counts`: it will be one of the account's databases (a restore's copy only
    /// ever is a deleted one).
    pub fn one_more(&self, here: Held, counts: bool) -> Result<()> {
        let Some(l) = self.limits else { return Ok(()) };
        let held = here + self.elsewhere;
        let plan = &self.plan;
        let refuse = |why: String| Err(Error::conflict("limit_reached", why));
        if counts && held.databases >= l.databases {
            return refuse(format!("the {plan} plan has {} databases, and this account has {}: delete one, or change the plan", l.databases, held.databases));
        }
        if held.databases + held.deleted >= WITH_TRASH * l.databases {
            return refuse(format!("this account has {} deleted databases, which count for some days more: the {plan} plan has room for {} with them", held.deleted, WITH_TRASH * l.databases));
        }
        if held.stored_bytes >= l.stored_bytes {
            return refuse(format!("the {plan} plan stores {}, and this account's databases store {}: delete what isn't needed, or change the plan", size(l.stored_bytes), size(held.stored_bytes)));
        }
        Ok(())
    }

    /// Whether its databases may grow.
    pub fn may_grow(&self, here: Held) -> bool {
        self.limits.is_none_or(|l| (here + self.elsewhere).stored_bytes < l.stored_bytes)
    }
}

/// `500 MB`, `1.2 GB`.
fn size(bytes: i64) -> String {
    let (n, unit) = if bytes >= GB { (bytes as f64 / GB as f64, "GB") } else { (bytes as f64 / MB as f64, "MB") };
    if n >= 100.0 || n.fract() == 0.0 { format!("{n:.0} {unit}") } else { format!("{n:.1} {unit}") }
}

impl Catalog {
    pub(crate) fn add_accounts(db: &code_sql::Db) -> Result<()> {
        db.add_column("databases", "account", "TEXT")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS databases_account ON databases (account);")?;
        Ok(())
    }

    /// `account` pays for database `id` (`None`: nobody does). Written only when that is news.
    pub fn bill_to(&self, id: &str, account: Option<&str>) -> Result<()> {
        let was: Option<Option<String>> = self.sql().query_row("SELECT account FROM databases WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        if was.is_some_and(|w| w.as_deref() != account) {
            self.sql().execute("UPDATE databases SET account = ?2 WHERE id = ?1", params![id, account])?;
        }
        Ok(())
    }

    /// What `account` has of this product. What a database stores is what it was found to when it was last
    /// closed, or the garbage was last collected.
    pub fn held(&self, account: &str) -> Result<Held> {
        let sql = "SELECT COALESCE(SUM(CASE WHEN d.deleted_ms IS NULL THEN 1 ELSE 0 END), 0), COALESCE(SUM(CASE WHEN d.deleted_ms IS NULL THEN 0 ELSE 1 END), 0),
                     CAST(COALESCE(SUM(COALESCE((SELECT u.stored_bytes + u.kept_bytes FROM usage_days u WHERE u.id = d.id ORDER BY u.day DESC LIMIT 1), 0)), 0) AS BIGINT)
                   FROM databases d WHERE d.account = ?1";
        Ok(self.sql().query_row(sql, [account], |r| Ok(Held { databases: r.get(0)?, deleted: r.get(1)?, stored_bytes: r.get(2)? }))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plans_limits_say_what_is_full() {
        let free = Allowance { account: "usr_a".into(), plan: "free".into(), limits: Limits::of("free"), elsewhere: Held { databases: 60, deleted: 0, stored_bytes: 400 * MB } };
        let here = |databases, deleted, stored_bytes| Held { databases, deleted, stored_bytes };
        assert!(free.one_more(here(39, 100, 99 * MB), true).is_ok() && free.may_grow(here(0, 0, 99 * MB)));
        for (held, counts, says) in [
            (here(40, 0, 0), true, "has 100 databases, and this account has 100"),
            (here(39, 201, 0), true, "201 deleted databases"),
            (here(0, 0, 112_300_000), true, "stores 500 MB, and this account's databases store 512 MB"),
            (here(0, 240, 0), false, "240 deleted databases"),
        ] {
            let e = free.one_more(held, counts).unwrap_err();
            assert!(matches!(&e, Error::Conflict { code: "limit_reached", message } if message.contains(says)), "{e}");
        }
        // A restore of an account that has all its databases makes none.
        assert!(free.one_more(here(40, 0, 0), false).is_ok());
        assert!(!free.may_grow(here(0, 0, 100 * MB)));
        let none = Allowance { limits: Limits::of("enterprise"), ..free };
        assert!(none.one_more(here(1 << 40, 0, i64::MAX), true).is_ok() && none.may_grow(here(0, 0, i64::MAX)));
        assert_eq!((size(5_000 * GB), size(1_230 * MB), size(2 * MB)), ("5000 GB".into(), "1.2 GB".into(), "2 MB".into()));
    }
}
