//! Billing's tables (docs/billing.md, "Tables"): on one node `billing.db`, in a cluster the system
//! database's `billing` schema. Every read-then-write is one `code_sql` write, and write closures
//! touch only the database.

use crate::money::{Nanos, Rate};
use crate::{Error, Usage};
use code_sql::{Conn, OptionalExtension, params};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS billing_accounts (
    id TEXT PRIMARY KEY,
    plan TEXT NOT NULL DEFAULT 'free',
    price_nanos INTEGER,
    included_nanos INTEGER,
    quotas TEXT,
    cap_nanos INTEGER,
    big_vms INTEGER NOT NULL DEFAULT 0,
    ci_vcpus INTEGER,
    stripe_customer TEXT,
    stripe_subscription TEXT,
    past_due_since INTEGER,
    fell_back INTEGER NOT NULL DEFAULT 0,
    suspended INTEGER NOT NULL DEFAULT 0,
    pushed TEXT,
    internal INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS billing_accounts_customer ON billing_accounts (stripe_customer);
CREATE TABLE IF NOT EXISTS billing_usage (
    key TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    period TEXT NOT NULL,
    product TEXT NOT NULL,
    resource TEXT NOT NULL,
    description TEXT NOT NULL,
    quantity REAL NOT NULL,
    unit TEXT NOT NULL,
    amount_nanos INTEGER NOT NULL,
    at_ms INTEGER NOT NULL,
    asleep_gb_ms INTEGER NOT NULL DEFAULT 0,
    org TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS billing_usage_account ON billing_usage (account, period);
CREATE INDEX IF NOT EXISTS billing_usage_period ON billing_usage (period);
CREATE TABLE IF NOT EXISTS billing_floors (
    key TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    period TEXT NOT NULL,
    product TEXT NOT NULL,
    resource TEXT NOT NULL,
    description TEXT NOT NULL,
    quantity INTEGER NOT NULL,
    minimum INTEGER NOT NULL,
    rate_num INTEGER NOT NULL,
    rate_den INTEGER NOT NULL,
    org TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS billing_floors_account ON billing_floors (account, period);
CREATE TABLE IF NOT EXISTS billing_cursors (
    product TEXT PRIMARY KEY,
    cursor TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS billing_meters (
    key TEXT PRIMARY KEY,
    quantity REAL NOT NULL,
    amount_nanos INTEGER NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS billing_meters_at ON billing_meters (at);
CREATE TABLE IF NOT EXISTS billing_stripe_events (
    id TEXT PRIMARY KEY,
    type TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS billing_settled (
    account TEXT NOT NULL,
    period TEXT NOT NULL,
    plan TEXT NOT NULL,
    price_nanos INTEGER NOT NULL,
    included_nanos INTEGER NOT NULL,
    cap_nanos INTEGER,
    overage_nanos INTEGER NOT NULL,
    due_cents INTEGER NOT NULL,
    state TEXT NOT NULL,
    at INTEGER NOT NULL,
    ci_free_nanos INTEGER,
    asleep_free_gb INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account, period)
);
CREATE TABLE IF NOT EXISTS billing_invoices (
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    period TEXT NOT NULL,
    plan TEXT,
    plan_nanos INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS billing_invoices_account ON billing_invoices (account, period);
CREATE TABLE IF NOT EXISTS billing_charges (
    account TEXT NOT NULL,
    period TEXT NOT NULL,
    n INTEGER NOT NULL,
    cents INTEGER NOT NULL,
    payment_method TEXT,
    state TEXT NOT NULL,
    invoice TEXT,
    at INTEGER NOT NULL,
    PRIMARY KEY (account, period, n)
);
CREATE INDEX IF NOT EXISTS billing_charges_state ON billing_charges (state);
"#;

#[derive(Clone, Debug, Default)]
pub struct AccountRow {
    pub id: String,
    pub plan: String,
    pub price_nanos: Option<Nanos>,
    pub included_nanos: Option<Nanos>,
    pub quotas: Option<String>,
    pub cap_nanos: Option<Nanos>,
    pub big_vms: bool,
    /// vCPUs its checks may use at once, when the operator set its own.
    pub ci_vcpus: Option<i64>,
    pub stripe_customer: Option<String>,
    pub stripe_subscription: Option<String>,
    pub past_due_since: Option<i64>,
    pub fell_back: bool,
    pub suspended: bool,
    pub pushed: Option<String>,
    /// The operator's mark: roll's own (on), a customer's whoever it is (off), or `None`: who
    /// the account is decides (`Billing::internal`).
    pub internal: Option<bool>,
    pub created_at: i64,
    /// The subscription that ended last: an event of it that comes late changes nothing.
    pub ended_subscription: Option<String>,
    /// Stripe's id of what the subscription is (or was) paid with (`pm_…`): usage is charged to it.
    /// None once the customer chose another in Stripe's portal: that one is the customer's default.
    pub payment_method: Option<String>,
    /// Whose free month it is (`Directory::maker`): kept, so an org that was deleted still counts.
    pub person: Option<String>,
}

impl AccountRow {
    /// Whether there's something to charge for what it uses past its plan.
    pub fn pays(&self) -> bool {
        self.stripe_customer.is_some() && (self.stripe_subscription.is_some() || self.ended_subscription.is_some())
    }
}

const ACCOUNT_COLS: &str = "id, plan, price_nanos, included_nanos, quotas, cap_nanos, big_vms, stripe_customer, stripe_subscription, past_due_since, fell_back, suspended, pushed, created_at, internal, ci_vcpus, ended_subscription, payment_method, person";

fn account_row(r: &code_sql::Row<'_>) -> code_sql::Result<AccountRow> {
    Ok(AccountRow {
        id: r.get(0)?,
        plan: r.get(1)?,
        price_nanos: r.get(2)?,
        included_nanos: r.get(3)?,
        quotas: r.get(4)?,
        cap_nanos: r.get(5)?,
        big_vms: r.get::<_, i64>(6)? != 0,
        stripe_customer: r.get(7)?,
        stripe_subscription: r.get(8)?,
        past_due_since: r.get(9)?,
        fell_back: r.get::<_, i64>(10)? != 0,
        suspended: r.get::<_, i64>(11)? != 0,
        pushed: r.get(12)?,
        created_at: r.get(13)?,
        internal: r.get::<_, Option<i64>>(14)?.map(|i| i != 0),
        ci_vcpus: r.get(15)?,
        ended_subscription: r.get(16)?,
        payment_method: r.get(17)?,
        person: r.get(18)?,
    })
}

pub fn account(c: &Conn<'_>, id: &str) -> code_sql::Result<Option<AccountRow>> {
    c.query_row(
        &format!("SELECT {ACCOUNT_COLS} FROM billing_accounts WHERE id = ?"),
        params![id],
        account_row,
    )
    .optional()
}

pub fn account_by_customer(c: &Conn<'_>, customer: &str) -> code_sql::Result<Option<AccountRow>> {
    c.query_row(
        &format!("SELECT {ACCOUNT_COLS} FROM billing_accounts WHERE stripe_customer = ?"),
        params![customer],
        account_row,
    )
    .optional()
}

pub fn accounts(c: &Conn<'_>) -> code_sql::Result<Vec<AccountRow>> {
    c.query(
        &format!("SELECT {ACCOUNT_COLS} FROM billing_accounts ORDER BY id"),
        (),
        account_row,
    )
}

/// Makes the account's row (on `free`) unless it has one: whether it was made.
pub fn ensure(c: &Conn<'_>, id: &str, now: i64) -> code_sql::Result<bool> {
    Ok(c.execute("INSERT INTO billing_accounts (id, created_at, updated_at) VALUES (?, ?, ?) ON CONFLICT (id) DO NOTHING", params![id, now, now])? == 1)
}

/// The other accounts on `free` whose use comes out of `person`'s free month: theirs and the orgs they
/// made, deleted ones too. One that paid for a plan this month, owes, or has terms of its own isn't.
pub fn free_with(c: &Conn<'_>, person: &str, but: &str, period: &str) -> code_sql::Result<Vec<String>> {
    c.query(
        "SELECT a.id FROM billing_accounts a WHERE a.person = ? AND a.id <> ? AND a.plan = 'free' AND a.past_due_since IS NULL AND a.included_nanos IS NULL AND COALESCE(a.internal, 0) = 0
         AND NOT EXISTS (SELECT 1 FROM billing_invoices i WHERE i.account = a.id AND i.period = ? AND i.state = 'paid' AND i.plan_nanos <> 0) ORDER BY a.id",
        params![person, but, period],
        |r| r.get(0),
    )
}

/// What a plan gives free in a month: GB of sleeping disk, and CI time at list price.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Free {
    pub asleep_gb: u32,
    pub ci: Nanos,
}

pub fn settled(c: &Conn<'_>, account: &str, period: &str) -> code_sql::Result<Option<Settled>> {
    c.query_row(
        "SELECT plan, price_nanos, included_nanos, cap_nanos, overage_nanos, due_cents, state, asleep_free_gb, ci_free_nanos FROM billing_settled WHERE account = ? AND period = ?",
        params![account, period],
        |r| {
            let free = Free { asleep_gb: r.get::<_, i64>(7)? as u32, ci: r.get::<_, Option<Nanos>>(8)?.unwrap_or(0) };
            Ok(Settled { plan: r.get(0)?, price_nanos: r.get(1)?, included_nanos: r.get(2)?, cap_nanos: r.get(3)?, overage_nanos: r.get(4)?, due_cents: r.get(5)?, state: r.get(6)?, free })
        },
    )
    .optional()
}

#[derive(Clone, Debug)]
pub struct Settled {
    pub plan: String,
    pub price_nanos: Nanos,
    pub included_nanos: Nanos,
    pub cap_nanos: Option<Nanos>,
    pub overage_nanos: Nanos,
    pub due_cents: i64,
    /// `none` (nothing to charge), `manual` (no Stripe customer) or `charged` (`billing_charges`).
    pub state: String,
    /// What its plan gave free.
    pub free: Free,
}

/// A line item and whom it's charged to: its own account, or the org that paid for that one when it
/// was used (docs/orgs.md, "Affiliated organisations").
pub struct Item<'a> {
    pub usage: &'a Usage,
    pub account: String,
    /// The org that used it, when another pays; else empty.
    pub org: &'a str,
}

/// Records line items, each once (by key): usage for a period already settled goes on `open`,
/// the period in progress, marked late. With `adds`, an item adds to what its key already has: a
/// feed's whose cursor counts each once. The accounts it made rows for.
pub fn record(c: &Conn<'_>, items: &[Item<'_>], adds: bool, open: &str, now: i64) -> Result<Vec<String>, Error> {
    let mut made = Vec::new();
    for Item { usage: u, account, org } in items {
        u.check()?;
        // roll's own (the operator's namespace, account `roll`) and machines from before accounts
        // (`default`) aren't billed: no account, no line items.
        if crate::kind_of(&u.account) == "other" {
            continue;
        }
        // The one that used it has a row too: its machines are held to who pays by it.
        for a in [account, &u.account] {
            if ensure(c, a, now)? {
                made.push(a.clone());
            }
        }
        let mut period = crate::period_of(u.at_ms);
        let (mut key, mut description) = (u.key.clone(), u.description.clone());
        if adds && !org.is_empty() {
            // (Who pays may change within the day.)
            key = format!("{key}:{account}");
        }
        if period.as_str() < open && settled(c, account, &period)?.is_some() {
            period = open.to_string();
            description.push_str(" (late)");
            if adds {
                // (Never onto a row of the month that's settled.)
                key.push_str(":late");
            }
        }
        let again = if adds {
            "DO UPDATE SET quantity = billing_usage.quantity + excluded.quantity, amount_nanos = billing_usage.amount_nanos + excluded.amount_nanos, asleep_gb_ms = billing_usage.asleep_gb_ms + excluded.asleep_gb_ms"
        } else {
            "DO NOTHING"
        };
        let n = c.execute(
            &format!("INSERT INTO billing_usage (key, account, period, product, resource, description, quantity, unit, amount_nanos, at_ms, asleep_gb_ms, org) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (key) {again}"),
            params![key, account, period, u.product, u.resource, description, u.quantity, u.unit, u.amount_nanos, u.at_ms, u.asleep_gb_ms, org],
        )?;
        if let (1, Some(f)) = (n, &u.floor) {
            // A minimum already settled stays as it was charged.
            let held: Option<String> = c
                .query_row(
                    "SELECT period FROM billing_floors WHERE key = ?",
                    params![f.key],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(p) = held
                && settled(c, account, &p)?.is_some()
            {
                continue;
            }
            c.execute(
                "INSERT INTO billing_floors (key, account, period, product, resource, description, quantity, minimum, rate_num, rate_den, org) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (key) DO UPDATE SET quantity = billing_floors.quantity + excluded.quantity",
                params![f.key, account, period, u.product, u.resource, f.description, f.quantity, f.minimum, f.rate.num, f.rate.den, org],
            )?;
        }
    }
    Ok(made)
}

/// One line of a statement.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub product: String,
    pub resource: String,
    pub description: String,
    pub quantity: f64,
    pub unit: String,
    pub amount_nanos: Nanos,
    /// What's free of it, already off `amount_nanos` (sleeping disk within the plan's).
    pub free_nanos: Nanos,
    /// The org that used it, when this account pays for another's; else empty.
    pub org: String,
}

/// A period's lines: usage summed per product, resource and description, less the plan's free
/// sleeping disk, then each minimum still owed (a floor whose quantity is under its minimum: the
/// rest of it, priced once), then the CI minutes that were free, as a line that takes them off (one
/// for each org that used some, by its share).
pub fn lines(c: &Conn<'_>, account: &str, period: &str, free: Free) -> code_sql::Result<Vec<Line>> {
    lines_of(c, &[account], period, free)
}

/// [`lines`] of several accounts that have what's free between them.
fn lines_of(c: &Conn<'_>, accounts: &[&str], period: &str, free: Free) -> code_sql::Result<Vec<Line>> {
    let (any, of) = (marks(accounts), [accounts, &[period]].concat());
    let rows: Vec<(Line, i64)> = c.query(
        &format!(
            "SELECT product, resource, description, unit, SUM(quantity), SUM(amount_nanos), SUM(asleep_gb_ms), org FROM billing_usage WHERE account IN ({any}) AND period = ?
             GROUP BY product, resource, description, unit, org ORDER BY product, resource, description, org"
        ),
        &of,
        |r| Ok((Line { product: r.get(0)?, resource: r.get(1)?, description: r.get(2)?, unit: r.get(3)?, quantity: r.get(4)?, amount_nanos: r.get(5)?, free_nanos: 0, org: r.get(7)? }, r.get(6)?)),
    )?;
    let (mut out, asleep): (Vec<Line>, Vec<i64>) = rows.into_iter().unzip();
    free_asleep(&mut out, &asleep, free.asleep_gb, crate::period_ms(period));
    let floors = c.query(
        &format!("SELECT product, resource, description, quantity, minimum, rate_num, rate_den, org FROM billing_floors WHERE account IN ({any}) AND period = ? AND quantity < minimum ORDER BY key"),
        &of,
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?, Rate { num: r.get(5)?, den: r.get(6)? }, r.get::<_, String>(7)?)),
    )?;
    for (product, resource, description, quantity, minimum, rate, org) in floors {
        let short = minimum - quantity;
        out.push(Line {
            product,
            resource,
            description,
            quantity: short as f64 / 3_600_000.0,
            unit: "hours".into(),
            amount_nanos: rate.amount(short),
            free_nanos: 0,
            org,
        });
    }
    let mut by_org: std::collections::BTreeMap<String, (Nanos, f64)> = std::collections::BTreeMap::new();
    for l in out.iter().filter(|l| l.product == crate::ci::PRODUCT) {
        let (used, minutes) = by_org.entry(l.org.clone()).or_default();
        *used += l.amount_nanos;
        *minutes += l.quantity;
    }
    let all: Nanos = by_org.values().map(|(used, _)| used).sum();
    let ci = all.min(free.ci);
    // Cut from the running total, so the orgs' parts add up to what's free.
    let (mut listed, mut taken) = (0, 0);
    for (org, (used, minutes)) in by_org {
        listed += used;
        let part = (ci as i128 * listed as i128 / all.max(1) as i128) as Nanos - taken;
        taken += part;
        if part > 0 {
            out.push(Line {
                product: crate::ci::PRODUCT.into(),
                resource: String::new(),
                description: "free CI minutes".into(),
                quantity: -minutes * part as f64 / used as f64,
                unit: crate::ci::UNIT.into(),
                amount_nanos: -part,
                free_nanos: 0,
                org,
            });
        }
    }
    Ok(out)
}

/// Takes a month's free sleeping disk off its lines (`asleep`: each one's GB-milliseconds), every
/// sleeping line by the same share. The shares are cut from the running total, so they add up to
/// what's free of the whole, to the nano-dollar.
fn free_asleep(lines: &mut [Line], asleep: &[i64], free_gb: u32, month_ms: i64) {
    let used: i64 = asleep.iter().sum();
    let (mut listed, mut taken) = (0, 0);
    for (l, _) in lines.iter_mut().zip(asleep).filter(|(_, a)| **a > 0) {
        listed += l.amount_nanos;
        let free = crate::machines::asleep_free(listed, used, free_gb, month_ms);
        l.free_nanos = (free - taken).min(l.amount_nanos);
        l.amount_nanos -= l.free_nanos;
        taken += l.free_nanos;
    }
}

/// What the account used on each of the `days` days from `start_ms` (a UTC midnight), at list price
/// less what each month has free (`free`, or what a settled month had), as its
/// statement has it. Hours of a machine are spread over the days they ran on; anything else is its
/// own day's. With `org`, only what that org used of it.
pub fn days(c: &Conn<'_>, account: &str, org: Option<&str>, start_ms: i64, days: usize, free: Free) -> code_sql::Result<Vec<Nanos>> {
    use crate::DAY_MS;
    let mut out = vec![0; days];
    let org = org.unwrap_or("");
    const ORG: &str = "(? = '' OR org = ?)";
    let end_ms = start_ms + days as i64 * DAY_MS;
    // Hours are split at a month's end when they're recorded, so none begins before `start_ms`'s month.
    let first = crate::period_of(start_ms);
    let from = crate::period_start_ms(&first).unwrap_or(start_ms);
    // Each month's sleeping GB-milliseconds, its CI time at list price, and what's free of them.
    let mut months = std::collections::HashMap::new();
    let used: Vec<(String, i64, Nanos)> = c.query(
        "SELECT period, SUM(asleep_gb_ms), SUM(CASE WHEN product = ? THEN amount_nanos ELSE 0 END) FROM billing_usage WHERE account = ? AND period >= ? GROUP BY period",
        params![crate::ci::PRODUCT, account, first],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    for (period, asleep, ci) in used {
        let free = settled(c, account, &period)?.map_or(free, |s| s.free);
        months.insert(period, (asleep, ci, free));
    }
    // Every sleeping item of a month is free by the same share, and so is all its CI time.
    let charged = |period: &str, kind: i64, nanos: Nanos| match months.get(period) {
        Some(&(used, _, free)) if kind == 1 => nanos - crate::machines::asleep_free(nanos, used, free.asleep_gb, crate::period_ms(period)),
        Some(&(_, used, free)) if kind == 2 && used > 0 => nanos - (nanos as i128 * used.min(free.ci) as i128 / used as i128) as Nanos,
        _ => nanos,
    };
    // The many that fit in a day are summed there; only the few over a midnight are read one by one.
    const FITS: &str = "(unit <> 'hours' OR (at_ms % 86400000) + quantity * 3600000.0 <= 86400000.0)";
    const KIND: &str = "CASE WHEN asleep_gb_ms > 0 THEN 1 WHEN product = 'ci' THEN 2 ELSE 0 END";
    let whole: Vec<(i64, String, i64, Nanos)> = c.query(
        &format!("SELECT at_ms / 86400000, period, {KIND}, SUM(amount_nanos) FROM billing_usage WHERE account = ? AND period >= ? AND at_ms >= ? AND at_ms < ? AND {ORG} AND {FITS} GROUP BY at_ms / 86400000, period, {KIND}"),
        params![account, first, start_ms, end_ms, org, org],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    for (day, period, kind, nanos) in whole {
        if let Some(d) = usize::try_from(day - start_ms / DAY_MS).ok().and_then(|i| out.get_mut(i)) {
            *d += charged(&period, kind, nanos);
        }
    }
    let over: Vec<(i64, f64, String, i64, Nanos)> = c.query(
        &format!("SELECT at_ms, quantity, period, asleep_gb_ms, amount_nanos FROM billing_usage WHERE account = ? AND period >= ? AND at_ms >= ? AND at_ms < ? AND {ORG} AND NOT {FITS}"),
        params![account, first, from, end_ms, org, org],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    for (at, hours, period, asleep, nanos) in over {
        let nanos = charged(&period, (asleep > 0) as i64, nanos);
        let ms = (hours * 3_600_000.0).round() as i64;
        // What's used up to a moment, so the days' parts add up to the item exactly.
        let by = |t: i64| (nanos as i128 * (t - at).clamp(0, ms) as i128 / ms.max(1) as i128) as Nanos;
        for (i, d) in out.iter_mut().enumerate() {
            let day = start_ms + i as i64 * DAY_MS;
            *d += by(day + DAY_MS) - by(day);
        }
    }
    Ok(out)
}

fn marks(accounts: &[&str]) -> String {
    vec!["?"; accounts.len()].join(", ")
}

/// The accounts' CI time in a period at list price, before what's free.
pub fn ci_total(c: &Conn<'_>, accounts: &[&str], period: &str) -> code_sql::Result<Nanos> {
    c.query_row(
        &format!("SELECT COALESCE(SUM(amount_nanos), 0) FROM billing_usage WHERE account IN ({}) AND period = ? AND product = ?", marks(accounts)),
        [accounts, &[period, crate::ci::PRODUCT]].concat(),
        |r| r.get(0),
    )
}

pub fn usage_total(c: &Conn<'_>, accounts: &[&str], period: &str, free: Free) -> code_sql::Result<Nanos> {
    Ok(lines_of(c, accounts, period, free)?
        .iter()
        .map(|l| l.amount_nanos)
        .sum())
}

pub fn cursor(c: &Conn<'_>, product: &str) -> code_sql::Result<String> {
    Ok(c.query_row(
        "SELECT cursor FROM billing_cursors WHERE product = ?",
        params![product],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or_default())
}

pub fn set_cursor(c: &Conn<'_>, product: &str, cursor: &str, now: i64) -> code_sql::Result<()> {
    c.execute(
        "INSERT INTO billing_cursors (product, cursor, at) VALUES (?, ?, ?) ON CONFLICT (product) DO UPDATE SET cursor = excluded.cursor, at = excluded.at",
        params![product, cursor, now],
    )?;
    Ok(())
}

/// What a meter said last: its quantity and amount so far.
pub fn meter(c: &Conn<'_>, key: &str) -> code_sql::Result<(f64, Nanos)> {
    Ok(c.query_row("SELECT quantity, amount_nanos FROM billing_meters WHERE key = ?", params![key], |r| Ok((r.get(0)?, r.get(1)?))).optional()?.unwrap_or_default())
}

pub fn set_meter(c: &Conn<'_>, key: &str, quantity: f64, amount: Nanos, now: i64) -> code_sql::Result<()> {
    c.execute(
        "INSERT INTO billing_meters (key, quantity, amount_nanos, at) VALUES (?, ?, ?, ?) ON CONFLICT (key) DO UPDATE SET quantity = excluded.quantity, amount_nanos = excluded.amount_nanos, at = excluded.at",
        params![key, quantity, amount, now],
    )?;
    Ok(())
}

/// Periods before `before` with usage and no settlement yet, per account.
pub fn unsettled(c: &Conn<'_>, before: &str) -> code_sql::Result<Vec<(String, String)>> {
    c.query(
        "SELECT DISTINCT u.account, u.period FROM billing_usage u WHERE u.period < ?
         AND NOT EXISTS (SELECT 1 FROM billing_settled s WHERE s.account = u.account AND s.period = u.period) ORDER BY u.period, u.account",
        params![before],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

/// An invoice of Stripe's (or a disputed payment, `dp_…`), as roll last heard of it.
pub struct Invoice<'a> {
    pub id: &'a str,
    pub account: &'a str,
    /// The month it's for.
    pub period: &'a str,
    /// The plan it pays for, and how much of it that is, without tax: what the month includes.
    pub plan: Option<&'a str>,
    pub plan_nanos: Nanos,
    /// `paid`, `failed` or `void`.
    pub state: &'a str,
}

/// Keeps an invoice, and whether the account owes one. Stripe's events come in any order: one that
/// was paid or voided stays so.
pub fn invoice(c: &Conn<'_>, i: &Invoice<'_>, now: i64) -> code_sql::Result<()> {
    c.execute(
        "INSERT INTO billing_invoices (id, account, period, plan, plan_nanos, state, at) VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT (id) DO UPDATE SET state = excluded.state, plan = COALESCE(excluded.plan, billing_invoices.plan), plan_nanos = excluded.plan_nanos
         WHERE excluded.state <> 'failed' OR billing_invoices.state = 'failed'",
        params![i.id, i.account, i.period, i.plan, i.plan_nanos, i.state, now],
    )?;
    owes(c, i.account, now)
}

/// Brings `past_due_since` in line with the invoices that failed: since the first of them, and not
/// at all without one.
fn owes(c: &Conn<'_>, account: &str, now: i64) -> code_sql::Result<()> {
    let since: Option<i64> = c.query_row("SELECT MIN(at) FROM billing_invoices WHERE account = ? AND state = 'failed'", params![account], |r| r.get(0))?;
    c.execute("UPDATE billing_accounts SET past_due_since = ?, updated_at = ? WHERE id = ?", params![since, now, account])?;
    if since.is_none() {
        c.execute("UPDATE billing_accounts SET fell_back = 0 WHERE id = ?", params![account])?;
    }
    Ok(())
}

/// The operator lets an account off what it owes.
pub fn forgive(c: &Conn<'_>, account: &str, now: i64) -> code_sql::Result<()> {
    c.execute("UPDATE billing_invoices SET state = 'void' WHERE account = ? AND state = 'failed'", params![account])?;
    owes(c, account, now)
}

/// What an account paid for plans in a month, by plan.
pub fn paid(c: &Conn<'_>, account: &str, period: &str) -> code_sql::Result<Vec<(Option<String>, Nanos)>> {
    c.query(
        "SELECT plan, SUM(plan_nanos) FROM billing_invoices WHERE account = ? AND period = ? AND state = 'paid' AND plan_nanos <> 0 GROUP BY plan",
        params![account, period],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

/// Usage past what a month includes that was charged to the account's payment method, in cents:
/// all of it, and what Stripe hasn't taken yet.
pub fn charged(c: &Conn<'_>, account: &str, period: &str) -> code_sql::Result<(i64, i64)> {
    c.query_row(
        "SELECT COALESCE(SUM(cents), 0), COALESCE(SUM(CASE WHEN state = 'pending' THEN cents ELSE 0 END), 0) FROM billing_charges WHERE account = ? AND period = ?",
        params![account, period],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

/// One charge for usage: `n` counts a month's.
#[derive(Clone, Debug)]
pub struct Charge {
    pub account: String,
    pub period: String,
    pub n: i64,
    pub cents: i64,
    /// What the account paid with when it was made: a retry is the same request.
    pub payment_method: Option<String>,
}

/// Adds a month's next charge.
pub fn add_charge(c: &Conn<'_>, a: &AccountRow, period: &str, cents: i64, now: i64) -> code_sql::Result<()> {
    let n: i64 = c.query_row("SELECT COALESCE(MAX(n), 0) + 1 FROM billing_charges WHERE account = ? AND period = ?", params![a.id, period], |r| r.get(0))?;
    c.execute("INSERT INTO billing_charges (account, period, n, cents, payment_method, state, at) VALUES (?, ?, ?, ?, ?, 'pending', ?)", params![a.id, period, n, cents, a.payment_method, now])?;
    Ok(())
}

/// The charges Stripe hasn't been given yet, in order.
pub fn pending_charges(c: &Conn<'_>) -> code_sql::Result<Vec<Charge>> {
    c.query("SELECT account, period, n, cents, payment_method FROM billing_charges WHERE state = 'pending' ORDER BY period, account, n", (), |r| {
        Ok(Charge { account: r.get(0)?, period: r.get(1)?, n: r.get(2)?, cents: r.get(3)?, payment_method: r.get(4)? })
    })
}

pub fn sent_charge(c: &Conn<'_>, ch: &Charge, invoice: &str) -> code_sql::Result<()> {
    c.execute("UPDATE billing_charges SET state = 'sent', invoice = ? WHERE account = ? AND period = ? AND n = ?", params![invoice, ch.account, ch.period, ch.n])?;
    Ok(())
}
