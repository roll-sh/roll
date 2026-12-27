//! The mail to whoever pays for databases that store so much with their history and the trash that nothing new is made: what can't
//! be done any more, and from when or where on nothing can be written.
//!
//! Such accounts are found where their bytes are added up anyway ([`Control::room`]). Housekeeping tells them, within an hour.

use crate::control::Fut;
use crate::limits::{For, size};
use crate::usage::date;
use crate::{Catalog, Control, DAY_MS, Result, Standing};
use code_sql::{now_ms, params};

/// An account gets no more than one mail in this time, of each product. (Decided by the user on 2026-12-27.)
const AGAIN_MS: i64 = 7 * DAY_MS;

/// Sends a mail to an account: a person, or an org's owners and admins. An error: nobody got it, and it's tried again.
pub type Notify = Box<dyn for<'a> Fn(&'a str, &'a Mail) -> Fut<'a, std::result::Result<(), String>> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mail {
    pub subject: String,
    pub text: String,
}

/// What `s` is told of `product`. `page`: where it can do something about it.
fn mail(product: &str, s: &Standing, page: &str) -> Mail {
    let stops = size(s.stops_at_bytes);
    let (subject, then) = match s.stops_from_ms {
        _ if s.all_bytes < s.stops_at_bytes => ("your databases are close to their limit", format!("At {stops} nothing can be written to them any more.")),
        Some(ms) => {
            let from = date(ms.div_euclid(DAY_MS));
            ("your databases store too much for the new plan", format!("Your plan was a larger one before. From {from} (UTC) on nothing can be written to them any more, unless they store less than {stops} by then."))
        }
        None => ("your databases can't be written any more", format!("That is more than the {stops} at which nothing can be written to them. Reading goes on, and nothing is deleted.")),
    };
    Mail {
        subject: format!("roll {product}: {subject}"),
        text: format!(
            "Your databases in roll {product} store {} with their history and the deleted ones that can still be brought back. From {} on, the {} plan makes no new database or branch.\n\n\
             {then}\n\n\
             What helps at once: keep a shorter history (in a database's settings), delete a database for good, or change the plan. It also ends by itself, as history gets old and deleted databases go.\n\n\
             {page}\n\n\
             You hear of this once in seven days at most, for as long as it is so.\n",
            size(s.all_bytes), size(s.max_all_bytes), s.plan,
        ),
    }
}

impl Catalog {
    /// Whether `account` is to be told now. Then it counts as told: another node, or the next hour, tells it no second time.
    fn tells(&self, account: &str) -> Result<bool> {
        let now = now_ms();
        let sql = "INSERT INTO notices (account, sent_ms) VALUES (?1, ?2) ON CONFLICT (account) DO UPDATE SET sent_ms = excluded.sent_ms WHERE notices.sent_ms <= ?3";
        Ok(self.sql().execute(sql, params![account, now, now - AGAIN_MS])? > 0)
    }

    fn untold(&self, account: &str) -> Result<()> {
        self.sql().execute("DELETE FROM notices WHERE account = ?1", [account])?;
        Ok(())
    }
}

impl Control {
    /// Who is mailed, and `page`, the dashboard's address of this product's databases. Set once; without it nobody is told.
    pub fn notifies(&self, page: String, f: Notify) {
        let _ = self.notify.set((page, f));
    }

    /// Mail the accounts whose databases are past their bound and that weren't told lately.
    pub(crate) async fn tell_crowded(&self) -> Result<()> {
        let Some((page, notify)) = self.notify.get() else { return Ok(()) };
        for account in self.catalog.crowded()? {
            // (There may be room again since it was found.)
            let Some(s) = self.standing_of(For::Account(&account))?.filter(|s| s.all_bytes >= s.max_all_bytes) else { continue };
            if !self.catalog.tells(&account)? {
                continue;
            }
            if let Err(e) = notify(&account, &mail(self.product().name, &s, page)).await {
                tracing::warn!(account, error = e, "an account couldn't be told that its databases are past their bound; trying again in an hour");
                self.catalog.untold(&account)?;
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
            plan: "free".into(), databases: 1, max_databases: 100, stored_bytes: 0, max_stored_bytes: 500 * MB, all_bytes, max_all_bytes: 1500 * MB, stops_at_bytes: 3000 * MB, stops_from_ms,
        };
        let m = |s| mail("sqlite", &s, "https://roll.example/dashboard/sqlite");
        let close = m(s(1600 * MB, None));
        assert!(close.subject == "roll sqlite: your databases are close to their limit" && close.text.contains("store 1.6 GB") && close.text.contains("At 2.9 GB nothing can be written"), "{close:?}");
        assert!(close.text.contains("https://roll.example/dashboard/sqlite"));
        let smaller = m(s(4000 * MB, Some(1_798_761_600_000)));
        assert!(smaller.text.contains("From 2027-01-01 (UTC) on nothing can be written") && smaller.text.contains("unless they store less than 2.9 GB"), "{smaller:?}");
        assert!(m(s(3000 * MB, None)).text.contains("Reading goes on, and nothing is deleted"));
    }
}
