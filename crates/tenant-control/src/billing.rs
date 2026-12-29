//! What accounts used, by day, and what that costs once there are prices (docs/databases/README.md, "Bills and the
//! spend cap").
//!
//! The record is `usage_days`: a row on a day on which a database did something, or what it stores or who pays for
//! it changed. It holds until the database's next one, so one that sleeps has none, and any day can be added up
//! later, for any price.

use crate::{Catalog, Control, DAY_MS, RECOVER_DAYS, Result};
use code_sql::{OptionalExtension, params};
use std::collections::HashMap;

/// List prices, in dollars.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct Prices {
    pub usd_per_gb_month: f64,
    pub usd_per_million_rows_read: f64,
    pub usd_per_million_rows_written: f64,
}

/// **None yet**: they are the user's to decide (docs/databases/README.md, "What it costs, and proposed prices"). Without
/// them nothing is charged, no answer says what anything costs, and no spend cap holds for the databases.
pub const PRICES: Option<Prices> = None;

/// Days of databases that are gone for good are kept so long: a year's bills can be explained.
const GONE_DAYS: i64 = 400;

/// What an account's databases of one product did on a day.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountDay {
    pub account: String,
    /// On its databases' bills when the day ended.
    pub stored_bytes: i64,
    pub rows_read: i64,
    pub rows_written: i64,
    pub queries: i64,
    pub commits: i64,
    pub wakes: i64,
    /// Working time, in microseconds. No line of a bill: it has no price ([`Prices`]).
    pub work_us: i64,
}

/// A line of a bill.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Its own: it's recorded once, however often it's told.
    pub key: String,
    pub account: String,
    pub product: &'static str,
    pub description: String,
    pub quantity: f64,
    pub unit: &'static str,
    pub usd: f64,
    pub at_ms: i64,
}

/// Who pays for each database now, by id. One that isn't in it is nobody's.
pub type Payers = Box<dyn Fn() -> std::result::Result<HashMap<String, String>, String> + Send + Sync>;

/// Puts items on their accounts' bills, all or none.
pub type Charge = Box<dyn Fn(Vec<Item>) -> crate::Fut<'static, std::result::Result<(), String>> + Send + Sync>;

/// The lines for `used` on `day` (since 1970).
fn items(product: &'static str, p: &Prices, day: i64, used: Vec<AccountDay>) -> Vec<Item> {
    let date = crate::usage::date(day);
    let mut out = Vec::new();
    for u in used {
        let gb_hours = u.stored_bytes as f64 / 1e9 * 24.0;
        for (what, did, quantity, unit, usd) in [
            ("stored", "Stored", gb_hours, "GB-hour", gb_hours / (30.0 * 24.0) * p.usd_per_gb_month),
            ("read", "Rows read", u.rows_read as f64 / 1e6, "million rows", u.rows_read as f64 / 1e6 * p.usd_per_million_rows_read),
            ("written", "Rows written", u.rows_written as f64 / 1e6, "million rows", u.rows_written as f64 / 1e6 * p.usd_per_million_rows_written),
        ] {
            if quantity > 0.0 {
                let key = format!("{product}:{what}:{}:{date}", u.account);
                // (Its last moment: the month it is billed in is the day's.)
                out.push(Item { key, account: u.account.clone(), product, description: format!("{did} on {date}"), quantity, unit, usd, at_ms: (day + 1) * DAY_MS - 1 });
            }
        }
    }
    out
}

impl Catalog {
    /// What each account's databases did on `day`, and stored when it ended.
    pub fn used_on(&self, day: i64) -> Result<Vec<AccountDay>> {
        let on = |c: &str| format!("CAST(SUM(CASE WHEN u.day = ?1 THEN u.{c} ELSE 0 END) AS BIGINT)");
        let sql = format!(
            "SELECT u.account, CAST(SUM(u.stored_bytes + u.kept_bytes + u.growing_bytes) AS BIGINT), {}, {}, {}, {}, {}, {}
             FROM usage_days u JOIN (SELECT id, MAX(day) AS day FROM usage_days WHERE day <= ?1 GROUP BY id) l ON l.id = u.id AND l.day = u.day
             WHERE u.account IS NOT NULL GROUP BY u.account ORDER BY u.account",
            on("rows_read"), on("rows_written"), on("queries"), on("commits"), on("wakes"), on("work_us"),
        );
        let days = self.sql().query(&sql, [day], |r| {
            Ok(AccountDay { account: r.get(0)?, stored_bytes: r.get(1)?, rows_read: r.get(2)?, rows_written: r.get(3)?, queries: r.get(4)?, commits: r.get(5)?, wakes: r.get(6)?, work_us: r.get(7)? })
        })?;
        Ok(days.into_iter().filter(|d| *d != AccountDay { account: d.account.clone(), ..Default::default() }).collect())
    }

    /// Databases whose project went to another account since they were last opened.
    fn paid_by(&self, now: &HashMap<String, String>) -> Result<()> {
        let all = self.sql().query("SELECT id, account, deleted_ms IS NOT NULL FROM databases", params![], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, bool>(2)?)))?;
        for (id, was, deleted) in all {
            let is = now.get(&id);
            // (What a restore put into the trash never had a project: it stays whose it was.)
            if was.as_ref() != is && !(deleted && is.is_none()) {
                self.bill_to(&id, is.map(String::as_str))?;
            }
        }
        Ok(())
    }

    /// The last day whose bills are written.
    fn billed(&self) -> Result<Option<i64>> {
        Ok(self.sql().query_row("SELECT at_ms FROM jobs WHERE name = 'billed'", params![], |r| r.get::<_, i64>(0)).optional()?.map(|ms| ms.div_euclid(DAY_MS)))
    }

    fn set_billed(&self, day: i64) -> Result<()> {
        self.sql().execute("INSERT INTO jobs (name, at_ms) VALUES ('billed', ?1) ON CONFLICT (name) DO UPDATE SET at_ms = excluded.at_ms", params![day * DAY_MS])?;
        Ok(())
    }
}

impl Control {
    /// Who pays for all databases, asked once a day (rolld asks the workspace). Set once.
    pub fn payers(&self, f: Payers) {
        let _ = self.payers.set(f);
    }

    /// From here on days cost something, and `f` puts them on bills. What was used before is free. Set once.
    pub fn charges(&self, p: Prices, f: Charge) {
        let _ = self.charges.set((p, f));
    }

    /// Once for each day that ended: who pays now, and the day's bills. Asks the catalog only.
    pub async fn bill(&self) -> Result<()> {
        self.bill_until(code_sql::now_ms().div_euclid(DAY_MS) - 1).await
    }

    /// `ended`: the last day that did.
    pub(crate) async fn bill_until(&self, ended: i64) -> Result<()> {
        let billed = self.catalog.billed()?;
        if billed.is_some_and(|b| b >= ended) {
            return Ok(());
        }
        // (First the days that ended, on whose bill they were.)
        if let Some((prices, charge)) = self.charges.get() {
            for day in billed.unwrap_or(ended) + 1..=ended {
                let items = items(self.product().name, prices, day, self.catalog.used_on(day)?);
                for part in items.chunks(500) {
                    charge(part.to_vec()).await.map_err(|e| anyhow::anyhow!("a day's bills: {e}"))?;
                }
                self.catalog.set_billed(day)?;
            }
        }
        if let Some(payers) = self.payers.get() {
            let now = payers().map_err(|e| anyhow::anyhow!("who pays for databases: {e}"))?;
            self.catalog.paid_by(&now)?;
        }
        self.catalog.sql().execute("DELETE FROM usage_days WHERE day < ?1 AND id NOT IN (SELECT id FROM databases)", params![ended - GONE_DAYS])?;
        self.catalog.forget_counters((ended - RECOVER_DAYS) * DAY_MS)?;
        self.catalog.set_billed(ended)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_days_items_have_its_prices_and_a_key_of_their_own() {
        let p = Prices { usd_per_gb_month: 0.3, usd_per_million_rows_read: 0.001, usd_per_million_rows_written: 2.0 };
        let used = AccountDay { account: "usr_a".into(), stored_bytes: 10_000_000_000, rows_written: 500_000, work_us: 9_000_000, ..Default::default() };
        let i = items("sqlite", &p, 20_813, vec![used]);
        // 10 GB for a thirtieth of a month, and half a million rows. What it didn't do has no line, nor has working time.
        assert_eq!(i.iter().map(|i| (i.key.as_str(), i.description.as_str())).collect::<Vec<_>>(), [
            ("sqlite:stored:usr_a:2026-12-26", "Stored on 2026-12-26"),
            ("sqlite:written:usr_a:2026-12-26", "Rows written on 2026-12-26"),
        ]);
        assert!((i[0].usd - 0.1).abs() < 1e-9 && (i[1].usd - 1.0).abs() < 1e-9 && i[0].quantity == 240.0, "{i:?}");
        assert_eq!(i[0].at_ms.div_euclid(DAY_MS), 20_813);
    }
}
