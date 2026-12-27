//! Accounts whose databases store much more than their data, by their history and what is in the trash
//! (docs/databases/README.md, "What an account may have"). Their history can get shorter from its old end, for all of
//! the account's databases alike, until they are below that bound.
//!
//! **What is cut is gone for good**, and it is somebody's way back. So:
//! - it is [off](Cuts::NOW) until it was reviewed;
//! - the last day always stays ([`Cuts::reach`]), whatever is stored;
//! - an account is past its bound for seven days before anything is cut ([`Cuts::grace_ms`]), and is told from the first;
//! - nothing is cut where that doesn't get the account below its bound, and never from a database in the trash.
//!
//! `history_ms` in the catalog says that a tenant's manifest may keep less than was asked for. It is written before the
//! manifest is, and cleared after the manifest keeps everything again: a run that dies in between leaves it set. Every run
//! looks at all databases that have it, whoever pays for them by now, and compares with the manifest itself.
//!
//! Accounts at their bound are found where their bytes are added up anyway ([`Control::may_grow`]), so nothing looks for them.

use crate::limits::For;
use crate::{Catalog, Control, DAY_MS, Database, Result};
use code_sql::{OptionalExtension, Row, now_ms, params};
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

/// When and how far history is cut.
#[derive(Clone, Debug)]
pub struct Cuts {
    /// How long an account is past its bound before.
    pub grace_ms: i64,
    /// How far back its databases go at most then: the first with which it fits, or as far as before if none does.
    pub reach: Vec<i64>,
}

impl Cuts {
    /// **None: it is off.** On only when rv-log has read it **and** the mail goes out: one on the first day, to the person or
    /// to the org's owners and admins, at most one an account in seven days (`roll_accounts`' `mail_user`). Until then only
    /// new databases and branches are refused at the bound.
    pub const NOW: Option<Cuts> = None;

    /// **Proposed** (2026-12-27): a week, and never less than a day.
    pub fn proposed() -> Cuts {
        Cuts { grace_ms: 7 * DAY_MS, reach: [14, 7, 5, 3, 2, 1].map(|d| d * DAY_MS).into() }
    }
}

/// So many of an account's databases are weighed, the largest, beside those whose history is shorter already: a request each.
const LOOKED_AT: usize = 500;
/// A database that changes as often as this while its history is set is left to the next run.
const TRIES: usize = 5;

/// A database, as it is read.
#[derive(Clone, Debug, PartialEq)]
struct One {
    id: String,
    account: Option<String>,
    tenant: String,
    deleted: bool,
    asked_ms: i64,
    history_ms: Option<i64>,
    /// Its own, history included, and what it keeps for others.
    own: i64,
    kept: i64,
    last_used_ms: i64,
}

const ONE: &str = "SELECT d.id, d.account, d.tenant, d.deleted_ms IS NOT NULL, d.history_days, d.history_ms,
    COALESCE(u.stored_bytes + u.growing_bytes, 0) AS own, COALESCE(u.kept_bytes, 0), COALESCE(d.last_used_ms, 0)
    FROM databases d LEFT JOIN usage_days u ON u.id = d.id AND u.day = (SELECT MAX(l.day) FROM usage_days l WHERE l.id = d.id)";

fn one(r: &Row) -> code_sql::Result<One> {
    Ok(One {
        id: r.get(0)?,
        account: r.get(1)?,
        tenant: r.get(2)?,
        deleted: r.get(3)?,
        asked_ms: r.get::<_, i64>(4)? * DAY_MS,
        history_ms: r.get(5)?,
        own: r.get(6)?,
        kept: r.get(7)?,
        last_used_ms: r.get(8)?,
    })
}

/// What an account at its bound is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Shorter {
    /// From when on its databases go back less far, and how far then.
    pub from_ms: i64,
    pub history_ms: i64,
}

/// The longest of `reach` with which `stored` is less than `bound`. `None`: none, and nothing is gained by any.
fn fits(reach: &[i64], stored: &[i64], bound: i64) -> Option<i64> {
    reach.iter().zip(stored).find(|(_, s)| **s < bound).map(|(r, _)| *r)
}

impl Catalog {
    pub(crate) fn add_history(db: &code_sql::Db) -> Result<()> {
        db.add_column("databases", "history_ms", "BIGINT")?;
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS crowded (account TEXT PRIMARY KEY);
             CREATE INDEX IF NOT EXISTS databases_shortened ON databases (history_ms) WHERE history_ms IS NOT NULL;",
        )?;
        // Since when, and how far back its databases go once its days are over.
        db.add_column("crowded", "since_ms", "BIGINT")?;
        db.add_column("crowded", "reach_ms", "BIGINT")?;
        Ok(())
    }

    /// `account`'s databases store more with their history and the trash than they may. Its days count from the first time.
    pub(crate) fn crowd(&self, account: &str) -> Result<()> {
        self.sql().execute(
            "INSERT INTO crowded (account, since_ms) VALUES (?1, ?2) ON CONFLICT (account) DO UPDATE SET since_ms = COALESCE(crowded.since_ms, excluded.since_ms)",
            params![account, now_ms()],
        )?;
        Ok(())
    }

    fn uncrowd(&self, account: &str) -> Result<()> {
        self.sql().execute("DELETE FROM crowded WHERE account = ?1", [account])?;
        Ok(())
    }

    fn crowded(&self) -> Result<Vec<String>> {
        Ok(self.sql().query("SELECT account FROM crowded ORDER BY account", params![], |r| r.get(0))?)
    }

    fn crowded_since(&self, account: &str) -> Result<Option<(i64, Option<i64>)>> {
        Ok(self.sql().query_row("SELECT COALESCE(since_ms, 0), reach_ms FROM crowded WHERE account = ?1", [account], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    fn will_reach(&self, account: &str, reach_ms: Option<i64>) -> Result<()> {
        self.sql().execute("UPDATE crowded SET reach_ms = ?2 WHERE account = ?1", params![account, reach_ms])?;
        Ok(())
    }

    fn of_account(&self, account: &str) -> Result<Vec<One>> {
        Ok(self.sql().query(&format!("{ONE} WHERE d.account = ?1 ORDER BY own DESC, d.id"), [account], one)?)
    }

    /// All whose manifest may keep less than was asked for.
    fn shortened(&self) -> Result<Vec<One>> {
        Ok(self.sql().query(&format!("{ONE} WHERE d.history_ms IS NOT NULL ORDER BY d.id"), params![], one)?)
    }

    fn one(&self, id: &str) -> Result<Option<One>> {
        Ok(self.sql().query_row(&format!("{ONE} WHERE d.id = ?1"), [id], one).optional()?)
    }

    /// False: `d` is another by now (its data by a restore, or what was asked for), and nothing was written.
    fn set_history(&self, d: &One, history_ms: Option<i64>) -> Result<bool> {
        let sql = "UPDATE databases SET history_ms = ?4 WHERE id = ?1 AND tenant = ?2 AND history_days = ?3";
        Ok(self.sql().execute(sql, params![d.id, d.tenant, d.asked_ms / DAY_MS, history_ms])? > 0)
    }
}

impl Control {
    /// When and how far history is cut, for tests: it's [off](Cuts::NOW).
    #[doc(hidden)]
    pub fn cut_history(&self, cuts: Option<Cuts>) {
        *self.cuts.lock() = cuts;
    }

    /// What is to happen to the history of `d`, if its account stays past its bound.
    pub fn shorter_soon(&self, d: &Database) -> Result<Option<Shorter>> {
        let Some(cuts) = self.cuts.lock().clone() else { return Ok(None) };
        let Some(One { account: Some(account), deleted: false, asked_ms, history_ms: None, .. }) = self.catalog.one(&d.id)? else { return Ok(None) };
        Ok(match self.catalog.crowded_since(&account)? {
            Some((since, Some(history_ms))) if history_ms < asked_ms => Some(Shorter { from_ms: since.saturating_add(cuts.grace_ms), history_ms }),
            _ => None,
        })
    }

    /// One run over the accounts at their bound, and those that have databases whose history was shortened. The space is free after the next
    /// collection of garbage, which is asked for.
    pub(crate) async fn shorten(&self) -> Result<()> {
        let mut of = BTreeMap::<Option<String>, Vec<One>>::new();
        for account in self.catalog.crowded()? {
            of.entry(Some(account)).or_default();
        }
        for d in self.catalog.shortened()? {
            of.entry(d.account.clone()).or_default().push(d);
        }
        for (account, shortened) in of {
            if let Err(e) = self.shorten_of(account.as_deref(), shortened).await {
                tracing::warn!(account, error = %e, "the history of an account's databases couldn't be set; trying again in an hour");
            }
        }
        Ok(())
    }

    /// `shortened`: those of `account` whose history may be shorter than was asked for.
    async fn shorten_of(&self, account: Option<&str>, shortened: Vec<One>) -> Result<()> {
        let cuts = self.cuts.lock().clone();
        let bound = match (account, &cuts) {
            (Some(a), Some(_)) => self.allowance(For::Account(a))?.and_then(|a| a.limits).map(|l| l.all_bytes()),
            _ => None,
        };
        // How far its databases go from now on, at most. `None`: as far as was asked for.
        let (mut to, mut fits_as_asked) = (None, true);
        let mut looked = shortened;
        if let (Some(account), Some(bound), Some(cuts)) = (account, bound, &cuts) {
            let all = self.catalog.of_account(account)?;
            let had: HashSet<String> = looked.iter().map(|d| d.id.clone()).collect();
            looked.extend(all.iter().filter(|d| !d.deleted && d.own > 0 && !had.contains(&d.id)).take(LOOKED_AT).cloned());
            let weighed: HashSet<&str> = looked.iter().filter(|d| !d.deleted).map(|d| d.id.as_str()).collect();
            // What it stores, by what was asked for and then by each reach. The trash and all that isn't looked at is as it is.
            let rest: i64 = all.iter().map(|d| d.kept.saturating_add(if weighed.contains(d.id.as_str()) { 0 } else { d.own })).fold(0, i64::saturating_add);
            let mut stored = vec![rest; cuts.reach.len() + 1];
            for d in looked.iter().filter(|d| !d.deleted) {
                let keeps: Vec<Duration> = std::iter::once(d.asked_ms).chain(cuts.reach.iter().map(|r| *r.min(&d.asked_ms))).map(ms).collect();
                match self.log.weigh(&d.tenant, &keeps).await {
                    Ok((_, w)) => stored.iter_mut().zip(w).for_each(|(s, w)| *s = s.saturating_add(crate::count(w))),
                    // It's being purged.
                    Err(tenant_log::Error::NotFound(_)) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            fits_as_asked = stored[0] < bound;
            if !fits_as_asked {
                self.catalog.crowd(account)?;
                let reach = fits(&cuts.reach, &stored[1..], bound);
                self.catalog.will_reach(account, reach)?;
                let since = self.catalog.crowded_since(account)?.map_or(i64::MAX, |c| c.0);
                to = reach.filter(|_| since.saturating_add(cuts.grace_ms) <= now_ms());
            }
        }
        let (mut changed, mut cut) = (0, false);
        for d in &looked {
            let c = self.reach_back(d, to.filter(|_| !d.deleted)).await?;
            if c == Changed::Longer {
                // (It isn't among the shortened any more, and what the catalog has is from before.)
                self.weigh_asleep(d).await?;
            }
            changed += usize::from(c != Changed::Nothing);
            cut |= c == Changed::Shorter;
        }
        if changed > 0 {
            tracing::info!(account, reach_ms = to, databases = changed, "how far back an account's databases go is another");
        }
        if cut {
            self.catalog.collect_soon()?;
        }
        // (Only when a run found nothing to do: what it changed the next one sees again.)
        if fits_as_asked
            && changed == 0
            && let Some(account) = account
        {
            self.catalog.uncrowd(account)?;
        }
        Ok(())
    }

    /// Database `d` goes `to` back from now on at most, by what is asked for now and by the manifest it has now.
    async fn reach_back(&self, d: &One, to: Option<i64>) -> Result<Changed> {
        let mut done = Changed::Nothing;
        for _ in 0..TRIES {
            let Some(d) = self.catalog.one(&d.id)? else { return Ok(done) };
            let to = to.filter(|to| *to < d.asked_ms && !d.deleted);
            if to.is_none() && d.history_ms.is_none() {
                return Ok(done);
            }
            let want = to.unwrap_or(d.asked_ms);
            let has = match self.log.weigh(&d.tenant, &[]).await {
                Ok((has, _)) => has.as_millis() as i64,
                Err(tenant_log::Error::NotFound(_)) => return Ok(done),
                Err(e) => return Err(e.into()),
            };
            // (Before the manifest: see above.)
            if to.is_some() && d.history_ms != to && !self.catalog.set_history(&d, to)? {
                continue;
            }
            if has != want {
                self.log.set_retention(&d.tenant, ms(want)).await?;
                done = if want < has { Changed::Shorter } else { Changed::Longer };
            }
            // Somebody may have asked for another, or restored it, while that was written.
            let now = self.catalog.one(&d.id)?;
            if now.as_ref().is_none_or(|n| (&n.tenant, n.asked_ms, n.deleted) != (&d.tenant, d.asked_ms, d.deleted)) {
                continue;
            }
            if to.is_some() || self.catalog.set_history(&d, None)? {
                return Ok(done);
            }
        }
        Err(crate::Error::Busy(format!("{} changes all the time", d.id)))
    }

    /// After a collection of garbage: what the databases store whose history was shortened.
    pub(crate) async fn weigh_shortened(&self) -> Result<()> {
        for d in self.catalog.shortened()? {
            self.weigh_asleep(&d).await?;
        }
        Ok(())
    }

    /// Tell the catalog what `d` stores now. One that sleeps says it by itself only when it's next used; one in use, on whichever
    /// node, says it when it closes.
    async fn weigh_asleep(&self, d: &One) -> Result<()> {
        if d.last_used_ms < now_ms() - 3_600_000
            && let Ok((own, _)) = self.log.stored_bytes(&d.tenant).await
        {
            self.catalog.weighed(&d.id, crate::count(own))?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Changed {
    Nothing,
    Shorter,
    Longer,
}

fn ms(ms: i64) -> Duration {
    Duration::from_millis(ms.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_as_long_as_there_is_room_and_whole_where_none_helps() {
        let c = Cuts::proposed();
        assert!(c.reach.iter().min() == Some(&DAY_MS) && c.grace_ms == 7 * DAY_MS && Cuts::NOW.is_none());
        // By 14 days, 7, 5, 3, 2 and one.
        let stored = [900, 700, 500, 300, 200, 100];
        assert_eq!(fits(&c.reach, &stored, 900), Some(7 * DAY_MS));
        assert_eq!(fits(&c.reach, &stored, 301), Some(3 * DAY_MS));
        assert_eq!(fits(&c.reach, &stored, 100), None);
    }
}
