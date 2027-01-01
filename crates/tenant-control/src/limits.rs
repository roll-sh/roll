//! How many databases an account may have, and how much they may store: its plan's, for each product by itself
//! (docs/databases/README.md, "What an account may have"). Past the number nothing new is made; past the storage
//! nothing grows, and what is there is read and deleted as before.
//!
//! Who pays for a database is its project's account, which can change. The catalog keeps whose it was when it
//! was made or last opened: counting asks nobody else, and one that sleeps is found by an index.

use crate::batch::{self, PART, each, json, lock, table};
use crate::control::{MAKING_MS, keeps};
use crate::{Catalog, Database, Error, Product, Result, SizeNow};
use code_sql::{Conn, OptionalExtension, now_ms, params};
use std::collections::HashMap;

/// One plan's, for all databases that an account has of a product.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Not deleted.
    pub databases: i64,
    /// Their data as it is now, so that deleting helps: neither their history nor what they share. (How soon is in docs/databases/README.md,
    /// "When there is room again".)
    pub stored_bytes: i64,
    /// So many times that with all history and the trash. Past it history gets shorter ([`crate::history`]).
    with_history: i64,
    /// Every account has the same ([`Limits::for_all`]).
    for_all: bool,
}

// (As the dashboard counts them.)
const MB: i64 = 1 << 20;
const GB: i64 = 1 << 30;
const TB: i64 = 1 << 40;

type Plans = [(&'static str, Limits); 4];

/// **Decided** by the user on 2026-12-27. A plan that isn't here has no limit (`enterprise`, whose contract says it, and
/// roll's own).
const SQLITE: Plans = [
    ("free", Limits::new(100, 500 * MB, 3)),
    ("pro", Limits::new(1_000, 50 * GB, 10)),
    ("team", Limits::new(10_000, 500 * GB, 10)),
    ("scale", Limits::new(100_000, 5 * TB, 10)),
];

/// **Decided** by the user on 2026-12-27. Fewer databases, as nobody makes one for each of their agents or users here; the
/// same storage, as it costs the same.
const MYSQL: Plans = [
    ("free", Limits::new(10, 500 * MB, 3)),
    ("pro", Limits::new(100, 50 * GB, 10)),
    ("team", Limits::new(1_000, 500 * GB, 10)),
    ("scale", Limits::new(10_000, 5 * TB, 10)),
];

/// **Proposed.** Deleted ones are there for some days more, and deleting has to help at once: so many times the number,
/// they and the others together. Who makes and deletes without end fills nothing.
const WITH_TRASH: i64 = 3;

/// **Decided** by the user on 2026-12-27: so many times [`Limits::all_bytes`]. Free: 6 times what may be stored; paid: 20 times.
const HARD: i64 = 2;

/// So long the bound of the plan before holds on when an account goes to a smaller one: an app doesn't stop from one minute to the
/// next, and there is time to make room. (**Decided** by the user on 2026-12-27.)
const GRACE_MS: i64 = 7 * crate::DAY_MS;

/// The bounds of an account ([`Limits::hard_bytes`]): its plan's, and until when those of larger plans it had hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stops(Vec<(i64, Option<i64>)>);

impl Stops {
    /// Until when an account may write that stores `all_bytes` with its history and the trash: `i64::MAX`, as long as that is so.
    /// `None`: it may not.
    pub fn passed(&self, all_bytes: i64) -> Option<i64> {
        self.0.iter().filter(|s| all_bytes < s.0).map(|s| s.1.unwrap_or(i64::MAX)).max()
    }
}

/// What an account's databases may do, by what they store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    /// So many bytes more, together; `None`: any. With none left, what is there is still read, changed in place and deleted. (It's the
    /// account's: each of its databases that are open hears the same number, and several may use it up at once until it's said again.)
    pub left: Option<u64>,
    /// So many more than they may have are there: several grew at once.
    pub over: u64,
    /// If not, no write begins. A transaction that has written already goes on to its end, as far as it may grow.
    pub writes: bool,
}

impl Room {
    /// Its databases don't grow, or nothing is written.
    pub(crate) fn is_tight(&self) -> bool {
        self.left == Some(0) || !self.writes
    }

    /// For a database that has grown by so much since it was counted: this was said of what was there then, up to a minute ago.
    pub fn after(self, grown: i64) -> Self {
        Self { left: self.left.map(|n| n.saturating_sub(grown.max(0) as u64)), ..self }
    }
}

impl Default for Room {
    fn default() -> Self {
        Self { left: None, over: 0, writes: true }
    }
}

impl Limits {
    pub const fn new(databases: i64, stored_bytes: i64, with_history: i64) -> Self {
        Self { databases, stored_bytes, with_history, for_all: false }
    }

    /// The same for every account: there are no plans to choose, and nobody is told to change theirs.
    pub fn for_all(self) -> Self {
        Self { for_all: true, ..self }
    }

    pub(crate) fn is_for_all(&self) -> bool {
        self.for_all
    }

    /// The most that all of it may be: past it nothing new is made.
    pub fn all_bytes(&self) -> i64 {
        self.with_history.saturating_mul(self.stored_bytes)
    }

    /// Past this nothing is written. (That a database doesn't grow is no bound for its history: what is updated in place
    /// makes it too.)
    pub fn hard_bytes(&self) -> i64 {
        HARD.saturating_mul(self.all_bytes())
    }

    pub fn of(product: Product, plan: &str) -> Option<Limits> {
        let plans = if product.name == "sqlite" { &SQLITE } else { &MYSQL };
        plans.iter().find(|p| p.0 == plan).map(|p| p.1)
    }
}

/// What an account has of a product.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub databases: i64,
    /// In the trash.
    pub deleted: i64,
    /// As [`Limits::stored_bytes`].
    pub stored_bytes: i64,
    /// The same of those in the trash too, and what is kept for others: what no shorter history makes less.
    pub bare_bytes: i64,
    /// All that is on its bill, with history.
    pub all_bytes: i64,
}

/// An account and its plan.
#[derive(Clone, Debug, Default)]
pub struct Allowance {
    pub account: String,
    pub plan: String,
    /// `None`: as many as it likes.
    pub limits: Option<Limits>,
    /// It reached its spend cap: nothing that costs more begins.
    pub capped: bool,
}

/// What an account has of a product and may have, for whoever looks at one of its databases.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Standing {
    /// `None`: every account has the same, and there's no other to change to.
    pub plan: Option<String>,
    pub databases: i64,
    pub max_databases: i64,
    pub stored_bytes: i64,
    pub max_stored_bytes: i64,
    /// With all history and the trash. Past `max` nothing new is made, and past `stops_at` nothing is written.
    pub all_bytes: i64,
    pub max_all_bytes: i64,
    pub stops_at_bytes: i64,
    /// It stores as much as that already, and may write until then: it had more before.
    pub stops_from_ms: Option<i64>,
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

/// How an account's allowance is found (rolld asks the workspace and billing). `None`: nobody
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
    pub(crate) fn one_more(&self, product: Product, held: Held, adds: Adds) -> Result<()> {
        if self.capped && adds == Adds::Database {
            return Err(Error::SpendCap);
        }
        let Some(l) = self.limits else { return Ok(()) };
        let (plan, product) = (&self.plan, product.name);
        let refuse = |why: String| Err(Error::conflict("limit_reached", why));
        let (has, or) = if l.for_all { ("an account has".to_string(), "") } else { (format!("the {plan} plan has"), ", or change the plan") };
        if adds != Adds::Copy && held.databases >= l.databases {
            return refuse(format!("{} {} roll {product} databases, and this account has {}: delete one{or}", if l.for_all { "an account may have".into() } else { format!("the {plan} plan has") }, l.databases, held.databases));
        }
        if adds == Adds::Undeleted {
            return Ok(());
        }
        if held.databases + held.deleted >= WITH_TRASH * l.databases {
            return refuse(format!("this account has {} deleted roll {product} databases, which count for some days more: {has} room for {} with them", held.deleted, WITH_TRASH * l.databases));
        }
        // (Going back to before what filled a database is a way out, and stores nothing by itself.)
        if adds == Adds::Copy {
            return Ok(());
        }
        if held.all_bytes >= l.all_bytes() {
            return refuse(format!("this account's roll {product} databases store {} with their history and the deleted ones, which count for some days more: {has} room for {} with those. Keep less history (a database's `history_days`) or delete a database for good: both help at once{or}", size(held.all_bytes), size(l.all_bytes())));
        }
        if held.stored_bytes >= l.stored_bytes {
            return refuse(format!("{} {} in roll {product}, and this account's databases there store {}: delete what isn't needed{or}", if l.for_all { "an account may store".into() } else { format!("the {plan} plan stores") }, size(l.stored_bytes), size(held.stored_bytes)));
        }
        Ok(())
    }

    /// What its plan has it stop at.
    pub(crate) fn stops_at(&self) -> i64 {
        self.limits.map_or(i64::MAX, |l| l.hard_bytes())
    }

    pub fn room(&self, held: Held, stops: &Stops) -> Room {
        Room {
            left: if self.capped { Some(0) } else { self.limits.map(|l| l.stored_bytes.saturating_sub(held.stored_bytes).max(0) as u64) },
            over: self.limits.map_or(0, |l| held.stored_bytes.saturating_sub(l.stored_bytes).max(0) as u64),
            writes: self.limits.is_none() || stops.passed(held.all_bytes).is_some(),
        }
    }

    /// Whether its databases store so much with their history that it's to be shorter.
    pub(crate) fn crowded(&self, held: Held) -> bool {
        self.limits.is_some_and(|l| held.all_bytes >= l.all_bytes())
    }
}

/// `500 MB`, `1.2 GB`.
pub(crate) fn size(bytes: i64) -> String {
    let (of, unit) = [(TB, "TB"), (GB, "GB")].into_iter().find(|u| bytes >= u.0).unwrap_or((MB, "MB"));
    let n = bytes as f64 / of as f64;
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
            self.sql().write(|c| {
                c.execute("UPDATE databases SET account = ?2 WHERE id = ?1", params![id, account])?;
                if crate::catalog::has_days(c, id)? {
                    crate::catalog::stores(c, id, None)?;
                }
                Ok::<_, code_sql::Error>(())
            })?;
        }
        Ok(())
    }

    /// Add `d`, if the account that pays for it may have one more: of several at a time none gets past the limit.
    pub(crate) fn insert_for(&self, d: &Database, a: Option<&Allowance>, adds: Adds) -> Result<()> {
        self.sql().write(|c| {
            if let Some(a) = a {
                a.one_more(self.product(), held(c, &a.account)?, adds)?;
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
                a.one_more(self.product(), held(c, &a.account)?, Adds::Undeleted)?;
            }
            Ok(crate::catalog::undelete(c, id)?)
        })
    }

    /// The bounds of `account`, whose plan says `now`. It's seen here when that got smaller: whoever asks first, when one of its
    /// databases is used or looked at, begins the days that the larger one still holds.
    pub(crate) fn stops(&self, account: &str, now: i64) -> Result<Stops> {
        self.stops_from(account, now, self.sql().query(ALL_STOPS, [account], stop)?)
    }

    /// The same, for whoever has read what is `known`.
    fn stops_from(&self, account: &str, now: i64, known: Vec<(i64, Option<i64>)>) -> Result<Stops> {
        let ms = now_ms();
        if known.first() == Some(&(now, None)) && known[1..].iter().all(|s| s.1.is_some_and(|until| until > ms)) {
            return Ok(Stops(known));
        }
        Ok(Stops(self.sql().write(|c| {
            c.execute("INSERT INTO stops (account, bytes) VALUES (?1, ?2) ON CONFLICT (account, bytes) DO UPDATE SET until_ms = NULL", params![account, now])?;
            c.execute("DELETE FROM stops WHERE account = ?1 AND (bytes < ?2 OR until_ms <= ?3)", params![account, now, ms])?;
            c.execute("UPDATE stops SET until_ms = ?3 WHERE account = ?1 AND bytes > ?2 AND until_ms IS NULL", params![account, now, ms + GRACE_MS])?;
            c.query(ALL_STOPS, [account], stop)
        })?))
    }

    /// What the catalog has of these databases, those of them that it has. One statement for each [`PART`] of them.
    pub(crate) fn sizes(&self, ids: &[String]) -> Result<Vec<Sizes>> {
        let mut all = Vec::with_capacity(ids.len());
        for part in ids.chunks(PART) {
            let sql = format!(
                "SELECT d.id, d.tenant, d.account, d.history_days, d.history_ms, d.size_bytes, u.day, COALESCE(u.stored_bytes, 0), COALESCE(u.growing_bytes, 0)
                 FROM databases d LEFT JOIN usage_days u ON u.id = d.id AND u.day = (SELECT MAX(l.day) FROM usage_days l WHERE l.id = d.id)
                 WHERE d.id IN ({})",
                each(self.sql().backend(), 1)
            );
            all.extend(self.sql().query(&sql, [json(part)], |r| {
                Ok(Sizes { id: r.get(0)?, tenant: r.get(1)?, account: r.get(2)?, keeps: keeps(r.get(3)?, r.get(4)?), size: r.get(5)?, day: r.get(6)?, stored: r.get(7)?, growing: r.get(8)? })
            })?);
        }
        Ok(all)
    }

    /// These databases are open. What one stores is only known exactly when it closes; until then it counts with what its manifest
    /// needs for the history it is to keep, or with its data as it is now where that is more (some of it is only in memory). So
    /// it may be less than when it last closed, and never goes back to that. (Its day has begun: it did something.)
    ///
    /// Three statements for each [`PART`] of those that changed. What was written about one since [`Catalog::sizes`] stays, and
    /// one that was given other data since is left out.
    pub(crate) fn grow(&self, open: &[(&Sizes, SizeNow)]) -> Result<()> {
        let now = table(self.sql().backend(), &["day", "was_size", "was_stored", "was_growing", "size", "stored", "growing"]);
        let mut changed: Vec<_> = open.iter().filter_map(|(was, now)| Some((was.grown(*now)?, was.tenant.as_str()))).collect();
        changed.sort_unstable();
        for part in changed.chunks(PART) {
            batch::write(self.sql(), |c| {
                let there = lock(c, &part.iter().map(|d| d.0.0).collect::<Vec<_>>(), &[])?;
                let same = |id: &str, tenant| there.binary_search_by(|t| t.0.as_str().cmp(id)).is_ok_and(|i| there[i].1 == tenant);
                let rows: Vec<_> = part.iter().filter(|d| same(d.0.0, d.1)).map(|d| d.0).collect();
                c.execute(&format!("{now} UPDATE databases SET size_bytes = n.size FROM n WHERE databases.id = n.id AND databases.size_bytes = n.was_size"), [json(&rows)])?;
                c.execute(
                    &format!("{now} UPDATE usage_days SET stored_bytes = n.stored, growing_bytes = n.growing FROM n
                              WHERE usage_days.id = n.id AND usage_days.day = n.day AND usage_days.stored_bytes = n.was_stored AND usage_days.growing_bytes = n.was_growing"),
                    [json(&rows)],
                )
            })?;
        }
        Ok(())
    }

    /// What `account` has of this product. What a database stores is what it was found to when it was last
    /// closed, or the garbage was last collected, and what it has grown since if it's open.
    pub fn held(&self, account: &str) -> Result<Held> {
        Ok(self.sql().read(|c| held(c, account))?)
    }

    /// What these accounts' databases may do: two statements for each [`PART`] of them, but for one whose plan changed.
    pub(crate) fn rooms(&self, of: &[Allowance]) -> Result<HashMap<String, Result<Room>>> {
        let mut rooms = HashMap::with_capacity(of.len());
        for part in of.chunks(PART) {
            let accounts = json(&part.iter().map(|a| a.account.as_str()).collect::<Vec<_>>());
            let which = each(self.sql().backend(), 1);
            let (held, mut stops) = self.sql().read(|c| {
                let held: HashMap<_, _> = c.query(&held_by(&format!("IN ({which})")), params![accounts, MAKING_MS], holds)?.into_iter().collect();
                let mut stops = HashMap::<String, Vec<_>>::new();
                for (account, s) in c.query(&format!("SELECT bytes, until_ms, account FROM stops WHERE account IN ({which}) ORDER BY bytes"), [&accounts], |r| Ok((r.get::<_, String>(2)?, stop(r)?)))? {
                    stops.entry(account).or_default().push(s);
                }
                Ok::<_, code_sql::Error>((held, stops))
            })?;
            for a in part {
                let (held, stops) = (held.get(&a.account).copied().unwrap_or_default(), stops.remove(&a.account).unwrap_or_default());
                let room = || {
                    if a.crowded(held) {
                        self.crowd(&a.account)?;
                    }
                    Ok(a.room(held, &self.stops_from(&a.account, a.stops_at(), stops)?))
                };
                rooms.insert(a.account.clone(), room());
            }
        }
        Ok(rooms)
    }
}

const ALL_STOPS: &str = "SELECT bytes, until_ms FROM stops WHERE account = ?1 ORDER BY bytes";

fn stop(r: &code_sql::Row) -> code_sql::Result<(i64, Option<i64>)> {
    Ok((r.get(0)?, r.get(1)?))
}

/// What the catalog has of a database that did something.
pub(crate) struct Sizes {
    pub id: String,
    pub tenant: String,
    pub account: Option<String>,
    /// What it is to keep, not what it still has: one that may not write lets go of nothing while it's open.
    pub keeps: std::time::Duration,
    size: i64,
    /// Its last.
    day: Option<i64>,
    stored: i64,
    growing: i64,
}

/// Its id and day; its size, and what it stored and had grown by; and all three as they are now.
type Grown<'a> = (&'a str, i64, i64, i64, i64, i64, i64, i64);

impl Sizes {
    /// A row for [`Catalog::grow`], if `now` says something else.
    fn grown(&self, now: SizeNow) -> Option<Grown<'_>> {
        let day = self.day?;
        let (stored, growing) = match now.own {
            // (Of its data what it shares with where it came from isn't its own.)
            Some(own) => {
                let has = own.max(now.size.min(self.stored + now.grown.max(0)));
                (self.stored.min(has), (has - self.stored).max(0))
            }
            // The manifest is being written: a minute later it's known again.
            None => (self.stored, self.growing.max(now.grown)),
        };
        ((self.size, self.stored, self.growing) != (now.size, stored, growing)).then_some((&self.id, day, self.size, self.stored, self.growing, now.size, stored, growing))
    }
}

/// One that is being made counts as one that is there. Of a database's data what it shares isn't its own, and of what is
/// its own the history isn't its data: the smaller of the two is both.
fn held(c: &Conn<'_>, account: &str) -> code_sql::Result<Held> {
    Ok(c.query(&held_by("= ?1"), params![account, MAKING_MS], holds)?.pop().map(|h| h.1).unwrap_or_default())
}

fn holds(r: &code_sql::Row) -> code_sql::Result<(String, Held)> {
    let (databases, all): (i64, i64) = (r.get(1)?, r.get(2)?);
    Ok((r.get(0)?, Held { databases, deleted: all - databases, stored_bytes: r.get(3)?, all_bytes: r.get(4)?, bare_bytes: r.get(5)? }))
}

/// Of each account that has any, `which` is that.
fn held_by(which: &str) -> String {
    format!("SELECT a.account, CAST(COALESCE(SUM(a.live), 0) AS BIGINT), COUNT(*), CAST(COALESCE(SUM(a.live * CASE WHEN a.size < a.own THEN a.size ELSE a.own END), 0) AS BIGINT), CAST(COALESCE(SUM(a.own + a.kept), 0) AS BIGINT),
                 CAST(COALESCE(SUM(a.kept + CASE WHEN a.size < a.own THEN a.size ELSE a.own END), 0) AS BIGINT)
                 FROM (SELECT d.account, CASE WHEN d.deleted_ms IS NULL OR d.purge_ms - d.deleted_ms BETWEEN 1 AND ?2 THEN 1 ELSE 0 END AS live, d.size_bytes AS size,
                         COALESCE(u.stored_bytes + u.growing_bytes, 0) AS own, COALESCE(u.kept_bytes, 0) AS kept
                       FROM databases d LEFT JOIN usage_days u ON u.id = d.id AND u.day = (SELECT MAX(l.day) FROM usage_days l WHERE l.id = d.id)
                       WHERE d.account {which}) a GROUP BY a.account")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRODUCT: Product = Product { name: "sqlite", id_prefix: "sq-" };

    #[test]
    fn a_plans_limits_say_what_is_full() {
        let of = |plan| Allowance { account: "usr_a".into(), plan: String::from(plan), limits: Limits::of(PRODUCT, plan), capped: false };
        let (free, none) = (of("free"), of("enterprise"));
        let one_more = |held, adds| free.one_more(PRODUCT, held, adds);
        let room = |a: &Allowance, held: Held| a.room(held, &Stops(vec![(a.stops_at(), None)]));
        let held = |databases, deleted, stored_bytes| Held { databases, deleted, stored_bytes, bare_bytes: stored_bytes, all_bytes: stored_bytes };
        assert!(one_more(held(99, 100, 499 * MB), Adds::Database).is_ok() && room(&free, held(0, 0, 499 * MB)) == Room { left: Some(1 << 20), over: 0, writes: true });
        for (has, adds, says) in [
            (held(100, 0, 0), Adds::Database, "has 100 roll sqlite databases, and this account has 100"),
            (held(99, 201, 0), Adds::Database, "201 deleted roll sqlite databases"),
            (held(0, 0, 512 * MB), Adds::Database, "stores 500 MB in roll sqlite, and this account's databases there store 512 MB"),
            (held(60, 240, 0), Adds::Copy, "240 deleted roll sqlite databases"),
        ] {
            let e = one_more(has, adds).unwrap_err();
            assert!(matches!(&e, Error::Conflict { code: "limit_reached", message } if message.contains(says)), "{e}");
        }
        // A restore of an account that has all its databases makes none, and one that is full may go back.
        assert!(one_more(held(100, 0, 600 * MB), Adds::Copy).is_ok() && one_more(held(99, 300, 600 * MB), Adds::Undeleted).is_ok());
        assert!([500, 2_999].iter().all(|n| room(&free, held(0, 0, n * MB)) == Room { left: Some(0), over: ((n - 500) * MB) as u64, writes: true }));
        // Deleting helps at once, up to a point: history and the trash are there for some days more, and then nothing new is
        // made. What is there grows all the same, up to twice as much: then nothing is written.
        let with = |bare_bytes, all_bytes| Held { bare_bytes, all_bytes, ..held(1, 1, 0) };
        assert!(one_more(with(0, 1_499 * MB), Adds::Database).is_ok() && room(&free, with(0, 2_999 * MB)).writes && room(&free, with(0, 3_000 * MB)) == Room { left: Some(500 << 20), over: 0, writes: false });
        assert!(one_more(with(0, 1_500 * MB), Adds::Database).unwrap_err().to_string().contains("store 1.5 GB with their history and the deleted ones"));
        assert!(one_more(with(1_500 * MB, 1_500 * MB), Adds::Copy).is_ok());
        assert!(free.crowded(with(0, 1_500 * MB)) && !free.crowded(with(0, 1_499 * MB)) && !of("pro").crowded(with(0, 499 * GB)));
        assert!(none.one_more(PRODUCT, held(1 << 40, 0, i64::MAX), Adds::Database).is_ok() && room(&none, held(0, 0, i64::MAX)) == Room::default());
        // At the spend cap nothing is made and nothing grows, whatever the plan. Going back stays a way out.
        let capped = Allowance { capped: true, ..none };
        assert!(matches!(capped.one_more(PRODUCT, held(0, 0, 0), Adds::Database), Err(Error::SpendCap)) && room(&capped, held(0, 0, 0)) == Room { left: Some(0), over: 0, writes: true });
        assert!(capped.one_more(PRODUCT, held(0, 0, 0), Adds::Copy).is_ok());
        // roll mysql has its own.
        assert_eq!(Limits::of(Product { name: "mysql", id_prefix: "my-" }, "free").unwrap().databases, 10);
        assert_eq!((size(5 * TB), size(1_230 * MB), size(2 * MB)), ("5 TB".into(), "1.2 GB".into(), "2 MB".into()));
    }

    /// More open databases than one statement is about, one that is gone, and one that closes while they're counted: what its
    /// close said stays.
    #[test]
    fn open_databases_count_as_they_are_now() {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("c.db")), "tenant_sizes").unwrap();
        let c = Catalog::open(db, PRODUCT).unwrap();
        let ids: Vec<String> = (0..PART + 100).map(|i| format!("sq-{i}")).collect();
        let row = |id: &String| Database {
            id: id.clone(), name: id.clone(), region: "local".into(), tenant: format!("sqlite/{id}"), parent_id: None, parent_at_ms: None, history_days: 7, protected: false,
            size_bytes: 0, created_ms: 1, last_used_ms: None, deleted_ms: None, purge_ms: None, history_ms: None, restoring_ms: None, restoring_failed_ms: None,
        };
        c.sql().write(|c| ids[1..].iter().try_for_each(|id| crate::catalog::insert(c, &row(id)))).unwrap();
        let did = |ids: &[String], u: crate::Used| {
            let used: std::collections::BTreeMap<_, _> = ids.iter().map(|id| (id.clone(), u.clone())).collect();
            used.into_iter().collect::<Vec<_>>().chunks(PART).for_each(|part| c.record("node", now_ms(), part).unwrap());
        };
        did(&ids, crate::Used { queries: 1, ..Default::default() });
        let then = c.sizes(&ids).unwrap();
        assert_eq!(then.len(), ids.len() - 1);
        did(&ids[1..2], crate::Used { closed: vec![crate::Closed { tenant: format!("sqlite/{}", ids[1]), size_bytes: Some(7), stored_bytes: Some(9) }], ..Default::default() });
        let n = |id: &str| id[3..].parse::<i64>().unwrap() + 1_000;
        c.grow(&then.iter().map(|s| (s, SizeNow { size: n(&s.id), grown: n(&s.id), own: None })).collect::<Vec<_>>()).unwrap();
        for s in c.sizes(&ids).unwrap() {
            assert_eq!((s.size, s.stored, s.growing), if s.id == ids[1] { (7, 9, 0) } else { (n(&s.id), 0, n(&s.id)) }, "{}", s.id);
        }
    }
}
