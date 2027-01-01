//! roll's machines (the private fleet control plane, `ROLL_MACHINES_URL`): their list prices, the
//! usage feed priced into line items, and the account calls billing makes (quotas, suspend,
//! resume). Machines bills nothing itself: every machine has an `account`, which roll sets to the
//! org's billing account (docs/billing.md, "Accounts"), and its usage comes back per account.
//!
//! Every call has timeouts, follows no redirects and reads a bounded body. The API key is sent as
//! a bearer token and never logged, returned or put in an error (`Debug` leaves it out).

use crate::money::{NANOS_PER_USD, Nanos, Rate};
use crate::plans::Quotas;
use crate::{Feed, FeedPage, Floor, Usage, period_of, period_start_ms};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// An hour, in milliseconds: list prices are per hour, billed per millisecond of it.
pub const HOUR_MS: i64 = 3_600 * 1_000;
/// The hours in an average month (365 × 24 ÷ 12): what "a month" of an hourly price means.
pub const MONTH_HOURS: i64 = 730;
/// A VM this large (memory) pays at least [`MINIMUM_MS`] per start, unless it's reserved.
pub const MINIMUM_FROM_MB: u64 = 64 * 1024;
pub const MINIMUM_MS: i64 = 10 * 60 * 1_000;

/// A tier's list prices per hour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TierRates {
    pub vcpu: Nanos,
    pub memory_gb: Nanos,
    pub disk_gb: Nanos,
}

/// Machines' list prices (docs/billing.md, "Machines"). No discounts: reserved machines pay list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prices {
    pub shared: TierRates,
    pub vm: TierRates,
}

impl Default for Prices {
    fn default() -> Prices {
        // Hundredths of a cent.
        let n = |parts: i64| parts * NANOS_PER_USD / 10_000;
        Prices {
            shared: TierRates {
                vcpu: n(7),
                memory_gb: n(11),
                disk_gb: n(1),
            },
            vm: TierRates {
                vcpu: n(17),
                memory_gb: n(30),
                disk_gb: n(1),
            },
        }
    }
}

/// The size premium on vCPU and memory, in percent, by memory: ×1.00 up to 32 GB, ×1.05 above
/// (machines' largest VM is 64 GB).
pub fn premium_pct(memory_mb: u64) -> i64 {
    if memory_mb <= 32 * 1024 { 100 } else { 105 }
}

/// One size of machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub vm: bool,
    pub vcpus: u32,
    pub memory_mb: u64,
    pub disk_gb: u32,
}

/// The largest disk any machine may have, whatever its plan (machines' own limit).
pub const MAX_DISK_GB: u32 = 256;
/// The largest disk every machine may have, however little its memory.
pub const MIN_MAX_DISK_GB: u32 = 64;
/// GB of disk a machine may have per GB of its memory past [`MIN_MAX_DISK_GB`]: up to 4 GB of
/// memory takes 64 GB, 8 GB 128 GB, 12 GB 192 GB, and 16 GB or more reaches [`MAX_DISK_GB`].
pub const DISK_GB_PER_MEMORY_GB: u32 = 16;

/// The largest disk machines lets a machine of `memory_mb` have: [`DISK_GB_PER_MEMORY_GB`] per
/// GB of memory (a part GB counts whole), at least [`MIN_MAX_DISK_GB`] and never past
/// [`MAX_DISK_GB`]. The plan's `max_disk_gb` can hold it lower.
pub fn max_disk_gb(memory_mb: u64) -> u32 {
    let gb = u32::try_from(memory_mb.div_ceil(1024)).unwrap_or(u32::MAX);
    gb.saturating_mul(DISK_GB_PER_MEMORY_GB)
        .clamp(MIN_MAX_DISK_GB, MAX_DISK_GB)
}

impl Prices {
    /// The exact hourly price of `size` as a fraction of nano-dollars: compute and disk, or the
    /// disk alone (asleep or stopped).
    pub fn hourly(&self, size: Size, compute: bool) -> Rate {
        let r = if size.vm { self.vm } else { self.shared };
        // Scaled by 1024 (memory is in MB) and 100 (the premium is in percent).
        let disk = r.disk_gb * size.disk_gb as i64 * 1024 * 100;
        let num = if compute {
            (r.vcpu * size.vcpus as i64 * 1024 + r.memory_gb * size.memory_mb as i64)
                * premium_pct(size.memory_mb)
                + disk
        } else {
            disk
        };
        Rate {
            num,
            den: 1024 * 100,
        }
    }

    /// `hourly`, per millisecond.
    pub fn per_ms(&self, size: Size, compute: bool) -> Rate {
        let h = self.hourly(size, compute);
        Rate {
            num: h.num,
            den: h.den * HOUR_MS,
        }
    }

    /// A 730-hour month's list price, rounded once.
    pub fn month(&self, size: Size, compute: bool) -> Nanos {
        self.hourly(size, compute).amount(MONTH_HOURS)
    }

    /// An hour's list price, rounded once (what roll code's sandboxes show an hour of a size as;
    /// billing itself charges per millisecond).
    pub fn hour(&self, size: Size, compute: bool) -> Nanos {
        self.hourly(size, compute).amount(1)
    }
}

/// What's free of `amount`, the list price of a month's sleeping disk (`gb_ms`: each machine's GB
/// times its milliseconds asleep or stopped): all of it up to `free_gb` kept for the whole month
/// (`month_ms`), and the same share of it past that. Never more than `amount`.
pub fn asleep_free(amount: Nanos, gb_ms: i64, free_gb: u32, month_ms: i64) -> Nanos {
    let free = free_gb as i128 * month_ms as i128;
    if gb_ms as i128 <= free {
        return amount;
    }
    (amount as i128 * free / gb_ms as i128) as Nanos
}

/// One closed interval of machines' usage feed (`GET /v1/usage`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Interval {
    pub cursor: u64,
    pub account: String,
    pub machine: String,
    /// `shared` or `vm`.
    pub tier: String,
    pub vcpus: u32,
    pub memory_mb: u64,
    pub disk_gb: u32,
    /// `running`, `asleep` or `stopped`.
    pub state: String,
    pub reserved: bool,
    pub dedicated: bool,
    /// Raised by a create, a start or a wake only: never by a move or a restore.
    pub run: u64,
    pub started_at: String,
    pub ended_at: String,
    pub ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsagePage {
    pub intervals: Vec<Interval>,
    pub next: u64,
}

/// A refusal or failure from machines: its code and message, never anything of ours.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct MachinesError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

/// What billing asks of machines. [`Http`] is the service; tests use a fake server.
#[async_trait]
pub trait MachinesApi: Send + Sync {
    async fn set_quotas(&self, account: &str, quotas: &Quotas) -> Result<(), MachinesError>;
    async fn suspend(&self, account: &str, reason: &str) -> Result<(), MachinesError>;
    async fn resume(&self, account: &str) -> Result<(), MachinesError>;
    async fn usage(&self, after: u64, limit: u32) -> Result<UsagePage, MachinesError>;
}

/// `ROLL_MACHINES_URL` and `ROLL_MACHINES_API_KEY` (the sandbox backend's too).
#[derive(Clone)]
pub struct MachinesConfig {
    pub url: String,
    pub api_key: String,
    pub timeout: Duration,
}

impl std::fmt::Debug for MachinesConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MachinesConfig")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

impl MachinesConfig {
    /// From the environment: `None` without a key.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Option<MachinesConfig> {
        let api_key = get("ROLL_MACHINES_API_KEY").filter(|k| !k.trim().is_empty())?;
        let url = get("ROLL_MACHINES_URL")
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| "https://machines.roll.sh".into());
        Some(MachinesConfig {
            url: url.trim_end_matches('/').to_string(),
            api_key: api_key.trim().to_string(),
            timeout: Duration::from_secs(30),
        })
    }
}

/// Bodies read from machines at most: an account, or a page of 1,000 intervals.
const MAX_BODY: usize = 4 << 20;

pub struct Http {
    config: MachinesConfig,
    http: reqwest::Client,
}

impl Http {
    pub fn new(config: MachinesConfig) -> Result<Http, String> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Http { config, http })
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, MachinesError> {
        let url = format!("{}{path}", self.config.url);
        let mut req = self
            .http
            .request(method, &url)
            .bearer_auth(&self.config.api_key)
            .timeout(self.config.timeout)
            .header("accept", "application/json");
        if let Some(b) = body {
            req = req.json(b);
        }
        let unreachable = |e: reqwest::Error| MachinesError {
            status: 0,
            code: "unreachable".into(),
            message: format!("machines is unreachable: {}", e.without_url()),
        };
        let mut resp = req.send().await.map_err(unreachable)?;
        let status = resp.status();
        let mut bytes = Vec::new();
        while let Some(c) = resp.chunk().await.map_err(unreachable)? {
            if bytes.len() + c.len() > MAX_BODY {
                return Err(MachinesError {
                    status: status.as_u16(),
                    code: "too_large".into(),
                    message: format!("machines answered more than {MAX_BODY} bytes"),
                });
            }
            bytes.extend_from_slice(&c);
        }
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        let code = body["error"]["code"].as_str().unwrap_or("").to_string();
        let message: String = body["error"]["message"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(300)
            .collect();
        Err(MachinesError {
            status: status.as_u16(),
            message: format!("machines answered {status}: {code} {message}")
                .trim()
                .to_string(),
            code,
        })
    }
}

/// Account names are 1–128 of `A–Z a–z 0–9 . _ : @ -` (machines' rule); anything else isn't put
/// in a path.
pub fn check_account(account: &str) -> Result<&str, MachinesError> {
    let ok = !account.is_empty()
        && account.len() <= 128
        && account
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:@-".contains(&b));
    if ok {
        Ok(account)
    } else {
        Err(MachinesError {
            status: 400,
            code: "bad_account".into(),
            message: format!("{account:?} isn't a machines account"),
        })
    }
}

#[async_trait]
impl MachinesApi for Http {
    async fn set_quotas(&self, account: &str, quotas: &Quotas) -> Result<(), MachinesError> {
        let body = serde_json::to_value(quotas).unwrap_or_default();
        self.call(
            reqwest::Method::PUT,
            &format!("/v1/accounts/{}/quotas", check_account(account)?),
            Some(&body),
        )
        .await
        .map(|_| ())
    }

    async fn suspend(&self, account: &str, reason: &str) -> Result<(), MachinesError> {
        self.call(
            reqwest::Method::POST,
            &format!("/v1/accounts/{}/suspend", check_account(account)?),
            Some(&json!({ "reason": reason })),
        )
        .await
        .map(|_| ())
    }

    async fn resume(&self, account: &str) -> Result<(), MachinesError> {
        self.call(
            reqwest::Method::POST,
            &format!("/v1/accounts/{}/resume", check_account(account)?),
            Some(&json!({})),
        )
        .await
        .map(|_| ())
    }

    async fn usage(&self, after: u64, limit: u32) -> Result<UsagePage, MachinesError> {
        let v = self
            .call(
                reqwest::Method::GET,
                &format!("/v1/usage?after={after}&limit={limit}"),
                None,
            )
            .await?;
        serde_json::from_value(v).map_err(|e| MachinesError {
            status: 200,
            code: "bad_answer".into(),
            message: format!("machines' usage page: {e}"),
        })
    }
}

fn ms_of(rfc3339: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .ok()
        .map(|t| t.timestamp_millis())
}

/// A size and state as an item's key says it: a few letters that stay the same.
fn short(description: &str) -> String {
    description.chars().filter(|c| c.is_ascii_alphanumeric()).take(60).collect()
}

/// An interval as line items, one per calendar month it falls in (UTC). A machine that goes on is
/// cut into short ones, so what differs only in when it was has one key a day, and adds up
/// ([`Feed::adds`]). Priced at list, per
/// millisecond. Running, or reserved in any state, pays compute and disk; asleep or stopped pays
/// the disk alone, which a plan has some of for free ([`asleep_free`], taken off each month's
/// statement). A running VM of 64 GB or more that isn't reserved adds to its run's 10-minute
/// minimum (a [`Floor`] keyed by machine and run, so the intervals a move splits a run into count
/// as one start).
pub fn price(prices: &Prices, i: &Interval) -> Result<Vec<Usage>, String> {
    let (Some(start), Some(end)) = (ms_of(&i.started_at), ms_of(&i.ended_at)) else {
        return Err(format!(
            "interval {} has a time that isn't RFC 3339",
            i.cursor
        ));
    };
    if end < start {
        return Err(format!("interval {} ends before it starts", i.cursor));
    }
    let vm = match i.tier.as_str() {
        "vm" => true,
        "shared" => false,
        t => return Err(format!("interval {} has an unknown tier {t:?}", i.cursor)),
    };
    let running = i.state == "running";
    let compute = running || i.reserved;
    let size = Size {
        vm,
        vcpus: i.vcpus,
        memory_mb: i.memory_mb,
        disk_gb: i.disk_gb,
    };
    let rate = prices.per_ms(size, compute);
    let gb = i.memory_mb as f64 / 1024.0;
    let what = format!(
        "{} {} vCPU / {gb} GB / {} GB disk",
        i.tier, i.vcpus, i.disk_gb
    );
    let description = match (i.reserved, running) {
        (true, _) => format!("{what}, reserved"),
        (false, true) => format!("{what}, running"),
        (false, false) => format!("{what}, {} (disk only)", i.state),
    };
    let floor_due = vm && running && !i.reserved && i.memory_mb >= MINIMUM_FROM_MB;
    let mut out = Vec::new();
    let mut at = start;
    // A month boundary splits it: each part is its own month's.
    loop {
        let period = period_of(at);
        let next = period_start_ms(&crate::next_period(&period)).unwrap_or(i64::MAX);
        let until = end.min(next);
        let ms = until - at;
        out.push(Usage {
            key: format!("machines:{}:{}:{}:{}:{}", i.machine, i.run, at.div_euclid(crate::DAY_MS), i.account, short(&description)),
            account: i.account.clone(),
            product: "machines".into(),
            resource: i.machine.clone(),
            description: description.clone(),
            quantity: ms as f64 / 3_600_000.0,
            unit: "hours".into(),
            amount_nanos: rate.amount(ms),
            asleep_gb_ms: if compute { 0 } else { ms * i.disk_gb as i64 },
            at_ms: at,
            floor: floor_due.then(|| Floor {
                key: format!("machines:run:{}:{}", i.machine, i.run),
                description: format!("{what}: 10-minute minimum per start"),
                quantity: ms,
                minimum: MINIMUM_MS,
                rate,
            }),
        });
        if until >= end {
            break;
        }
        at = until;
    }
    Ok(out)
}

/// Machines' usage feed as a billing [`Feed`]: pages after a cursor, priced.
pub struct MachinesFeed {
    pub api: Arc<dyn MachinesApi>,
    pub prices: Prices,
    pub page_size: u32,
}

#[async_trait]
impl Feed for MachinesFeed {
    fn product(&self) -> &'static str {
        "machines"
    }

    fn adds(&self) -> bool {
        true
    }

    async fn page(&self, after: &str) -> Result<FeedPage, String> {
        let after: u64 = if after.is_empty() {
            0
        } else {
            after
                .parse()
                .map_err(|_| format!("machines' cursor {after:?} isn't a number"))?
        };
        let page = self
            .api
            .usage(after, self.page_size)
            .await
            .map_err(|e| e.to_string())?;
        let mut items = Vec::new();
        for i in &page.intervals {
            items.extend(price(&self.prices, i)?);
        }
        let more = page.intervals.len() as u32 >= self.page_size;
        Ok(FeedPage {
            items,
            next: page.next.to_string(),
            more,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::money::usd;

    #[test]
    fn list_prices_with_the_size_premium() {
        let p = Prices::default();
        let s = |vm, vcpus, gb: u64, disk| Size {
            vm,
            vcpus,
            memory_mb: gb * 1024,
            disk_gb: disk,
        };
        assert_eq!(usd(p.hour(s(false, 2, 4, 8), true)), "0.006600000");
        assert_eq!(usd(p.hour(s(true, 2, 4, 8), true)), "0.016200000");
        assert_eq!(usd(p.month(s(false, 2, 4, 8), true)), "4.818000000");
        assert_eq!(usd(p.month(s(true, 2, 4, 8), true)), "11.826000000");
        assert_eq!(usd(p.month(s(true, 16, 64, 128), true)), "177.360800000");
        assert_eq!(usd(p.month(s(true, 16, 64, 256), true)), "186.704800000");
        assert_eq!(
            usd(p.month(s(false, 2, 4, 8), false)),
            "0.584000000",
            "asleep: the disk"
        );
    }

    #[test]
    fn sleeping_disk_is_free_up_to_the_plans() {
        // 8 GB asleep for a whole month, against 16, 8, 4 and 0 GB free.
        let (month, amount) = (30 * 24 * HOUR_MS, 576_000_000);
        for (free, off) in [(16, amount), (8, amount), (4, amount / 2), (0, 0)] {
            assert_eq!(asleep_free(amount, 8 * month, free, month), off, "{free} GB");
        }
        assert_eq!(asleep_free(0, 0, 0, month), 0);
    }

    #[test]
    fn largest_disk_by_memory() {
        for (gb, disk) in [(1, 64), (4, 64), (5, 80), (8, 128), (12, 192), (16, 256), (128, 256)] {
            assert_eq!(max_disk_gb(gb * 1024), disk, "{gb} GB");
        }
        assert_eq!(max_disk_gb(4 * 1024 + 1), 80, "a part GB counts whole");
    }
}
