//! How many databases an account may have, and how much they may store: its plan's, for roll sqlite and roll
//! mysql together (docs/databases/README.md, "What an account may have"). Past the number nothing new is made;
//! past the storage nothing grows, and what is there is read and deleted as before.
//!
//! Who pays for a database is its project's account, which can change. The catalog keeps whose it was when it
//! was made or last opened: counting asks nobody else, and one that sleeps is found by an index.

use crate::control::MAKING_MS;
use crate::{Catalog, Database, Error, Result};
use code_sql::{Conn, OptionalExtension, params};

/// One plan's, for all databases of an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Not deleted.
    pub databases: i64,
    /// Their history included: what is on their bills.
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

/// Deleted ones are there for some days more, and deleting has to help at once. So many times each limit, they and
/// the others together: who makes and deletes without end fills nothing.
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
    /// In the trash.
    pub deleted: i64,
    pub stored_bytes: i64,
    pub deleted_bytes: i64,
}

impl std::ops::Add for Held {
    type Output = Held;
    fn add(self, o: Held) -> Held {
        Held { databases: self.databases + o.databases, deleted: self.deleted + o.deleted, stored_bytes: self.stored_bytes.saturating_add(o.stored_bytes), deleted_bytes: self.deleted_bytes.saturating_add(o.deleted_bytes) }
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

/// Whose allowance is asked for.
#[derive(Clone, Copy, Debug)]
pub enum For<'a> {
    /// Whoever pays for a new database in this workspace project; without one nobody does.
    Project(Option<&'a str>),
    /// Whoever pays for this database.
    Database(&'a str),
    Account(&'a str),
}

/// How an account's allowance is found (rolld asks the workspace, billing and the other product). `None`: nobody
/// pays, and nothing limits it.
pub type Allowances = Box<dyn Fn(For<'_>) -> std::result::Result<Option<Allowance>, String> + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Adds {
    /// A new database, or a branch.
    Database,
    /// What a restore keeps of what was: it only ever is a deleted one.
    Copy,
    /// One out of the trash. What it stores is counted already.
    Undeleted,
}

impl Allowance {
    /// Whether one more may be made.
    pub(crate) fn one_more(&self, here: Held, adds: Adds) -> Result<()> {
        let Some(l) = self.limits else { return Ok(()) };
        let held = here + self.elsewhere;
        let plan = &self.plan;
        let refuse = |why: String| Err(Error::conflict("limit_reached", why));
        if adds != Adds::Copy && held.databases >= l.databases {
            return refuse(format!("the {plan} plan has {} databases, and this account has {}: delete one, or change the plan", l.databases, held.databases));
        }
        if adds == Adds::Undeleted {
            return Ok(());
        }
        if held.databases + held.deleted >= WITH_TRASH * l.databases {
            return refuse(format!("this account has {} deleted databases, which count for some days more: the {plan} plan has room for {} with them", held.deleted, WITH_TRASH * l.databases));
        }
        if held.stored_bytes.saturating_add(held.deleted_bytes) >= WITH_TRASH * l.stored_bytes {
            return refuse(format!("this account's deleted databases store {}, for some days more: the {plan} plan has room for {} with them", size(held.deleted_bytes), size(WITH_TRASH * l.stored_bytes)));
        }
        // (Going back to before what filled a database is a way out.)
        if adds != Adds::Copy && held.stored_bytes >= l.stored_bytes {
            return refuse(format!("the {plan} plan stores {}, and this account's databases store {}: delete what isn't needed, or change the plan", size(l.stored_bytes), size(held.stored_bytes)));
        }
        Ok(())
    }

    /// Whether its databases may grow.
    pub fn may_grow(&self, here: Held) -> bool {
        let held = here + self.elsewhere;
        self.limits.is_none_or(|l| held.stored_bytes < l.stored_bytes && held.stored_bytes.saturating_add(held.deleted_bytes) < WITH_TRASH * l.stored_bytes)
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
        db.add_column("databases", "growing_bytes", "BIGINT NOT NULL DEFAULT 0")?;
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

    /// Add `d`, if the account that pays for it may have one more: of several at a time none gets past the limit.
    pub(crate) fn insert_for(&self, d: &Database, a: Option<&Allowance>, adds: Adds) -> Result<()> {
        self.sql().write(|c| {
            if let Some(a) = a {
                a.one_more(held(c, &a.account)?, adds)?;
            }
            crate::catalog::insert(c, d)?;
            c.execute("UPDATE databases SET account = ?2 WHERE id = ?1", params![d.id, a.map(|a| &a.account)])?;
            Ok(())
        })
    }

    /// Take `id` out of the trash, if its account may have one more. False: it isn't there any more.
    pub(crate) fn undelete_for(&self, id: &str, a: Option<&Allowance>) -> Result<bool> {
        self.sql().write(|c| {
            if let Some(a) = a {
                a.one_more(held(c, &a.account)?, Adds::Undeleted)?;
            }
            Ok(crate::catalog::undelete(c, id)?)
        })
    }

    /// Database `id` is open, and has so many bytes more than when it was opened. What it stores is only known
    /// when it closes; until then this counts for its account's limit, and isn't on its bill.
    pub(crate) fn grows(&self, id: &str, bytes: i64) -> Result<()> {
        self.sql().execute("UPDATE databases SET growing_bytes = ?2 WHERE id = ?1 AND growing_bytes <> ?2", params![id, bytes.max(0)])?;
        Ok(())
    }

    /// The accounts that pay for these databases, each with those of them that are its.
    pub(crate) fn accounts_of(&self, ids: &[String]) -> Result<std::collections::HashMap<String, Vec<String>>> {
        let mut of = std::collections::HashMap::<String, Vec<String>>::new();
        for id in ids {
            let account: Option<Option<String>> = self.sql().query_row("SELECT account FROM databases WHERE id = ?1", [id], |r| r.get(0)).optional()?;
            if let Some(Some(account)) = account {
                of.entry(account).or_default().push(id.clone());
            }
        }
        Ok(of)
    }

    /// What `account` has of this product. What a database stores is what it was found to when it was last
    /// closed, or the garbage was last collected, and what it has grown since if it's open.
    pub fn held(&self, account: &str) -> Result<Held> {
        Ok(self.sql().read(|c| held(c, account))?)
    }
}

/// One that is being made counts as one that is there.
fn held(c: &Conn<'_>, account: &str) -> code_sql::Result<Held> {
    let sql = "SELECT CAST(COALESCE(SUM(a.live), 0) AS BIGINT), COUNT(*), CAST(COALESCE(SUM(a.bytes * a.live), 0) AS BIGINT), CAST(COALESCE(SUM(a.bytes), 0) AS BIGINT)
                 FROM (SELECT CASE WHEN d.deleted_ms IS NULL OR d.purge_ms - d.deleted_ms BETWEEN 1 AND ?2 THEN 1 ELSE 0 END AS live,
                         COALESCE((SELECT u.stored_bytes + u.kept_bytes FROM usage_days u WHERE u.id = d.id ORDER BY u.day DESC LIMIT 1), 0) + d.growing_bytes AS bytes
                       FROM databases d WHERE d.account = ?1) a";
    c.query_row(sql, params![account, MAKING_MS], |r| {
        let (databases, all): (i64, i64) = (r.get(0)?, r.get(1)?);
        let (stored_bytes, all_bytes): (i64, i64) = (r.get(2)?, r.get(3)?);
        Ok(Held { databases, deleted: all - databases, stored_bytes, deleted_bytes: all_bytes - stored_bytes })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plans_limits_say_what_is_full() {
        let free = Allowance { account: "usr_a".into(), plan: "free".into(), limits: Limits::of("free"), elsewhere: Held { databases: 60, deleted: 0, stored_bytes: 400 * MB, deleted_bytes: 0 } };
        let here = |databases, deleted, stored_bytes| Held { databases, deleted, stored_bytes, deleted_bytes: 0 };
        assert!(free.one_more(here(39, 100, 99 * MB), Adds::Database).is_ok() && free.may_grow(here(0, 0, 99 * MB)));
        for (held, adds, says) in [
            (here(40, 0, 0), Adds::Database, "has 100 databases, and this account has 100"),
            (here(39, 201, 0), Adds::Database, "201 deleted databases"),
            (here(0, 0, 112_300_000), Adds::Database, "stores 500 MB, and this account's databases store 512 MB"),
            (here(0, 240, 0), Adds::Copy, "240 deleted databases"),
        ] {
            let e = free.one_more(held, adds).unwrap_err();
            assert!(matches!(&e, Error::Conflict { code: "limit_reached", message } if message.contains(says)), "{e}");
        }
        // A restore of an account that has all its databases makes none.
        assert!(free.one_more(here(40, 0, 200 * MB), Adds::Copy).is_ok() && free.one_more(here(39, 300, 200 * MB), Adds::Undeleted).is_ok());
        assert!(!free.may_grow(here(0, 0, 100 * MB)));
        // Deleting helps at once, up to a point.
        let deleted = |deleted_bytes| Held { deleted_bytes, ..here(0, 1, 0) };
        assert!(free.may_grow(deleted(1_099 * MB)) && !free.may_grow(deleted(1_100 * MB)));
        assert!(free.one_more(deleted(1_100 * MB), Adds::Database).unwrap_err().to_string().contains("deleted databases store 1.1 GB"));
        let none = Allowance { limits: Limits::of("enterprise"), ..free };
        assert!(none.one_more(here(1 << 40, 0, i64::MAX), Adds::Database).is_ok() && none.may_grow(here(0, 0, i64::MAX)));
        assert_eq!((size(5_000 * GB), size(1_230 * MB), size(2 * MB)), ("5000 GB".into(), "1.2 GB".into(), "2 MB".into()));
    }
}
