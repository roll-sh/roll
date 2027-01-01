//! roll's billing (docs/billing.md): a monthly plan per org (a person's own namespace is their
//! personal org), whose price comes back as included usage across every roll product, with pay as
//! you go at list prices above it up to a spend cap.
//!
//! - **Accounts** are `roll_workspace::Namespace`s: `org_…` for an org, `usr_…` for a person's
//!   own. The same id is the account roll's machines bill usage to.
//! - **Usage** is priced line items ([`Usage`]) products report, each once by its key: pushed
//!   ([`Billing::record`]) or pulled from a [`Feed`] with a durable cursor on one node (the
//!   cluster's singleton `billing`). Machines are the first feed ([`machines::MachinesFeed`]).
//! - **Money** is integer nano-dollars, each amount rounded once from the exact product
//!   ([`money`]).
//! - **Stripe** sells the paid plans' subscriptions (Checkout, the portal) and charges overage as
//!   an invoice item once per account and month ([`stripe`]).

pub mod api;
pub mod ci;
pub mod machines;
pub mod money;
pub mod plans;
mod store;
pub mod stripe;

use crate::machines::MachinesApi;
use crate::money::{Nanos, Rate, to_cents, usd};
use crate::plans::{CapDefault, Plan, Plans, Quotas};
use crate::stripe::Stripe;
use async_trait::async_trait;
use code_sql::Db;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub use store::Line;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Forbidden(String),
    /// 402 `spend_cap_reached`: no new paid usage until the cap is raised or the month turns.
    #[error("{0} can't use more this month: its spend cap is reached, or an invoice of it isn't paid (see its billing page)")]
    SpendCap(String),
    /// 402 `ci_minutes_used`: a plan that stops at what it includes has used its free CI minutes.
    #[error("{0}'s free CI minutes are used up: choose a paid plan, or wait for the month to turn")]
    CiMinutes(String),
    /// Billing isn't set up on this node (no Stripe): 503.
    #[error("billing isn't set up here (ROLL_STRIPE_SECRET_KEY and ROLL_STRIPE_WEBHOOK_SECRET)")]
    Off,
    #[error("{0}")]
    Upstream(String),
    #[error("{0}")]
    Db(#[from] code_sql::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A priced line item a product reports: what was used, by which account, and what it costs at
/// list price. Recorded once by `key` (a retry is a no-op), in the calendar month (UTC) of `at_ms`.
#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    /// Unique per item, prefixed with the product: `machines:<cursor>:<period>`.
    pub key: String,
    /// The billing account: `org_…` or `usr_…`.
    pub account: String,
    /// `machines`, `storage`, `postgres`, …
    pub product: String,
    /// The product's id of what was used (a machine, a bucket).
    pub resource: String,
    pub description: String,
    pub quantity: f64,
    pub unit: String,
    /// At list price, rounded once; never negative.
    pub amount_nanos: Nanos,
    /// GB of disk times the milliseconds a machine kept it asleep or stopped: what a plan's free
    /// sleeping disk covers. 0 for everything else.
    pub asleep_gb_ms: i64,
    pub at_ms: i64,
    /// A minimum this item counts toward (a VM's 10 minutes per start).
    pub floor: Option<Floor>,
}

impl Usage {
    fn check(&self) -> Result<()> {
        if self.key.is_empty()
            || self.key.len() > 256
            || self.account.is_empty()
            || self.account.len() > 128
            || self.product.is_empty()
        {
            return Err(Error::BadRequest(format!(
                "usage {:?} needs a key, an account and a product",
                self.key
            )));
        }
        if self.amount_nanos < 0 || self.asleep_gb_ms < 0 || !self.quantity.is_finite() {
            return Err(Error::BadRequest(format!(
                "usage {:?} has a negative amount",
                self.key
            )));
        }
        Ok(())
    }
}

/// What a meter has counted so far ([`Billing::meter`]).
#[derive(Clone, Debug)]
pub struct Metered {
    /// `key` is the meter's, one for each thing and day; `quantity` and `amount_nanos` are all of it
    /// so far, and only ever grow.
    pub usage: Usage,
    /// Whether what it grew by since last time goes on `usage.account`'s bill.
    pub billed: bool,
}

/// A minimum charge shared by the items with the same `key`: when their quantities add up to
/// less than `minimum`, the rest is charged at `rate` per unit, once, in the period the first of
/// them fell in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Floor {
    pub key: String,
    pub description: String,
    pub quantity: i64,
    pub minimum: i64,
    pub rate: Rate,
}

/// A product's usage, pulled after a cursor (docs/billing.md, "The usage interface").
#[async_trait]
pub trait Feed: Send + Sync {
    /// The product's name; its cursor is kept under it.
    fn product(&self) -> &'static str;
    /// Items with the same key add up, rather than the first being the only one: the cursor says
    /// each is new.
    fn adds(&self) -> bool {
        false
    }
    /// The items after `after` (`""` at first): reading a page changes nothing, so a retry gets
    /// the same items, and the cursor moves only with them, in one write.
    async fn page(&self, after: &str) -> Result<FeedPage, String>;
}

pub struct FeedPage {
    pub items: Vec<Usage>,
    pub next: String,
    /// Another page is waiting now.
    pub more: bool,
}

/// An org by its id or name, and who is roll's own: what billing asks the workspace and accounts.
pub trait Directory: Send + Sync {
    /// An org by its id or name: its id (`org_…`), or `None`.
    fn org_id(&self, org: &str) -> Result<Option<String>, String>;
    /// Whether `account` is roll's own, as it is now (docs/billing.md, "roll's own accounts"): why
    /// ([`Internal`]), or `None` for a customer's. Asked every time, never cached.
    fn internal(&self, _account: &str) -> Result<Option<Internal>, String> {
        Ok(None)
    }
    /// The person whose free month `account` is on while it has no plan: themselves, or who made the
    /// org. `None`: it has one of its own.
    fn maker(&self, account: &str) -> Result<Option<String>, String> {
        Ok((kind_of(account) == "person").then(|| account.to_string()))
    }
    /// The orgs that paid for org `account`, and when (docs/orgs.md, "Affiliated organisations"),
    /// oldest first; the one with no end does now. Asked every time, never cached.
    fn payers(&self, _account: &str) -> Result<Vec<Paid>, String> {
        Ok(Vec::new())
    }
    /// The orgs `account` pays for now.
    fn pays_for(&self, _account: &str) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// An org's name and display name.
    fn names(&self, _org: &str) -> Result<Option<(String, String)>, String> {
        Ok(None)
    }
    /// Whether `user` may know that `payer` and `org` are affiliated.
    fn knows(&self, _user: &str, _payer: &str, _org: &str) -> Result<bool, String> {
        Ok(true)
    }
}

/// A time one org paid for another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paid {
    pub payer: String,
    pub since: i64,
    pub until: Option<i64>,
}

impl Paid {
    fn at(&self, ms: i64) -> bool {
        self.since <= ms && self.until.is_none_or(|u| u > ms)
    }
}

/// Why an account is roll's own: on the `internal` plan, never charged and held to no plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Internal {
    /// roll's own org (the one holding roll's own names: `roll`, `rollsh`, `roll-sh`).
    Roll,
    /// An admin's own namespace.
    Admin,
    /// An org the operator made (its token, or an admin's session).
    Operator,
    /// The operator marked it (`PATCH /v1/billing/accounts/{account}` `{"internal": true}`).
    Marked,
}

impl Internal {
    pub fn as_str(self) -> &'static str {
        match self {
            Internal::Roll => "roll",
            Internal::Admin => "admin",
            Internal::Operator => "operator",
            Internal::Marked => "marked",
        }
    }
}

/// Whether this node runs billing's background work (the cluster's singleton `billing`).
#[async_trait]
pub trait Leader: Send + Sync {
    async fn singleton(&self, name: &str) -> bool;
}

/// One node alone: it always runs.
pub struct Alone;

#[async_trait]
impl Leader for Alone {
    async fn singleton(&self, _: &str) -> bool {
        true
    }
}

/// `YYYY-MM` (UTC) of a time in ms.
pub fn period_of(ms: i64) -> String {
    use chrono::Datelike;
    let t = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default();
    format!("{:04}-{:02}", t.year(), t.month())
}

/// The first millisecond of a period.
pub fn period_start_ms(period: &str) -> Option<i64> {
    let (y, m) = parse_period(period)?;
    chrono::NaiveDate::from_ymd_opt(y, m, 1)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|t| t.and_utc().timestamp_millis())
}

fn parse_period(p: &str) -> Option<(i32, u32)> {
    let (y, m) = p.split_once('-')?;
    if y.len() != 4 || m.len() != 2 {
        return None;
    }
    let (y, m) = (y.parse::<i32>().ok()?, m.parse::<u32>().ok()?);
    ((2000..=2200).contains(&y) && (1..=12).contains(&m)).then_some((y, m))
}

pub fn next_period(p: &str) -> String {
    match parse_period(p) {
        Some((y, 12)) => format!("{:04}-01", y + 1),
        Some((y, m)) => format!("{y:04}-{:02}", m + 1),
        None => p.to_string(),
    }
}

/// How long a period is, in milliseconds.
pub fn period_ms(p: &str) -> i64 {
    period_start_ms(&next_period(p)).zip(period_start_ms(p)).map_or(0, |(end, start)| end - start)
}

fn previous_period(p: &str) -> String {
    match parse_period(p) {
        Some((y, 1)) => format!("{:04}-12", y - 1),
        Some((y, m)) => format!("{y:04}-{:02}", m - 1),
        None => p.to_string(),
    }
}

/// The kind of account an id is.
pub fn kind_of(account: &str) -> &'static str {
    if account.starts_with("org_") {
        "org"
    } else if account.starts_with("usr_") {
        "person"
    } else {
        "other"
    }
}

/// Stripe as billing uses it: the API, the webhook secret and the paid plans' prices.
pub struct StripeSetup {
    pub api: Arc<dyn Stripe>,
    pub webhook_secret: String,
    /// Plan id → Stripe price id.
    pub prices: BTreeMap<String, String>,
}

pub struct Config {
    pub plans: Plans,
    pub prices: machines::Prices,
    pub stripe: StripeSetup,
    pub machines: Option<Arc<dyn MachinesApi>>,
    /// The dashboard's origin, for Checkout's and the portal's return links.
    pub web_url: String,
    /// How long after a month ends its usage may still arrive before it's settled.
    pub settle_after_ms: i64,
    /// The most usage past what a plan includes that runs before it's charged, whatever the plan.
    pub charge_at_most: Nanos,
}

pub const DAY_MS: i64 = 86_400_000;
/// How long a meter's last word is kept ([`Billing::meter`]): its days are said for two after.
const METERS_KEPT_MS: i64 = 30 * DAY_MS;
/// Into a month, how long a plan that was paid the month before counts as paid: Stripe makes the new
/// month's invoice as it begins and takes the payment about an hour later. One that fails ends it
/// at once.
const RENEWS_WITHIN_MS: i64 = 2 * DAY_MS;
/// Checkout's page is open for half an hour at least, and a day unless told otherwise.
const CHECKOUT_LEAST_MS: i64 = 31 * 60_000;
/// The least Stripe charges is $0.50: a first payment under this waits for the next month.
const LEAST_FIRST: Nanos = 60 * money::NANOS_PER_CENT;
/// Steps of usage that may wait for Stripe before an account is held, when charging fails on its
/// side.
const STEPS_WAITING: i64 = 3;
/// The days `Billing::days` answers.
const DAYS: i64 = 30;

impl Config {
    pub fn new(
        stripe: StripeSetup,
        machines: Option<Arc<dyn MachinesApi>>,
        web_url: &str,
    ) -> Config {
        Config {
            plans: Plans::default(),
            prices: machines::Prices::default(),
            stripe,
            machines,
            web_url: web_url.trim_end_matches('/').to_string(),
            settle_after_ms: 3_600_000,
            charge_at_most: 100 * money::NANOS_PER_USD,
        }
    }
}

pub struct Billing {
    db: Db,
    cfg: Config,
    dir: Arc<dyn Directory>,
    leader: Arc<dyn Leader>,
    feeds: Mutex<Vec<Arc<dyn Feed>>>,
    /// Quotas are pushed to every account on this process's first pass ("at boot").
    booted: AtomicBool,
    /// Tests move time.
    now: Mutex<Option<i64>>,
}

/// An account's terms now: its plan with the operator's overrides, or roll's own plan.
#[derive(Clone, Debug)]
pub struct Terms {
    pub plan: Plan,
    pub price: Nanos,
    pub included: Nanos,
    /// Sleeping disk that's free, in GB kept all month.
    pub asleep_free_gb: u32,
    /// Overage allowed past the included usage; `None` is no cap.
    pub cap: Option<Nanos>,
    /// roll's own account, and why: never charged, never capped, no plan limits.
    pub internal: Option<Internal>,
    /// On `free`, the same person's other accounts on it ([`Billing::free_with`]): what they use
    /// comes out of the same free month.
    pub with: Vec<String>,
}

impl Terms {
    /// `account` and those it shares its free month with.
    fn together<'a>(&'a self, account: &'a str) -> Vec<&'a str> {
        std::iter::once(account).chain(self.with.iter().map(String::as_str)).collect()
    }

    /// The plan stops at what it includes (`free`): its CI stops at its free minutes too.
    fn stops(&self) -> bool {
        self.internal.is_none() && self.plan.cap == CapDefault::Included
    }

    /// What a month has free.
    fn free(&self) -> store::Free {
        store::Free { asleep_gb: self.asleep_free_gb, ci: self.ci_free() }
    }

    /// How much of a month's CI is free, at list price. All of it on a plan that stops there:
    /// what ran before roll noticed is roll's, and never comes out of what its sandboxes have.
    fn ci_free(&self) -> Nanos {
        if self.stops() {
            Nanos::MAX
        } else {
            self.plan.ci.free_nanos()
        }
    }
}

/// Where an account stands in a period.
#[derive(Clone, Debug)]
pub struct Standing {
    pub usage: Nanos,
    /// What the same person's other accounts on `free` used of the month they share.
    pub elsewhere: Nanos,
    pub included_applied: Nanos,
    pub overage: Nanos,
    pub capped: bool,
}

impl Billing {
    pub fn open(
        db: Db,
        cfg: Config,
        dir: Arc<dyn Directory>,
        leader: Arc<dyn Leader>,
    ) -> Result<Arc<Billing>> {
        db.ensure_schema(store::SCHEMA)?;
        db.add_column("billing_accounts", "internal", "INTEGER")?;
        db.add_column("billing_accounts", "ci_vcpus", "INTEGER")?;
        for c in ["ended_subscription", "payment_method", "person"] {
            db.add_column("billing_accounts", c, "TEXT")?;
        }
        db.ensure_schema("CREATE INDEX IF NOT EXISTS billing_accounts_person ON billing_accounts (person);")?;
        db.add_column("billing_settled", "ci_free_nanos", "INTEGER")?;
        db.add_column("billing_usage", "asleep_gb_ms", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("billing_settled", "asleep_free_gb", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("billing_usage", "org", "TEXT NOT NULL DEFAULT ''")?;
        db.add_column("billing_floors", "org", "TEXT NOT NULL DEFAULT ''")?;
        let machines = cfg.machines.clone();
        let prices = cfg.prices;
        let b = Arc::new(Billing {
            db,
            cfg,
            dir,
            leader,
            feeds: Mutex::new(Vec::new()),
            booted: AtomicBool::new(false),
            now: Mutex::new(None),
        });
        if let Some(api) = machines {
            b.add_feed(Arc::new(machines::MachinesFeed {
                api,
                prices,
                page_size: 500,
            }));
        }
        Ok(b)
    }

    pub fn add_feed(&self, feed: Arc<dyn Feed>) {
        self.feeds.lock().unwrap().push(feed);
    }

    pub fn now(&self) -> i64 {
        self.now.lock().unwrap().unwrap_or_else(code_sql::now_ms)
    }

    /// Tests: the clock billing reads (`None`: the real one).
    pub fn set_now(&self, ms: Option<i64>) {
        *self.now.lock().unwrap() = ms;
    }

    pub fn plans(&self) -> &Plans {
        &self.cfg.plans
    }

    pub fn prices(&self) -> &machines::Prices {
        &self.cfg.prices
    }

    /// An org (id or name) as its account id.
    pub fn org_account(&self, org: &str) -> Result<String> {
        match self.dir.org_id(org).map_err(Error::Upstream)? {
            Some(id) => Ok(id),
            None => Err(Error::NotFound(format!("no org {org}"))),
        }
    }

    /// Whether account `a` is roll's own now: the operator's mark (`internal`: on or off) when it
    /// set one, else the directory's answer (roll's org, an admin, an org the operator made). A
    /// directory that can't answer counts it as a customer's, said in the log.
    pub fn internal(&self, a: &store::AccountRow) -> Option<Internal> {
        match a.internal {
            Some(true) => Some(Internal::Marked),
            Some(false) => None,
            None if kind_of(&a.id) == "other" => None,
            None => self.dir.internal(&a.id).unwrap_or_else(|e| {
                tracing::warn!(account = %a.id, error = %e, "billing: asking whether an account is roll's own");
                None
            }),
        }
    }

    fn payers(&self, account: &str) -> Result<Vec<Paid>> {
        if kind_of(account) != "org" {
            return Ok(Vec::new());
        }
        self.dir.payers(account).map_err(Error::Upstream)
    }

    /// The account that pays for `account` now: itself, or the org it's affiliated with when that
    /// one pays (docs/orgs.md). Its plan, limits and spend cap are that one's then. A directory
    /// that can't answer is an error, never "itself": an org that's paid for would be held to
    /// `free`.
    pub fn payer(&self, account: &str) -> Result<String> {
        Ok(self.payers(account)?.into_iter().find(|p| p.until.is_none()).map_or_else(|| account.to_string(), |p| p.payer))
    }

    /// The row of whoever pays for `account` now.
    fn paying(&self, account: &str) -> Result<store::AccountRow> {
        self.account_or_free(&self.payer(account)?)
    }

    /// What `account` may use now, by whoever pays for it (`free`'s without a row, or while that one
    /// owes).
    pub fn terms_of(&self, account: &str) -> Result<Terms> {
        self.allowed(&self.paying(account)?)
    }

    /// Why another org can't start paying for `account`: it has a plan or a bill of its own.
    pub fn bars_paying_for(&self, account: &str) -> Result<Option<String>> {
        let a = self.account_or_free(account)?;
        Ok(if a.past_due_since.is_some() {
            Some("has an unpaid invoice: it's paid first".into())
        } else if a.stripe_subscription.is_some() || a.plan != "free" {
            Some("has a plan of its own: cancel it in its billing first".into())
        } else {
            None
        })
    }

    /// The machines quotas account `account` is held to now (`free`'s without a row).
    pub fn quotas_of(&self, account: &str) -> Result<Quotas> {
        Ok(self.limits_of(account)?.1)
    }

    /// [`Billing::terms_of`] and [`Billing::quotas_of`] in one read.
    pub fn limits_of(&self, account: &str) -> Result<(Terms, Quotas)> {
        let a = self.paying(account)?;
        let terms = self.allowed(&a)?;
        let quotas = self.quotas(&a, &terms);
        Ok((terms, quotas))
    }

    /// Whether `account` is held to no plan: roll's own (the `internal` plan), or roll's own
    /// namespace (`roll`), which isn't billed. Products with a per-account limit of their own (roll
    /// code's sandboxes an owner may have) lift it when this says so, rather than deciding who
    /// is roll's themselves.
    pub fn unlimited(&self, account: &str) -> Result<bool> {
        Ok(kind_of(account) == "other" || self.is_unlimited(account, &self.terms_of(account)?))
    }

    /// The same for whoever has read its terms.
    pub fn is_unlimited(&self, account: &str, terms: &Terms) -> bool {
        kind_of(account) == "other" || terms.internal.is_some()
    }

    /// The terms of the plan in `a`, whether it's paid for or not.
    fn terms(&self, a: &store::AccountRow) -> Terms {
        if let Some(why) = self.internal(a) {
            return Terms {
                plan: self.cfg.plans.internal().clone(),
                price: 0,
                included: 0,
                asleep_free_gb: 0,
                cap: None,
                internal: Some(why),
                with: Vec::new(),
            };
        }
        let mut plan = self
            .cfg
            .plans
            .get(&a.plan)
            .unwrap_or(self.cfg.plans.free())
            .clone();
        if let Some(own) = a.ci_vcpus.and_then(|v| u32::try_from(v).ok()) {
            plan.ci.vcpus = Some(own);
        }
        let price = a.price_nanos.unwrap_or(plan.price_nanos);
        let included = a.included_nanos.unwrap_or(plan.included_nanos);
        let cap = match plan.cap {
            CapDefault::Included => Some(0),
            CapDefault::TwicePrice => Some(a.cap_nanos.unwrap_or(2 * price)),
            CapDefault::None => a.cap_nanos,
        };
        Terms {
            asleep_free_gb: plan.asleep_free_gb,
            plan,
            price,
            included,
            cap,
            internal: None,
            with: Vec::new(),
        }
    }

    /// What `period` is charged on, and what its account may use in it. A plan that's bought is
    /// its month's only as far as it was paid for in it: that's what the month includes, and its
    /// other free amounts come in the same share. Without a payment it's `free`.
    fn terms_in(&self, a: &store::AccountRow, period: &str) -> Result<Terms> {
        let now = self.now();
        let (this, before) = self.db.read(|c| Ok::<_, Error>((store::paid(c, &a.id, period)?, store::paid(c, &a.id, &previous_period(period))?)))?;
        let renews = a.stripe_subscription.is_some()
            && a.past_due_since.is_none()
            && !before.is_empty()
            && period == period_of(now)
            && period_start_ms(period).is_some_and(|start| now < start + RENEWS_WITHIN_MS);
        if this.is_empty() && !renews {
            // A plan without a subscription is the operator's.
            let plan = if a.stripe_subscription.is_some() { "free".into() } else { a.plan.clone() };
            return Ok(self.terms(&store::AccountRow { plan, ..a.clone() }));
        }
        let plans = &self.cfg.plans;
        // The plan it has now, or for a month gone by or after it ended, the largest it paid for.
        let paid_for = this.iter().filter_map(|(p, _)| plans.get(p.as_deref()?)).max_by_key(|p| p.price_nanos);
        let plan = match paid_for {
            Some(p) if a.stripe_subscription.is_none() || period != period_of(now) => p.id.clone(),
            _ => a.plan.clone(),
        };
        let mut t = self.terms(&store::AccountRow { plan, ..a.clone() });
        if t.internal.is_some() {
            return Ok(t);
        }
        if this.is_empty() {
            // Until its payment comes, which takes an hour: no more than one charge's worth.
            t.included = t.included.min(self.step(&t));
            t.cap = Some(0);
            return Ok(t);
        }
        // (A smaller plan taken up at once gives some back.)
        let paid = this.iter().map(|(_, n)| n).sum::<Nanos>().max(0);
        let free = plans.free();
        let share = |of: u32, least: u32| (of as i128 * paid.min(t.price) as i128 / t.price.max(1) as i128).max(least.min(of) as i128) as u32;
        t.asleep_free_gb = share(t.asleep_free_gb, free.asleep_free_gb);
        t.plan.ci.free_minutes = share(t.plan.ci.free_minutes, free.ci.free_minutes);
        t.price = paid;
        if a.included_nanos.is_none() {
            t.included = paid.max(free.included_nanos);
        }
        Ok(t)
    }

    /// What `account` may use now: what this month is charged on, and `free`'s while it owes.
    fn allowed(&self, a: &store::AccountRow) -> Result<Terms> {
        let period = period_of(self.now());
        let mut t = self.terms_in(a, &period)?;
        if t.stops() && a.past_due_since.is_none() {
            t.with = self.free_with(a, &period)?;
        }
        if t.internal.is_none() && a.past_due_since.is_some() {
            return Ok(self.terms(&store::AccountRow { plan: "free".into(), included_nanos: None, price_nanos: None, ci_vcpus: None, ..a.clone() }));
        }
        Ok(t)
    }

    /// Who shares `a`'s free month: it's the person's, not each of their orgs', or making another org
    /// would be another free month. Nobody while the operator gave `a` an amount of its own.
    fn free_with(&self, a: &store::AccountRow, period: &str) -> Result<Vec<String>> {
        if a.included_nanos.is_some() || kind_of(&a.id) == "other" {
            return Ok(Vec::new());
        }
        match self.dir.maker(&a.id).map_err(Error::Upstream)? {
            Some(person) => Ok(self.db.read(|c| store::free_with(c, &person, &a.id, period))?),
            None => Ok(Vec::new()),
        }
    }

    /// Usage past what the month includes is charged each time this much adds up: the plan's price,
    /// and never more than [`Config::charge_at_most`].
    fn step(&self, t: &Terms) -> Nanos {
        match t.plan.price_nanos {
            0 => self.cfg.charge_at_most,
            price => price.min(self.cfg.charge_at_most),
        }
    }

    /// The machines quotas an account is held to now: its plan's (or the operator's), free's while
    /// it owes, and its largest VM under 64 GB until it has earned big VMs. roll's own are the
    /// operator's, else its plan's: never free's, big VMs from the start.
    pub fn quotas(&self, a: &store::AccountRow, t: &Terms) -> Quotas {
        if t.internal.is_some() {
            return a
                .quotas
                .as_deref()
                .and_then(|j| serde_json::from_str(j).ok())
                .unwrap_or_else(|| t.plan.quotas.clone());
        }
        let mut q = match (&a.quotas, a.past_due_since.is_some()) {
            (_, true) => self.cfg.plans.free().quotas.clone(),
            (Some(json), false) => {
                serde_json::from_str(json).unwrap_or_else(|_| t.plan.quotas.clone())
            }
            (None, false) => t.plan.quotas.clone(),
        };
        if !a.big_vms {
            q = q.without_big_vms();
        }
        q
    }

    /// Where account `a` stands in `period` on terms `t` ([`Billing::terms`], read before: it may
    /// ask the directory, which is no part of billing's database). roll's own is never over
    /// anything: its usage is shown, and none of it is charged.
    fn standing_in(
        &self,
        c: &code_sql::Conn<'_>,
        a: &store::AccountRow,
        t: &Terms,
        period: &str,
    ) -> Result<Standing> {
        let usage = store::usage_total(c, &[&a.id], period, t.free())?;
        let elsewhere = match t.with.is_empty() {
            true => 0,
            false => store::usage_total(c, &t.together(&a.id), period, t.free())? - usage,
        };
        if t.internal.is_some() {
            return Ok(Standing {
                usage,
                elsewhere,
                included_applied: 0,
                overage: 0,
                capped: false,
            });
        }
        let included_applied = usage.min(t.included);
        // Never more than the cap: what runs between reaching it and the suspension is roll's.
        let overage = t.cap.map_or(usage - included_applied, |cap| {
            (usage - included_applied).min(cap)
        });
        // What's charged and not taken yet, because Stripe can't be reached, runs only so far.
        let waiting = a.pays() && {
            let (all, pending) = store::charged(c, &a.id, period)?;
            (to_cents(overage) - (all - pending)) * money::NANOS_PER_CENT >= STEPS_WAITING * self.step(t)
        };
        let capped = waiting || t.cap.is_some_and(|cap| usage + elsewhere >= t.included + cap);
        Ok(Standing {
            usage,
            elsewhere,
            included_applied,
            overage,
            capped,
        })
    }

    fn account_or_free(&self, id: &str) -> Result<store::AccountRow> {
        Ok(self
            .db
            .read(|c| store::account(c, id))?
            .unwrap_or_else(|| store::AccountRow {
                id: id.into(),
                plan: "free".into(),
                ..Default::default()
            }))
    }

    /// Whether `account` may start new paid usage: `Err(SpendCap)` (402 `spend_cap_reached`) once
    /// its spend cap is reached this month. Products call it before anything that costs.
    pub fn check_spend(&self, account: &str) -> Result<()> {
        if kind_of(account) == "other" {
            return Ok(());
        }
        let a = self.paying(account)?;
        let t = self.allowed(&a)?;
        let period = period_of(self.now());
        let s = self.db.read(|c| self.standing_in(c, &a, &t, &period))?;
        if s.capped {
            Err(Error::SpendCap(account.to_string()))
        } else {
            Ok(())
        }
    }

    /// Whether `account` may run another check on roll's machines: its spend cap, and on a plan
    /// that stops at what it includes, its free minutes ([`Error::CiMinutes`]). Both count
    /// `unreported` (list price) that hasn't come through the feed yet: thousands of jobs at once
    /// spend a lot in the minutes it takes.
    pub fn check_ci(&self, account: &str, unreported: Nanos) -> Result<()> {
        if kind_of(account) == "other" {
            return Ok(());
        }
        let a = self.paying(account)?;
        let t = self.allowed(&a)?;
        let period = period_of(self.now());
        let (s, used) = self.db.read(|c| Ok::<_, Error>((self.standing_in(c, &a, &t, &period)?, store::ci_total(c, &t.together(&a.id), &period)?)))?;
        if s.capped {
            return Err(Error::SpendCap(account.to_string()));
        }
        let (free, all) = (t.plan.ci.free_nanos(), used + unreported);
        if t.stops() {
            return if all >= free { Err(Error::CiMinutes(account.to_string())) } else { Ok(()) };
        }
        // What it adds to the bill is what the free minutes left of it.
        let adds = (all - free).max(0) - (used - free).max(0);
        match t.cap {
            Some(cap) if t.internal.is_none() && s.usage + adds >= t.included + cap => Err(Error::SpendCap(account.to_string())),
            _ => Ok(()),
        }
    }

    /// Where `account`'s checks stand this month, with `unreported` (list price) that hasn't come
    /// through the feed yet; `None` for one that isn't billed.
    pub fn ci_month(&self, account: &str, unreported: Nanos) -> Result<Option<ci::Month>> {
        if kind_of(account) == "other" {
            return Ok(None);
        }
        let a = self.paying(account)?;
        let t = self.terms(&a);
        let period = period_of(self.now());
        let shared = self.allowed(&a)?;
        let used = self.db.read(|c| store::ci_total(c, &shared.together(&a.id), &period))? + unreported;
        Ok(Some(ci::Month { free_minutes: t.plan.ci.free_minutes, vcpus: t.plan.ci.vcpus, used_minutes: ci::minutes(used), stops: t.stops() }))
    }

    /// vCPUs `account`'s checks may use at once on roll's machines; `None` is no limit, as on every
    /// paid plan unless the operator set one.
    pub fn ci_vcpus(&self, account: &str) -> Result<Option<u32>> {
        if kind_of(account) == "other" {
            return Ok(None);
        }
        Ok(self.terms_of(account)?.plan.ci.vcpus)
    }

    /// Each item with whom it's charged to: who paid for its account when it was used.
    fn charged<'a>(&self, items: &'a [Usage]) -> Result<Vec<store::Item<'a>>> {
        let mut of: BTreeMap<&str, Vec<Paid>> = BTreeMap::new();
        let mut out = Vec::with_capacity(items.len());
        for u in items {
            if !of.contains_key(u.account.as_str()) {
                of.insert(&u.account, self.payers(&u.account)?);
            }
            let payer = of[u.account.as_str()].iter().find(|p| p.at(u.at_ms));
            out.push(store::Item {
                usage: u,
                account: payer.map_or_else(|| u.account.clone(), |p| p.payer.clone()),
                org: payer.map_or("", |_| u.account.as_str()),
            });
        }
        Ok(out)
    }

    /// Record pushed usage (each item once by key), then bring new accounts' quotas into line.
    pub async fn record(&self, items: &[Usage]) -> Result<()> {
        let (now, open) = (self.now(), period_of(self.now()));
        let items = self.charged(items)?;
        let made = self.db.write(|c| store::record(c, &items, false, &open, now))?;
        for a in made {
            self.sync_account(&a, false).await;
        }
        Ok(())
    }

    /// Takes what `product`'s meters have counted so far, and puts what each grew by since last time
    /// on its account's bill: said again, or by another node, it's charged once, and a day whose
    /// account changed is on each one's for its part. What was counted before the first day a product
    /// said anything is nobody's.
    pub async fn meter(&self, product: &str, meters: &[Metered]) -> Result<()> {
        let (now, open) = (self.now(), period_of(self.now()));
        let usages: Vec<Usage> = meters.iter().map(|m| m.usage.clone()).collect();
        let items = self.charged(&usages)?;
        let made = self.db.write(|c| {
            let cursor = format!("meter:{product}");
            let since = match store::cursor(c, &cursor)?.parse::<i64>() {
                Ok(ms) => ms,
                Err(_) => {
                    let today = now.div_euclid(DAY_MS) * DAY_MS;
                    store::set_cursor(c, &cursor, &today.to_string(), now)?;
                    today
                }
            };
            let mut grown = Vec::new();
            for (m, item) in meters.iter().zip(&items).filter(|(m, _)| m.usage.at_ms >= since) {
                let u = &m.usage;
                let (quantity, amount) = store::meter(c, &u.key)?;
                if u.amount_nanos <= amount {
                    continue;
                }
                store::set_meter(c, &u.key, u.quantity, u.amount_nanos, now)?;
                if m.billed {
                    let usage = Usage { key: format!("{}:{}", u.key, u.account), quantity: u.quantity - quantity, amount_nanos: u.amount_nanos - amount, ..u.clone() };
                    grown.push((usage, item.account.clone(), item.org));
                }
            }
            let grown: Vec<store::Item<'_>> = grown.iter().map(|(usage, account, org)| store::Item { usage, account: account.clone(), org }).collect();
            store::record(c, &grown, true, &open, now)
        })?;
        for a in made {
            self.sync_account(&a, false).await;
        }
        Ok(())
    }

    /// Whether what `account` uses goes on a bill: it, or who pays for it, has a plan, or owes for
    /// one. On `free` and for roll's own, it doesn't.
    pub fn bills(&self, account: &str) -> Result<bool> {
        if kind_of(account) == "other" {
            return Ok(false);
        }
        let a = self.paying(account)?;
        let t = self.terms_in(&a, &period_of(self.now()))?;
        Ok(t.internal.is_none() && (a.stripe_subscription.is_some() || a.past_due_since.is_some() || t.plan.id != self.cfg.plans.free().id))
    }

    /// Makes `account`'s row on `free` if it has none and pushes its quotas: before roll makes
    /// anything on machines for an account, so machines never holds it to nothing (unset quotas
    /// are unlimited there). An account that isn't an org's or a person's (roll's own) is left
    /// alone: it isn't billed.
    pub async fn ensure_account(&self, account: &str) -> Result<()> {
        machines::check_account(account).map_err(|e| Error::BadRequest(e.message))?;
        if kind_of(account) == "other" {
            return Ok(());
        }
        let now = self.now();
        let made = self.db.write(|c| store::ensure(c, account, now))?;
        let pushed = self
            .db
            .read(|c| store::account(c, account))?
            .and_then(|a| a.pushed);
        if made || pushed.is_none() {
            self.sync_account(account, false).await;
        }
        Ok(())
    }

    /// Pull a feed: pages after its cursor, each recorded with the cursor's move in one write.
    pub async fn poll(&self, feed: &dyn Feed) -> Result<usize> {
        let mut n = 0;
        for _ in 0..20 {
            let after = self.db.read(|c| store::cursor(c, feed.product()))?;
            let page = feed.page(&after).await.map_err(Error::Upstream)?;
            let (now, open) = (self.now(), period_of(self.now()));
            let product = feed.product();
            let items = self.charged(&page.items)?;
            let made = self.db.write(|c| {
                // Another node moved the cursor meanwhile: this page is already in.
                if store::cursor(c, product)? != after {
                    return Ok(Vec::new());
                }
                let made = store::record(c, &items, feed.adds(), &open, now)?;
                store::set_cursor(c, product, &page.next, now)?;
                Ok::<_, Error>(made)
            })?;
            n += page.items.len();
            for a in made {
                self.sync_account(&a, false).await;
            }
            if !page.more {
                break;
            }
        }
        Ok(n)
    }

    /// Bring machines into line with an account: its quotas pushed when they changed (or `force`),
    /// suspended at its spend cap and resumed under it, and its machines put to sleep once when
    /// it falls back to free's limits. Errors are logged; the next pass tries again.
    pub async fn sync_account(&self, id: &str, force: bool) {
        if let Err(e) = self.keep_person(id) {
            tracing::warn!(account = id, error = %e, "billing: whose free month an account is on");
        }
        if let Err(e) = self.try_sync(id, force).await {
            tracing::warn!(account = id, error = %e, "billing: bringing machines into line");
        }
    }

    /// [`Billing::sync_account`], for it and every org it pays for: they're on its plan and cap.
    pub async fn sync_with_paid(&self, id: &str) {
        self.sync_account(id, false).await;
        if kind_of(id) != "org" {
            return;
        }
        match self.dir.pays_for(id) {
            Ok(orgs) => {
                for o in orgs {
                    self.sync_account(&o, false).await;
                }
            }
            Err(e) => tracing::warn!(account = id, error = %e, "billing: asking which orgs an account pays for"),
        }
    }

    /// Writes down whose free month `id` is on, while the directory still knows. Not roll's own:
    /// an admin's use is no part of anybody's.
    fn keep_person(&self, id: &str) -> Result<()> {
        let Some(a) = self.db.read(|c| store::account(c, id))? else { return Ok(()) };
        if a.person.is_some() || self.internal(&a).is_some() {
            return Ok(());
        }
        if let Some(person) = self.dir.maker(id).map_err(Error::Upstream)? {
            self.db.write(|c| c.execute("UPDATE billing_accounts SET person = ? WHERE id = ?", code_sql::params![person, id]))?;
        }
        Ok(())
    }

    async fn try_sync(&self, id: &str, force: bool) -> Result<()> {
        let Some(m) = self.cfg.machines.clone() else {
            return Ok(());
        };
        let now = self.now();
        let Some(a) = self.db.read(|c| store::account(c, id))? else {
            return Ok(());
        };
        // Whoever pays for it decides; what was pushed and done to its machines is its own row's.
        let p = match self.payer(id)? {
            p if p == a.id => a.clone(),
            p => self.account_or_free(&p)?,
        };
        let t = self.allowed(&p)?;
        let q = self.quotas(&p, &t);
        let json = serde_json::to_string(&q).unwrap_or_default();
        if force || a.pushed.as_deref() != Some(json.as_str()) {
            m.set_quotas(id, &q)
                .await
                .map_err(|e| Error::Upstream(e.message))?;
            self.db.write(|c| {
                c.execute(
                    "UPDATE billing_accounts SET pushed = ?, updated_at = ? WHERE id = ?",
                    code_sql::params![json, now, id],
                )
            })?;
        }
        let period = period_of(now);
        let capped = self
            .db
            .read(|c| self.standing_in(c, &p, &t, &period))?
            .capped;
        if capped != a.suspended {
            if capped {
                let why = if p.past_due_since.is_some() { "past_due" } else { "spend_cap" };
                m.suspend(id, why).await.map_err(|e| Error::Upstream(e.message))?;
                tracing::info!(account = id, why, "billing: machines suspended");
            } else {
                m.resume(id).await.map_err(|e| Error::Upstream(e.message))?;
                tracing::info!(
                    account = id,
                    "billing: under its spend cap again, machines resumed"
                );
            }
            self.db.write(|c| {
                c.execute(
                    "UPDATE billing_accounts SET suspended = ?, updated_at = ? WHERE id = ?",
                    code_sql::params![capped as i64, now, id],
                )
            })?;
        }
        if p.id != a.id && a.fell_back && p.past_due_since.is_none() {
            self.db.write(|c| c.execute("UPDATE billing_accounts SET fell_back = 0, updated_at = ? WHERE id = ?", code_sql::params![now, id]))?;
        }
        if t.internal.is_none() && p.past_due_since.is_some() && !a.fell_back {
            // Free's limits are pushed above; what's awake past them sleeps (nothing is deleted),
            // and wakes again within them.
            if !capped {
                m.suspend(id, "past_due")
                    .await
                    .map_err(|e| Error::Upstream(e.message))?;
                m.resume(id).await.map_err(|e| Error::Upstream(e.message))?;
            }
            tracing::info!(
                account = id,
                "billing: an invoice isn't paid, on free's limits"
            );
            self.db.write(|c| {
                c.execute(
                    "UPDATE billing_accounts SET fell_back = 1, updated_at = ? WHERE id = ?",
                    code_sql::params![now, id],
                )
            })?;
        }
        Ok(())
    }

    /// One pass of billing's background work, on the singleton's node only: pull every feed,
    /// bring every account's machines into line, settle the months that are over.
    pub async fn tick(&self) -> Result<()> {
        if !self.leader.singleton("billing").await {
            return Ok(());
        }
        let feeds = self.feeds.lock().unwrap().clone();
        for f in feeds {
            if let Err(e) = self.poll(&*f).await {
                tracing::warn!(product = f.product(), error = %e, "billing: polling usage");
            }
        }
        let boot = !self.booted.swap(true, Ordering::SeqCst);
        let ids: Vec<String> = self
            .db
            .read(store::accounts)?
            .into_iter()
            .map(|a| a.id)
            .collect();
        for id in ids {
            self.sync_account(&id, boot).await;
        }
        self.settle().await
    }

    /// Run [`Billing::tick`] every `every` until the process ends.
    pub fn spawn(self: &Arc<Self>, every: std::time::Duration) {
        let b = self.clone();
        tokio::spawn(async move {
            let mut t = tokio::time::interval(every);
            t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                t.tick().await;
                if let Err(e) = b.tick().await {
                    tracing::warn!(error = %e, "billing: a pass failed");
                }
            }
        });
    }

    /// Settle every month that ended more than `settle_after_ms` ago (its terms and overage are
    /// frozen), then charge what's used past what was paid for.
    async fn settle(&self) -> Result<()> {
        let now = self.now();
        let ripe = period_of(now - self.cfg.settle_after_ms);
        let due = self.db.read(|c| store::unsettled(c, &ripe))?;
        for (account, period) in due {
            // The terms are read first: whether it's roll's own is the directory's, not this write's.
            // What's on an account is its own to settle, whoever pays for it now.
            let t = self.terms_in(&self.account_or_free(&account)?, &period)?;
            self.db.write(|c| {
                if store::settled(c, &account, &period)?.is_some() {
                    return Ok(());
                }
                let a = store::account(c, &account)?.unwrap_or_else(|| store::AccountRow { id: account.clone(), plan: "free".into(), ..Default::default() });
                let s = self.standing_in(c, &a, &t, &period)?;
                let cents = due_cents(&t, s.overage);
                let state = match (cents, &a.stripe_customer) {
                    (0, _) => "none",
                    (_, Some(_)) => "charged",
                    (_, None) => "manual",
                };
                c.execute(
                    "INSERT INTO billing_settled (account, period, plan, price_nanos, included_nanos, cap_nanos, overage_nanos, due_cents, state, at, asleep_free_gb, ci_free_nanos) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (account, period) DO NOTHING",
                    code_sql::params![account, period, t.plan.id, t.price, t.included, t.cap, s.overage, cents, state, now, t.asleep_free_gb, t.ci_free()],
                )?;
                // What the month's charges so far didn't cover.
                let rest = cents - store::charged(c, &account, &period)?.0;
                if state == "charged" && rest > 0 {
                    store::add_charge(c, &a, &period, rest, now)?;
                }
                Ok::<_, Error>(())
            })?;
        }
        // A meter's day is long over: nothing says it again.
        self.db.write(|c| c.execute("DELETE FROM billing_meters WHERE at < ?", code_sql::params![now - METERS_KEPT_MS]))?;
        self.charge_open()?;
        self.send_charges().await
    }

    /// Usage past what this month includes is charged as it adds up ([`Billing::step`]), so that
    /// what an account may leave unpaid is one step.
    fn charge_open(&self) -> Result<()> {
        let now = self.now();
        let period = period_of(now);
        for a in self.db.read(store::accounts)? {
            if !a.pays() || a.past_due_since.is_some() {
                continue;
            }
            let t = self.terms_in(&a, &period)?;
            self.db.write(|c| {
                let cents = due_cents(&t, self.standing_in(c, &a, &t, &period)?.overage);
                let rest = cents - store::charged(c, &a.id, &period)?.0;
                if rest * money::NANOS_PER_CENT >= self.step(&t) {
                    store::add_charge(c, &a, &period, rest, now)?;
                }
                Ok::<_, Error>(())
            })?;
        }
        Ok(())
    }

    /// Gives Stripe the charges it doesn't have. One that isn't paid puts its account on `free`'s
    /// limits at once.
    async fn send_charges(&self) -> Result<()> {
        for ch in self.db.read(store::pending_charges)? {
            let Some(a) = self.db.read(|c| store::account(c, &ch.account))? else { continue };
            let Some(customer) = a.stripe_customer.clone() else { continue };
            let charge = stripe::Charge {
                customer,
                cents: ch.cents,
                description: format!("roll usage past your plan's included amount, {}", ch.period),
                account: ch.account.clone(),
                period: ch.period.clone(),
                payment_method: ch.payment_method.clone(),
                idempotency_key: format!("roll-usage-{}-{}-{}", ch.account, ch.period, ch.n),
            };
            let done = match self.cfg.stripe.api.charge(&charge).await {
                Ok(done) => done,
                Err(e) => {
                    tracing::warn!(account = %ch.account, period = %ch.period, error = %e, "billing: charging usage");
                    continue;
                }
            };
            let now = self.now();
            self.db.write(|c| {
                store::sent_charge(c, &ch, &done.invoice)?;
                let state = if done.paid { "paid" } else { "failed" };
                store::invoice(c, &store::Invoice { id: &done.invoice, account: &ch.account, period: &ch.period, plan: None, plan_nanos: 0, state }, now)?;
                Ok::<_, Error>(())
            })?;
            tracing::info!(account = %ch.account, period = %ch.period, cents = ch.cents, paid = done.paid, "billing: usage charged");
            if !done.paid {
                self.sync_with_paid(&ch.account).await;
            }
        }
        Ok(())
    }

    /// What `account` used a day over the last 30, at list price less what's free: what others paid
    /// for too.
    pub fn days(&self, account: &str) -> Result<Value> {
        let first = self.now().div_euclid(DAY_MS) - (DAYS - 1);
        let now = period_of(self.now());
        let t = self.terms_in(&self.account_or_free(account)?, &now)?;
        let mut days = self.db.read(|c| store::days(c, account, None, first * DAY_MS, DAYS as usize, t.free()))?;
        for payer in self.ever_paid(account)? {
            let t = self.terms_in(&self.account_or_free(&payer)?, &now)?;
            let theirs = self.db.read(|c| store::days(c, &payer, Some(account), first * DAY_MS, DAYS as usize, t.free()))?;
            days.iter_mut().zip(theirs).for_each(|(d, n)| *d += n);
        }
        Ok(json!({ "account": account, "start": first, "usd": days.into_iter().map(usd).collect::<Vec<_>>() }))
    }

    /// Every org that paid for `account` at some time, each once.
    fn ever_paid(&self, account: &str) -> Result<std::collections::BTreeSet<String>> {
        Ok(self.payers(account)?.into_iter().map(|p| p.payer).collect())
    }

    /// What `account` used in `period` that others paid for: its own lines of theirs, and nothing
    /// else of theirs.
    fn paid_lines(&self, account: &str, period: &str) -> Result<Vec<Line>> {
        let mut out = Vec::new();
        for payer in self.ever_paid(account)? {
            let t = self.terms_in(&self.account_or_free(&payer)?, period)?;
            let lines = self.db.read(|c| {
                let free = store::settled(c, &payer, period)?.map_or(t.free(), |s| s.free);
                Ok::<_, Error>(store::lines(c, &payer, period, free)?)
            })?;
            out.extend(lines.into_iter().filter(|l| l.org == account));
        }
        Ok(out)
    }

    /// An org as billing names it beside another's.
    fn named(&self, org: &str) -> Result<Value> {
        let (name, display_name) = self.dir.names(org).map_err(Error::Upstream)?.map_or((None, None), |(n, d)| (Some(n), Some(d)));
        Ok(json!({ "account": org, "name": name, "display_name": display_name }))
    }

    /// What each org used of `lines`, `account`'s in a period: its own, then the orgs it pays for,
    /// by what they used. Empty when it pays for nobody. One that `viewer` may not know of is
    /// counted without its name.
    fn by_org(&self, account: &str, lines: &[Line], viewer: Option<&str>) -> Result<Vec<Value>> {
        if kind_of(account) != "org" {
            return Ok(Vec::new());
        }
        let mut of: BTreeMap<String, Nanos> = self.dir.pays_for(account).map_err(Error::Upstream)?.into_iter().map(|o| (o, 0)).collect();
        for l in lines.iter().filter(|l| !l.org.is_empty()) {
            *of.entry(l.org.clone()).or_default() += l.amount_nanos;
        }
        if of.is_empty() {
            return Ok(Vec::new());
        }
        let own: Nanos = lines.iter().filter(|l| l.org.is_empty()).map(|l| l.amount_nanos).sum();
        let mut out = vec![(own, self.named(account)?)];
        let mut hidden = None;
        let mut orgs: Vec<(String, Nanos)> = of.into_iter().collect();
        orgs.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        for (org, nanos) in orgs {
            match viewer {
                Some(v) if !self.dir.knows(v, account, &org).map_err(Error::Upstream)? => *hidden.get_or_insert(0) += nanos,
                _ => out.push((nanos, self.named(&org)?)),
            }
        }
        if let Some(n) = hidden {
            out.push((n, json!({ "account": null, "name": null, "display_name": null })));
        }
        Ok(out.into_iter().map(|(n, mut v)| {
            v["usage_usd"] = json!(usd(n));
            v
        }).collect())
    }

    /// A period's statement (`period`: `YYYY-MM`), exact to the nano-dollar. What another org paid
    /// for is on it too, apart from what the account pays.
    pub fn statement(&self, account: &str, period: &str) -> Result<Value> {
        if parse_period(period).is_none() {
            return Err(Error::BadRequest(format!(
                "{period:?} isn't a month (YYYY-MM)"
            )));
        }
        let a = self.account_or_free(account)?;
        let t = self.terms_in(&a, period)?;
        let (lines, settled, live, plan_free, charged) = self.db.read(|c| {
            let settled = store::settled(c, account, period)?;
            let free = settled.as_ref().map_or(t.free(), |s| s.free);
            Ok::<_, Error>((
                store::lines(c, account, period, free)?,
                settled,
                self.standing_in(c, &a, &t, period)?,
                free,
                store::charged(c, account, period)?.0,
            ))
        })?;
        let (plan, price, included, cap) = match &settled {
            Some(s) => (s.plan.clone(), s.price_nanos, s.included_nanos, s.cap_nanos),
            None => (t.plan.id.clone(), t.price, t.included, t.cap),
        };
        let paid = self.paid_lines(account, period)?;
        let paid_nanos: Nanos = paid.iter().map(|l| l.amount_nanos).sum();
        let orgs = self.by_org(account, &lines, None)?;
        let usage: Nanos = lines.iter().map(|l| l.amount_nanos).sum();
        let asleep_free: Nanos = lines.iter().map(|l| l.free_nanos).sum();
        let applied = settled
            .as_ref()
            .map_or(live.included_applied, |_| usage.min(included));
        let overage = settled.as_ref().map_or(live.overage, |s| s.overage_nanos);
        let cents = match &settled {
            Some(s) => s.due_cents,
            None => due_cents(&t, overage),
        };
        let due = cents * money::NANOS_PER_CENT;
        Ok(json!({
            "account": account,
            "period": period,
            "plan": plan,
            "state": settled.as_ref().map_or("open", |_| "settled"),
            // `org`: whose it is, when this account pays for another's. `paid`: another org paid.
            "lines": lines.iter().map(|l| (l, false)).chain(paid.iter().map(|l| (l, true))).map(|(l, paid)| json!({
                "product": l.product, "resource": l.resource, "description": l.description,
                "quantity": l.quantity, "unit": l.unit, "amount_usd": usd(l.amount_nanos), "free_usd": usd(l.free_nanos),
                "org": Some(&l.org).filter(|o| !paid && !o.is_empty()), "paid": paid,
            })).collect::<Vec<_>>(),
            "orgs": orgs,
            "paid_usd": usd(paid_nanos),
            "asleep_free_gb": plan_free.asleep_gb,
            "asleep_free_usd": usd(asleep_free),
            "usage_usd": usd(usage),
            "price_usd": usd(price),
            "included_usd": usd(included),
            "included_applied_usd": usd(applied),
            "overage_usd": usd(overage),
            "cap_usd": cap.map(usd),
            "capped": settled.is_none() && live.capped,
            "overage_due_usd": usd(due),
            "total_due_usd": usd(price + due),
            "charged_usd": usd(charged * money::NANOS_PER_CENT),
            "invoice": settled.as_ref().filter(|s| s.state != "none").map(|s| json!({ "state": s.state })),
        }))
    }

    /// Where an account stands this month: its plan, included usage, usage so far and cap.
    pub fn summary(&self, account: &str) -> Result<Value> {
        self.summary_for(account, None)
    }

    /// [`Billing::summary`] as `viewer` reads it, one of the account's people: an org it's
    /// affiliated with that they may not know of isn't named.
    pub fn summary_for(&self, account: &str, viewer: Option<&str>) -> Result<Value> {
        let now = self.now();
        let period = period_of(now);
        let payer = self.payer(account)?;
        if payer != account {
            return self.paid_summary(account, &payer, &period, viewer);
        }
        let a = self.account_or_free(account)?;
        let t = self.allowed(&a)?;
        // While it owes, the plan is still the one it has, and the month what was paid for: what it
        // may use is free's.
        let has = if a.stripe_subscription.is_some() && t.internal.is_none() { self.terms(&a) } else { t.clone() };
        let month = self.terms_in(&a, &period)?;
        let (s, held, ci, charged, lines) = self.db.read(|c| {
            Ok::<_, Error>((
                self.standing_in(c, &a, &month, &period)?,
                self.standing_in(c, &a, &t, &period)?,
                store::ci_total(c, &t.together(account), &period)?,
                store::charged(c, account, &period)?.0,
                store::lines(c, account, &period, month.free())?,
            ))
        })?;
        Ok(json!({
            "paid_for": false,
            "paid_by": null,
            "orgs": self.by_org(account, &lines, viewer)?,
            "account": account,
            "kind": kind_of(account),
            "plan": has.plan.id,
            "plan_name": has.plan.name,
            "price_usd": usd(has.price),
            "included_usd": usd(month.included),
            "asleep_free_gb": t.asleep_free_gb,
            "period": period,
            "usage_usd": usd(s.usage),
            "included_applied_usd": usd(s.included_applied),
            "overage_usd": usd(s.overage),
            "cap_usd": has.cap.map(usd),
            "cap_default": a.cap_nanos.is_none(),
            "capped": held.capped,
            "elsewhere_usd": usd(held.elsewhere),
            "charged_usd": usd(charged * money::NANOS_PER_CENT),
            "charged_every_usd": a.stripe_subscription.is_some().then(|| usd(self.step(&has))),
            "subscribed": a.stripe_subscription.is_some(),
            "past_due_since": a.past_due_since,
            // Bought, and not paid for yet: it's `free`'s until the next month's payment.
            "starts": (t.internal.is_none() && a.past_due_since.is_none() && has.plan.id != t.plan.id).then(|| next_period(&period)),
            "on_free_limits": t.internal.is_none() && has.plan.id != t.plan.id,
            "big_vms": a.big_vms || t.internal.is_some(),
            "custom": a.price_nanos.is_some() || a.included_nanos.is_some() || a.quotas.is_some() || a.ci_vcpus.is_some(),
            "internal": t.internal.map(Internal::as_str),
            "internal_mark": a.internal,
            "ci": {
                "free_minutes": t.plan.ci.free_minutes,
                "used_minutes": ci::minutes(ci),
                "vcpus": t.plan.ci.vcpus,
            },
        }))
    }

    /// [`Billing::summary_for`] an org another pays for: that one's plan, and only what this one
    /// used. Nothing it pays, and nothing of the other's bill.
    fn paid_summary(&self, account: &str, payer: &str, period: &str, viewer: Option<&str>) -> Result<Value> {
        let a = self.account_or_free(payer)?;
        let t = self.allowed(&a)?;
        let has = if a.stripe_subscription.is_some() && t.internal.is_none() { self.terms(&a) } else { t.clone() };
        let own = self.terms_in(&self.account_or_free(account)?, period)?;
        let (s, mut lines) = self.db.read(|c| Ok::<_, Error>((self.standing_in(c, &a, &t, period)?, store::lines(c, account, period, own.free())?)))?;
        lines.extend(self.paid_lines(account, period)?);
        let usage: Nanos = lines.iter().map(|l| l.amount_nanos).sum();
        let ci: f64 = lines.iter().filter(|l| l.product == ci::PRODUCT && l.amount_nanos > 0).map(|l| l.quantity).sum();
        let known = viewer.map_or(Ok(true), |v| self.dir.knows(v, payer, account)).map_err(Error::Upstream)?;
        Ok(json!({
            "paid_for": true,
            "paid_by": if known { self.named(payer)? } else { Value::Null },
            "orgs": [],
            "account": account,
            "kind": kind_of(account),
            "plan": has.plan.id,
            "plan_name": has.plan.name,
            "price_usd": usd(0),
            "included_usd": usd(0),
            "asleep_free_gb": t.asleep_free_gb,
            "period": period,
            "usage_usd": usd(usage),
            "included_applied_usd": usd(0),
            "overage_usd": usd(0),
            "cap_usd": null,
            "cap_default": true,
            "capped": s.capped,
            "subscribed": false,
            "past_due_since": null,
            "on_free_limits": t.internal.is_none() && has.plan.id != t.plan.id,
            "big_vms": a.big_vms || t.internal.is_some(),
            "custom": false,
            "internal": t.internal.map(Internal::as_str),
            "internal_mark": null,
            "ci": { "free_minutes": t.plan.ci.free_minutes, "used_minutes": ci.round() as i64, "vcpus": t.plan.ci.vcpus },
        }))
    }

    /// Refuse what only who pays for `account` does.
    fn pays_itself(&self, account: &str, what: &str) -> Result<()> {
        let payer = self.payer(account)?;
        if payer == account {
            return Ok(());
        }
        let name = self.dir.names(&payer).map_err(Error::Upstream)?.map_or(payer, |(n, _)| n);
        Err(Error::Conflict(format!("{name} pays for this organisation, so {what}")))
    }

    /// Every account (the operator's).
    pub fn list(&self) -> Result<Value> {
        let all = self.db.read(store::accounts)?;
        Ok(Value::Array(all.iter().map(|a| {
            let internal = self.internal(a);
            json!({ "account": a.id, "kind": kind_of(&a.id), "plan": if internal.is_some() { "internal" } else { a.plan.as_str() }, "subscribed": a.stripe_subscription.is_some(), "past_due_since": a.past_due_since, "suspended": a.suspended, "internal": internal.map(Internal::as_str) })
        }).collect()))
    }

    /// The monthly overage cap past the included usage: an amount, or `None` for the plan's
    /// default (twice its price). `free` has none: it stops at its included usage.
    pub async fn set_cap(&self, account: &str, cap: Option<Nanos>) -> Result<Value> {
        self.pays_itself(account, "its spend cap counts")?;
        self.not_internal(account, "has no spend cap")?;
        let now = self.now();
        let plans = &self.cfg.plans;
        self.db.write(|c| {
            store::ensure(c, account, now)?;
            let a = store::account(c, account)?.ok_or_else(|| Error::NotFound(account.into()))?;
            if plans
                .get(&a.plan)
                .is_none_or(|p| p.cap == CapDefault::Included)
            {
                return Err(Error::Conflict(format!(
                    "{} stops at its included usage and has no spend cap: choose a paid plan",
                    a.plan
                )));
            }
            c.execute(
                "UPDATE billing_accounts SET cap_nanos = ?, updated_at = ? WHERE id = ?",
                code_sql::params![cap, now, account],
            )?;
            Ok(())
        })?;
        self.sync_with_paid(account).await;
        self.summary(account)
    }

    /// The operator's: a plan (`enterprise` and custom ones too), its price, included usage and
    /// quotas, the cap, big VMs approved, and how much CI runs at once. Fields left out stay; `null` goes back to the plan's.
    pub async fn set_terms(&self, account: &str, body: &Value) -> Result<Value> {
        machines::check_account(account).map_err(|e| Error::BadRequest(e.message))?;
        let o = body
            .as_object()
            .ok_or_else(|| Error::BadRequest("a JSON object".into()))?;
        for k in o.keys() {
            if ![
                "plan",
                "price_usd",
                "included_usd",
                "quotas",
                "cap_usd",
                "big_vms",
                "ci_vcpus",
                "internal",
                "unpaid",
            ]
            .contains(&k.as_str())
            {
                return Err(Error::BadRequest(format!("unknown field {k}")));
            }
        }
        let amount = |k: &str| -> Result<Option<Option<Nanos>>> {
            match o.get(k) {
                None => Ok(None),
                Some(Value::Null) => Ok(Some(None)),
                Some(v) => money::usd_from_json(v)
                    .map(|n| Some(Some(n)))
                    .map_err(Error::BadRequest),
            }
        };
        let plan = match o.get("plan") {
            None => None,
            Some(Value::String(p)) if self.cfg.plans.get(p).is_some_and(|p| p.internal) => {
                return Err(Error::BadRequest(format!(
                    "{p} is roll's own and follows who the account is: mark it with \"internal\": true"
                )));
            }
            Some(Value::String(p)) if self.cfg.plans.get(p).is_some() => Some(p.clone()),
            Some(v) => {
                return Err(Error::BadRequest(format!(
                    "plan {v} isn't one of {}",
                    self.cfg
                        .plans
                        .0
                        .iter()
                        .filter(|p| !p.internal)
                        .map(|p| p.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        };
        let (price, included, cap) = (
            amount("price_usd")?,
            amount("included_usd")?,
            amount("cap_usd")?,
        );
        let quotas = match o.get("quotas") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => Some(Some(
                serde_json::to_string(
                    &serde_json::from_value::<Quotas>(v.clone())
                        .map_err(|e| e.to_string())
                        .and_then(|q| q.check().map(|()| q))
                        .map_err(|e| Error::BadRequest(format!("quotas: {e}")))?,
                )
                .unwrap_or_default(),
            )),
        };
        let big = match o.get("big_vms") {
            None => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return Err(Error::BadRequest("big_vms is true or false".into())),
        };
        let ci_vcpus = match o.get("ci_vcpus") {
            None => None,
            Some(Value::Null) => Some(None),
            // The smallest machine checks run on has 4.
            Some(v) => match v.as_u64().and_then(|n| u32::try_from(n).ok()) {
                Some(n) if n >= 4 => Some(Some(i64::from(n))),
                _ => return Err(Error::BadRequest("ci_vcpus is a whole number from 4, or null (the plan's)".into())),
            },
        };
        // roll's own, by the operator's say: on, off (billed like a customer's, an admin's too),
        // or `null` back to who the account is.
        let internal = match o.get("internal") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::Bool(b)) => Some(Some(*b)),
            Some(_) => {
                return Err(Error::BadRequest(
                    "internal is true, false or null (who the account is)".into(),
                ));
            }
        };
        // What it owes is settled some other way, or let go.
        let forgive = match o.get("unpaid") {
            None => false,
            Some(Value::Bool(false)) => true,
            Some(_) => return Err(Error::BadRequest("unpaid can only be set to false".into())),
        };
        let now = self.now();
        self.db.write(|c| {
            store::ensure(c, account, now)?;
            if forgive {
                store::forgive(c, account, now)?;
            }
            if let Some(p) = &plan {
                c.execute(
                    "UPDATE billing_accounts SET plan = ? WHERE id = ?",
                    code_sql::params![p, account],
                )?;
            }
            for (col, v) in [
                ("price_nanos", price),
                ("included_nanos", included),
                ("cap_nanos", cap),
            ] {
                if let Some(v) = v {
                    c.execute(
                        &format!("UPDATE billing_accounts SET {col} = ? WHERE id = ?"),
                        code_sql::params![v, account],
                    )?;
                }
            }
            if let Some(q) = &quotas {
                c.execute(
                    "UPDATE billing_accounts SET quotas = ? WHERE id = ?",
                    code_sql::params![q, account],
                )?;
            }
            if let Some(b) = big {
                c.execute(
                    "UPDATE billing_accounts SET big_vms = ? WHERE id = ?",
                    code_sql::params![b as i64, account],
                )?;
            }
            if let Some(v) = ci_vcpus {
                c.execute(
                    "UPDATE billing_accounts SET ci_vcpus = ? WHERE id = ?",
                    code_sql::params![v, account],
                )?;
            }
            if let Some(i) = internal {
                c.execute(
                    "UPDATE billing_accounts SET internal = ? WHERE id = ?",
                    code_sql::params![i.map(i64::from), account],
                )?;
            }
            c.execute(
                "UPDATE billing_accounts SET updated_at = ? WHERE id = ?",
                code_sql::params![now, account],
            )?;
            Ok::<_, Error>(())
        })?;
        if let Some(i) = internal {
            tracing::info!(account, internal = ?i, "billing: the operator set whether an account is roll's own");
        }
        self.sync_with_paid(account).await;
        self.summary(account)
    }

    /// roll's own account is never charged: nothing to buy, no cap to set.
    fn not_internal(&self, account: &str, what: &str) -> Result<()> {
        match self.terms(&self.account_or_free(account)?).internal {
            Some(_) => Err(Error::Conflict(format!(
                "{account} is roll's own (internal): it's free and never charged, so it {what}"
            ))),
            None => Ok(()),
        }
    }

    fn customer(&self, account: &str) -> Result<Option<store::AccountRow>> {
        Ok(self.db.read(|c| store::account(c, account))?)
    }

    /// The account's Stripe customer, made once.
    async fn customer_for(&self, account: &str) -> Result<String> {
        if let Some(c) = self.customer(account)?.and_then(|a| a.stripe_customer) {
            return Ok(c);
        }
        let made = self
            .cfg
            .stripe
            .api
            .create_customer(account, &format!("roll-customer-{account}"))
            .await
            .map_err(|e| Error::Upstream(e.0))?;
        let now = self.now();
        self.db.write(|c| {
            store::ensure(c, account, now)?;
            c.execute("UPDATE billing_accounts SET stripe_customer = ?, updated_at = ? WHERE id = ? AND stripe_customer IS NULL", code_sql::params![made, now, account])?;
            Ok::<_, Error>(())
        })?;
        // Another request may have set one first: that one is the account's.
        Ok(self
            .customer(account)?
            .and_then(|a| a.stripe_customer)
            .unwrap_or(made))
    }

    /// Where the dashboard shows an account's billing.
    pub fn page(&self, account: &str, org_name: Option<&str>) -> String {
        match (kind_of(account), org_name) {
            ("org", Some(n)) => format!("{}/dashboard/orgs/{n}/billing", self.cfg.web_url),
            _ => format!("{}/dashboard/settings/billing", self.cfg.web_url),
        }
    }

    /// A Stripe Checkout session for a paid plan's subscription: its URL.
    pub async fn checkout(&self, account: &str, plan: &str, page: &str) -> Result<Value> {
        self.pays_itself(account, "it's on that one's plan")?;
        self.not_internal(account, "has no plan to buy")?;
        let p = self
            .cfg
            .plans
            .get(plan)
            .filter(|p| p.checkout)
            .ok_or_else(|| {
                Error::BadRequest(format!(
                    "{plan} isn't a plan to buy here (pro, team or scale)"
                ))
            })?;
        let price = self.cfg.stripe.prices.get(&p.id).cloned().ok_or_else(|| {
            Error::Conflict(format!(
                "{} has no Stripe price on this roll (ROLL_STRIPE_PRICE_{})",
                p.id,
                p.id.to_uppercase()
            ))
        })?;
        let had = self.customer(account)?;
        if had.as_ref().is_some_and(|a| a.stripe_subscription.is_some()) {
            return Err(Error::Conflict(
                "this account has a subscription: change its plan in the billing portal".into(),
            ));
        }
        if had.is_some_and(|a| a.past_due_since.is_some()) {
            return Err(Error::Conflict("this account has an unpaid invoice: pay it in the billing portal first".into()));
        }
        let now = self.now();
        let month = period_of(now);
        let (Some(began), Some(renews)) = (period_start_ms(&month), period_start_ms(&next_period(&month))) else {
            return Err(Error::Conflict("the date is out of range".into()));
        };
        let left = renews - now;
        if left < CHECKOUT_LEAST_MS {
            return Err(Error::Conflict(format!("plans start on the 1st, and that's {} minutes away: buy it then", left / 60_000 + 1)));
        }
        let first = (p.price_nanos as i128 * left as i128 / (renews - began) as i128) as Nanos;
        let starts_then = first < LEAST_FIRST;
        let dollars = |n: Nanos| format!("${}", n / money::NANOS_PER_USD);
        let note = format!(
            "{} Usage past what you paid for is charged to the same payment method each time it reaches {}, up to your spend cap.",
            if starts_then {
                format!("{} starts on the 1st of next month.", p.name)
            } else {
                format!("Today you pay for the days left of this month, and then {} on the 1st of each month. What you pay comes with as much usage.", dollars(p.price_nanos))
            },
            dollars(p.price_nanos.min(self.cfg.charge_at_most)),
        );
        let customer = self.customer_for(account).await?;
        let url = self
            .cfg
            .stripe
            .api
            .checkout(&stripe::Checkout {
                customer,
                price,
                account: account.into(),
                success_url: format!("{page}?checkout=done"),
                cancel_url: page.to_string(),
                terms_url: format!("{}/legal/terms", self.cfg.web_url),
                renews: renews / 1000,
                starts_then,
                // The page can't outlive the month its first payment is worked out for.
                expires: (left < DAY_MS).then(|| renews / 1000 - 10),
                note,
            })
            .await
            .map_err(|e| Error::Upstream(e.0))?;
        Ok(json!({ "url": url }))
    }

    /// A Stripe billing portal session (payment methods, invoices, plan changes): its URL.
    pub async fn portal(&self, account: &str, page: &str) -> Result<Value> {
        // roll's own opens the portal only for a customer it had before (to cancel what it paid).
        if self
            .customer(account)?
            .and_then(|a| a.stripe_customer)
            .is_none()
        {
            self.pays_itself(account, "it has nothing to pay")?;
            self.not_internal(account, "has nothing to pay")?;
        }
        let customer = self.customer_for(account).await?;
        let url = self
            .cfg
            .stripe
            .api
            .portal(&customer, page)
            .await
            .map_err(|e| Error::Upstream(e.0))?;
        Ok(json!({ "url": url }))
    }

    /// Stripe's webhook: checked against its signature (5 minutes' tolerance), applied once per
    /// event id. Subscriptions say which plan an account has, its invoices whether it's paid for.
    pub async fn webhook(&self, signature: Option<&str>, body: &[u8]) -> Result<()> {
        let now = self.now();
        let sig =
            signature.ok_or_else(|| Error::BadRequest("no Stripe-Signature header".into()))?;
        stripe::verify(&self.cfg.stripe.webhook_secret, sig, body, now / 1000)
            .map_err(Error::BadRequest)?;
        let ev: Value = serde_json::from_slice(body)
            .map_err(|_| Error::BadRequest("the event isn't JSON".into()))?;
        let (Some(id), Some(kind)) = (ev["id"].as_str(), ev["type"].as_str()) else {
            return Err(Error::BadRequest("the event has no id or type".into()));
        };
        let obj = &ev["data"]["object"];
        // A dispute names the payment it's about and not whose that was.
        let customer = if kind.starts_with("charge.dispute.") {
            let charge = obj["charge"].as_str().unwrap_or("");
            self.cfg.stripe.api.customer_of(charge).await.map_err(|e| Error::Upstream(e.0))?.unwrap_or_default()
        } else {
            obj["customer"].as_str().unwrap_or("").to_string()
        };
        let touched = self.db.write(|c| {
            if c.execute("INSERT INTO billing_stripe_events (id, type, at) VALUES (?, ?, ?) ON CONFLICT (id) DO NOTHING", code_sql::params![id, kind, now])? == 0 {
                return Ok(None);
            }
            // (An invoice has its subscription's metadata beside its own.)
            let named = [&obj["metadata"], &obj["parent"]["subscription_details"]["metadata"]];
            let by_meta = named.iter().find_map(|m| m["roll_account"].as_str()).filter(|a| machines::check_account(a).is_ok()).map(String::from);
            let account = match by_meta {
                Some(a) => {
                    store::ensure(c, &a, now)?;
                    Some(a)
                }
                None => store::account_by_customer(c, &customer)?.map(|a| a.id),
            };
            let Some(account) = account else { return Ok(None) };
            let did = if kind.starts_with("customer.subscription.") {
                self.subscription_event(c, &account, &customer, kind, obj)?
            } else if kind.starts_with("invoice.") {
                self.invoice_event(c, &account, kind, obj)?
            } else {
                self.dispute_event(c, &account, kind, obj)?
            };
            Ok::<_, Error>(did.then_some(account))
        })?;
        if let Some(a) = touched {
            self.sync_with_paid(&a).await;
        }
        Ok(())
    }

    fn plan_of_price(&self, price: &str) -> Option<String> {
        self.cfg.stripe.prices.iter().find(|(_, v)| v.as_str() == price).map(|(k, _)| k.clone())
    }

    /// Which plan an account has. Whether it's paid for is its invoices' ([`Billing::terms_in`]).
    fn subscription_event(&self, c: &code_sql::Conn<'_>, account: &str, customer: &str, kind: &str, obj: &Value) -> Result<bool> {
        let now = self.now();
        let a = store::account(c, account)?.unwrap_or_default();
        let sub = obj["id"].as_str().unwrap_or("");
        // Stripe's events come in any order: one of a subscription that already ended says nothing
        // new.
        if a.ended_subscription.as_deref() == Some(sub) {
            return Ok(false);
        }
        let another = a.stripe_subscription.as_deref().is_some_and(|s| s != sub);
        let status = if kind == "customer.subscription.deleted" { "canceled" } else { obj["status"].as_str().unwrap_or("") };
        let plan = obj["items"]["data"][0]["price"]["id"].as_str().and_then(|p| self.plan_of_price(p));
        let pays_with = obj["default_payment_method"].as_str();
        match (status, plan) {
            ("active" | "trialing" | "past_due" | "unpaid", Some(p)) => {
                if another {
                    tracing::error!(account, subscription = sub, had = a.stripe_subscription, "billing: an account has two subscriptions: cancel and refund one in Stripe");
                }
                c.execute(
                    "UPDATE billing_accounts SET plan = ?, stripe_subscription = ?, stripe_customer = COALESCE(stripe_customer, ?), payment_method = ?, updated_at = ? WHERE id = ?",
                    code_sql::params![p, sub, customer, pays_with, now, account],
                )?;
            }
            ("active" | "trialing" | "past_due" | "unpaid", None) => {
                tracing::error!(account, subscription = sub, "billing: a subscription to a price that is no plan's (ROLL_STRIPE_PRICE_*)");
            }
            // The account's plan is another subscription's: this one's end isn't its.
            _ if another => {}
            ("canceled" | "incomplete_expired", _) => {
                // The month it ended in stays what was paid for (`terms_in`), and what's used past
                // that is charged to what the plan was paid with.
                c.execute(
                    "UPDATE billing_accounts SET plan = 'free', stripe_subscription = NULL, ended_subscription = ?, payment_method = COALESCE(?, payment_method), updated_at = ? WHERE id = ?",
                    code_sql::params![sub, pays_with, now, account],
                )?;
            }
            _ => {}
        }
        Ok(true)
    }

    /// An invoice was paid, wasn't, or was called off: a plan's says what its month comes with, and
    /// one that isn't paid, usage's too, puts the account on `free`'s limits.
    fn invoice_event(&self, c: &code_sql::Conn<'_>, account: &str, kind: &str, obj: &Value) -> Result<bool> {
        let now = self.now();
        let why = obj["billing_reason"].as_str().unwrap_or("");
        let state = match kind {
            "invoice.paid" => "paid",
            // A first payment that fails buys nothing, so nothing is owed.
            "invoice.payment_failed" if why != "subscription_create" => "failed",
            "invoice.voided" => "void",
            _ => return Ok(false),
        };
        let Some(id) = obj["id"].as_str() else { return Ok(false) };
        let made = obj["created"].as_i64().map_or(now, |s| s.saturating_mul(1000));
        let of_plan = why.starts_with("subscription");
        // A change of plan has a line for each: what's given back of the old one, and the new one.
        let plan = obj["lines"]["data"].as_array().into_iter().flatten().filter(|_| of_plan).max_by_key(|l| l["amount"].as_i64()).and_then(|l| {
            self.plan_of_price(l["pricing"]["price_details"]["price"].as_str()?)
        });
        let plan_nanos = if of_plan { obj["total_excluding_tax"].as_i64().or(obj["total"].as_i64()).unwrap_or(0).saturating_mul(money::NANOS_PER_CENT) } else { 0 };
        let named = obj["metadata"]["roll_period"].as_str().filter(|p| parse_period(p).is_some());
        let period = named.map_or_else(|| period_of(made), String::from);
        store::invoice(c, &store::Invoice { id, account, period: &period, plan: plan.as_deref(), plan_nanos, state }, now)?;
        if state == "paid" && obj["amount_paid"].as_i64().unwrap_or(0) > 0 {
            // A paid invoice earns big VMs (docs/billing.md, "Big VMs").
            c.execute("UPDATE billing_accounts SET big_vms = 1 WHERE id = ?", code_sql::params![account])?;
        }
        Ok(true)
    }

    /// Someone took a payment back through their bank: it's owed again, unless the bank decides it
    /// was due. (A `warning_…` is a question, with no money moved.)
    fn dispute_event(&self, c: &code_sql::Conn<'_>, account: &str, kind: &str, obj: &Value) -> Result<bool> {
        let now = self.now();
        let status = obj["status"].as_str().unwrap_or("");
        let state = match kind {
            _ if status.starts_with("warning_") => return Ok(false),
            "charge.dispute.created" => "failed",
            "charge.dispute.closed" if status == "won" => "void",
            _ => return Ok(false),
        };
        let Some(id) = obj["id"].as_str() else { return Ok(false) };
        tracing::warn!(account, dispute = id, status, "billing: a payment is disputed");
        store::invoice(c, &store::Invoice { id, account, period: &period_of(now), plan: None, plan_nanos: 0, state }, now)?;
        Ok(true)
    }
}

/// The overage charged, in whole cents: none on a plan that stops at its included usage, nor on
/// roll's own.
fn due_cents(t: &Terms, overage: Nanos) -> i64 {
    if t.plan.cap == CapDefault::Included || t.internal.is_some() {
        0
    } else {
        to_cents(overage)
    }
}

/// Previous periods, for tests and the CLI's default.
pub fn last_period(now: i64) -> String {
    previous_period(&period_of(now))
}
