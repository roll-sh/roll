//! Accounts whose databases store much more than their data, by their history and what is in the trash
//! (docs/databases/README.md, "What an account may have"). Nothing is refused for it: their history gets shorter from its
//! old end, for all of the account's databases alike, until they are below that bound, and longer again once there is room.
//!
//! They are found where an account's bytes are added up anyway ([`Control::may_grow`]), so nothing looks for them.

use crate::limits::For;
use crate::{Catalog, Control, DAY_MS, Result};
use code_sql::params;
use std::time::Duration;

/// **Off.** What is cut is gone for good, so it isn't switched on before a review has read it again. Until then nobody's
/// history gets shorter by this: at the bound only new databases and branches are refused.
pub(crate) const CUTS: bool = false;

/// How far back an account's databases go at most, one after the other until it fits. (At first what was asked for.)
const HOUR_MS: i64 = 3_600_000;
const REACH: [i64; 10] = [14 * DAY_MS, 7 * DAY_MS, 5 * DAY_MS, 3 * DAY_MS, 2 * DAY_MS, DAY_MS, 12 * HOUR_MS, 4 * HOUR_MS, HOUR_MS, 0];
/// So many of an account's databases are looked at, the largest: a request each.
const LOOKED_AT: usize = 500;

/// A database of such an account.
#[derive(Clone, Debug)]
struct One {
    id: String,
    tenant: String,
    asked_ms: i64,
    /// As it is now, if that's less.
    history_ms: Option<i64>,
    /// Its own, history included, and what it keeps for others.
    own: i64,
    kept: i64,
    last_used_ms: i64,
}

/// The longest reach with which `stored` (by reach, as [`REACH`], after what was asked for) is less than `bound`; the
/// shortest if none is. `None`: what was asked for.
fn reach(stored: &[i64; REACH.len() + 1], bound: i64) -> Option<i64> {
    match stored.iter().position(|s| *s < bound) {
        Some(0) => None,
        Some(i) => Some(REACH[i - 1]),
        None => Some(0),
    }
}

impl Catalog {
    pub(crate) fn add_history(db: &code_sql::Db) -> Result<()> {
        db.add_column("databases", "history_ms", "BIGINT")?;
        db.ensure_schema("CREATE TABLE IF NOT EXISTS crowded (account TEXT PRIMARY KEY);")?;
        Ok(())
    }

    /// `account`'s databases store more with their history and the trash than they may.
    pub(crate) fn crowd(&self, account: &str) -> Result<()> {
        self.sql().execute("INSERT INTO crowded (account) VALUES (?1) ON CONFLICT (account) DO NOTHING", [account])?;
        Ok(())
    }

    fn crowded(&self) -> Result<Vec<String>> {
        Ok(self.sql().query("SELECT account FROM crowded ORDER BY account", params![], |r| r.get(0))?)
    }

    fn of_account(&self, account: &str) -> Result<Vec<One>> {
        Ok(self.sql().query(
            "SELECT d.id, d.tenant, d.history_days, d.history_ms, COALESCE(u.stored_bytes + u.growing_bytes, 0), COALESCE(u.kept_bytes, 0), COALESCE(d.last_used_ms, 0)
             FROM databases d LEFT JOIN usage_days u ON u.id = d.id AND u.day = (SELECT MAX(l.day) FROM usage_days l WHERE l.id = d.id)
             WHERE d.account = ?1 ORDER BY 5 DESC, d.id",
            [account],
            |r| Ok(One { id: r.get(0)?, tenant: r.get(1)?, asked_ms: r.get::<_, i64>(2)? * DAY_MS, history_ms: r.get(3)?, own: r.get(4)?, kept: r.get(5)?, last_used_ms: r.get(6)? }),
        )?)
    }

    fn set_history(&self, d: &One, history_ms: Option<i64>) -> Result<()> {
        // (Not if a restore put its data elsewhere meanwhile.)
        self.sql().execute("UPDATE databases SET history_ms = ?3 WHERE id = ?1 AND tenant = ?2", params![d.id, d.tenant, history_ms])?;
        Ok(())
    }
}

impl Control {
    /// Whether history is cut at all: for tests, as it's [off](CUTS).
    #[doc(hidden)]
    pub fn cut_history(&self, yes: bool) {
        self.cuts.store(yes, std::sync::atomic::Ordering::Relaxed);
    }

    /// For each account at the bound: how far back its databases go from now on. The space is free after the next collection of
    /// garbage, which is asked for.
    pub(crate) async fn shorten(&self) -> Result<()> {
        for account in self.catalog.crowded()? {
            if let Err(e) = self.shorten_of(&account).await {
                tracing::warn!(account, error = %e, "shortening the history of an account's databases failed; trying again in an hour");
            }
        }
        Ok(())
    }

    async fn shorten_of(&self, account: &str) -> Result<()> {
        // (Switched off, history only ever gets longer again.)
        let cuts = self.cuts.load(std::sync::atomic::Ordering::Relaxed);
        let bound = self.allowance(For::Account(account))?.and_then(|a| a.limits).map(|l| l.all_bytes()).filter(|_| cuts);
        let all = self.catalog.of_account(account)?;
        // What each stores for each reach, by its manifest.
        let mut stored = [all.iter().map(|d| d.kept).sum::<i64>(); REACH.len() + 1];
        for (i, d) in all.iter().enumerate() {
            let keeps: Vec<Duration> = std::iter::once(d.asked_ms).chain(REACH.map(|r| r.min(d.asked_ms))).map(|ms| Duration::from_millis(ms as u64)).collect();
            let weighed = if i < LOOKED_AT && d.own > 0 && bound.is_some() { self.log.weigh(&d.tenant, &keeps).await } else { Ok(vec![d.own as u64; keeps.len()]) };
            match weighed {
                Ok(w) => stored.iter_mut().zip(w).for_each(|(s, w)| *s = s.saturating_add(w as i64)),
                // It's being purged.
                Err(tenant_log::Error::NotFound(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let reach = bound.and_then(|b| reach(&stored, b));
        let mut changed = 0;
        for d in all.iter().take(LOOKED_AT) {
            let to = reach.filter(|r| *r < d.asked_ms);
            if to != d.history_ms {
                self.log.set_retention(&d.tenant, Duration::from_millis(to.unwrap_or(d.asked_ms) as u64)).await?;
                self.catalog.set_history(d, to)?;
                changed += 1;
            }
        }
        if changed > 0 {
            tracing::info!(account, reach_ms = reach, databases = changed, "how far back an account's databases go is another");
            self.catalog.collect_soon()?;
        }
        if reach.is_none() {
            self.catalog.uncrowd(account)?;
        }
        Ok(())
    }

    /// After a collection of garbage: what the databases store whose history was shortened. (One that sleeps says it by itself
    /// only when it's next used.)
    pub(crate) async fn weigh_shortened(&self) -> Result<()> {
        for account in self.catalog.crowded()? {
            // (One in use, on whichever node, says it when it closes.)
            let asleep = |d: &&One| d.history_ms.is_some() && d.last_used_ms < code_sql::now_ms() - HOUR_MS;
            for d in self.catalog.of_account(&account)?.iter().filter(asleep).take(LOOKED_AT) {
                if let Ok((own, _)) = self.log.stored_bytes(&d.tenant).await {
                    self.catalog.weighed(&d.id, own as i64)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_as_long_as_there_is_room() {
        // By what was asked for, then by 14 days, 7, 5, 3, …
        let stored = [900, 900, 700, 500, 300, 200, 100, 90, 80, 70, 60];
        assert_eq!(reach(&stored, 1_000), None);
        assert_eq!(reach(&stored, 900), Some(7 * DAY_MS));
        assert_eq!(reach(&stored, 301), Some(3 * DAY_MS));
        // What is left without any history isn't history's.
        assert_eq!(reach(&stored, 60), Some(0));
    }
}
