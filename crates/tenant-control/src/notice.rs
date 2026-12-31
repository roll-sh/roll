//! The mail to whoever pays for databases that store so much with their history and the trash that nothing new is made: what can't
//! be done any more, and from when or where on nothing can be written.
//!
//! Such accounts are found where their bytes are added up anyway ([`Control::room`]). Housekeeping tells them, within an hour.

use crate::control::Fut;
use crate::limits::{For, size};
use crate::usage::date;
use crate::{Catalog, Control, DAY_MS, Result, Standing};
use code_sql::{now_ms, params};
use std::time::Duration;
use tokio::time::{Instant, timeout};

/// An account gets no more than one mail in this time, of each product. (Decided by the user on 2026-12-27.)
const AGAIN_MS: i64 = 7 * DAY_MS;

/// How long an account's mail may take. A mail service that takes a connection and never answers must not hold up purging, bills and
/// the collection of garbage, which wait for this one.
const ANSWER: Duration = Duration::from_secs(30);

/// After this no further account is told in this hour.
const IN_ALL: Duration = Duration::from_secs(300);

/// A mail that nobody confirmed for so long isn't being sent any more: its node ended, or it failed.
const SENDING_MS: i64 = 10 * 60_000;

/// After so many mails that nobody confirmed the next is sent a day later, not an hour: they may all have arrived.
const TRIES: i64 = 3;

/// Sends a mail to an account: a person, or an org's owners and admins. An error: it's not sure that anybody got it, and it's tried again.
pub type Notify = Box<dyn for<'a> Fn(&'a str, &'a Mail) -> Fut<'a, std::result::Result<(), String>> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mail {
    pub subject: String,
    pub text: String,
}

/// What `s` is told of `product`. `page`: where it can do something about it.
fn mail(product: &str, s: &Standing, page: &str) -> Mail {
    let stops = size(s.stops_at_bytes);
    let helps = if s.plan.is_some() { ", delete a database for good, or change the plan" } else { ", or delete a database for good" };
    let (subject, then) = match s.stops_from_ms {
        _ if s.all_bytes < s.stops_at_bytes => ("your databases are close to their limit", format!("At {stops} nothing can be written to them any more.")),
        Some(ms) => {
            let from = date(ms.div_euclid(DAY_MS));
            let (subject, was) = match s.plan {
                Some(_) => ("your databases store too much for the new plan", "Your plan was a larger one before"),
                None => ("your databases store more than they may", "They could store more before"),
            };
            (subject, format!("{was}. From {from} (UTC) on nothing can be written to them any more, unless they store less than {stops} by then."))
        }
        None => ("your databases can't be written any more", format!("That is more than the {stops} at which nothing can be written to them. Reading goes on, and nothing is deleted.")),
    };
    Mail {
        subject: format!("roll {product}: {subject}"),
        text: format!(
            "Your databases in roll {product} store {} with their history and the deleted ones that can still be brought back. From {} on, {} no new database or branch.\n\n\
             {then}\n\n\
             What helps at once: keep a shorter history (in a database's settings){helps}. It also ends by itself, as history gets old and deleted databases go.\n\n\
             {page}\n\n\
             You hear of this once in seven days at most, for as long as it is so.\n",
            size(s.all_bytes), size(s.max_all_bytes), s.plan.as_ref().map_or("you can make".into(), |plan| format!("the {plan} plan makes")),
        ),
    }
}

impl Catalog {
    pub(crate) fn add_notices(db: &code_sql::Db) -> Result<()> {
        db.add_column("notices", "confirmed", "INTEGER NOT NULL DEFAULT 1")?;
        db.add_column("notices", "tries", "INTEGER NOT NULL DEFAULT 0")?;
        Ok(())
    }

    /// Who is to be told: those past their bound that weren't told for [`AGAIN_MS`], and all those before them whose mail nobody
    /// confirmed. Those who waited longest come first. (Written down before the first mail: who isn't reached now is told in an hour, also if nobody uses its databases until then.)
    fn to_tell(&self) -> Result<Vec<String>> {
        if !self.crowded()?.is_empty() {
            let sql = "INSERT INTO notices (account, sent_ms, confirmed) SELECT account, 0, 0 FROM crowded WHERE 1 = 1
                       ON CONFLICT (account) DO UPDATE SET sent_ms = 0, confirmed = 0, tries = 0 WHERE notices.confirmed = 1 AND notices.sent_ms <= ?1";
            self.sql().execute(sql, params![now_ms() - AGAIN_MS])?;
        }
        Ok(self.sql().query("SELECT account FROM notices WHERE confirmed = 0 ORDER BY sent_ms, account", params![], |r| r.get(0))?)
    }

    /// Whether `account` is told by whoever asks. Then nobody else tells it for a while.
    fn tells(&self, account: &str) -> Result<bool> {
        let now = now_ms();
        let sql = "UPDATE notices SET sent_ms = ?2, tries = tries + 1 WHERE account = ?1 AND confirmed = 0 AND (sent_ms <= ?5 OR (tries < ?3 AND sent_ms <= ?4))";
        Ok(self.sql().execute(sql, params![account, now, TRIES, now - SENDING_MS, now - DAY_MS])? > 0)
    }

    fn told(&self, account: &str) -> Result<()> {
        self.sql().execute("UPDATE notices SET confirmed = 1 WHERE account = ?1", [account])?;
        Ok(())
    }

    /// There is nothing to tell `account` any more.
    fn needs_no_mail(&self, account: &str) -> Result<()> {
        self.sql().execute("DELETE FROM notices WHERE account = ?1 AND confirmed = 0", [account])?;
        Ok(())
    }
}

impl Control {
    /// Who is mailed, and `page`, the dashboard's address of this product's databases. Set once; without it nobody is told.
    pub fn notifies(&self, page: String, f: Notify) {
        let _ = self.notify.set((page, f));
    }

    /// Mail the accounts whose databases are past their bound and that weren't told lately. What comes after it in housekeeping
    /// never waits long for a mail service.
    pub(crate) async fn tell_crowded(&self) -> Result<()> {
        let Some((page, notify)) = self.notify.get() else { return Ok(()) };
        let began = Instant::now();
        for account in self.catalog.to_tell()? {
            if began.elapsed() >= IN_ALL {
                tracing::warn!(product = self.product().name, "mail goes out too slowly: the other accounts past their bound are told in an hour");
                break;
            }
            // (There may be room again since it was found.)
            let Some(s) = self.standing_of(For::Account(&account))?.filter(|s| s.all_bytes >= s.max_all_bytes) else {
                self.catalog.needs_no_mail(&account)?;
                continue;
            };
            if !self.catalog.tells(&account)? {
                continue;
            }
            match timeout(ANSWER, notify(&account, &mail(self.product().name, &s, page))).await.unwrap_or_else(|_| Err("no answer".into())) {
                Ok(()) => self.catalog.told(&account)?,
                // (It may have gone out all the same. Rather two mails than none.)
                Err(e) => tracing::warn!(account, error = e, "it isn't sure that an account was told that its databases are past their bound; trying again later"),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mail_says_what_happens_and_when() {
        const MB: i64 = 1 << 20;
        let s = |all_bytes, stops_from_ms| Standing {
            plan: Some("free".into()), databases: 1, max_databases: 100, stored_bytes: 0, max_stored_bytes: 500 * MB, all_bytes, max_all_bytes: 1500 * MB, stops_at_bytes: 3000 * MB, stops_from_ms,
        };
        let m = |s| mail("sqlite", &s, "https://roll.example/dashboard/sqlite");
        let close = m(s(1600 * MB, None));
        assert!(close.subject == "roll sqlite: your databases are close to their limit" && close.text.contains("store 1.6 GB") && close.text.contains("At 2.9 GB nothing can be written"), "{close:?}");
        assert!(close.text.contains("https://roll.example/dashboard/sqlite"));
        let smaller = m(s(4000 * MB, Some(1_798_761_600_000)));
        assert!(smaller.text.contains("From 2027-01-01 (UTC) on nothing can be written") && smaller.text.contains("unless they store less than 2.9 GB"), "{smaller:?}");
        assert!(m(s(3000 * MB, None)).text.contains("Reading goes on, and nothing is deleted"));
        assert!(close.text.contains("the free plan makes no new database") && close.text.contains("or change the plan"), "{close:?}");
        // Where there are no plans nobody hears of one.
        for s in [s(1600 * MB, None), s(3000 * MB, None), s(4000 * MB, Some(1_798_761_600_000))] {
            let m = m(Standing { plan: None, ..s });
            assert!(!format!("{m:?}").contains("plan") && m.text.contains("you can make no new database"), "{m:?}");
        }
    }
}
