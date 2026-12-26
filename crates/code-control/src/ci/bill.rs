//! What roll CI's runs cost their owners, and how roll billing hears of it (docs/billing.md, "CI
//! prices"). A run is charged at roll's list price ([`roll_billing::ci`]) for its size and the time
//! it prepared and ran; what its machine cost roll is kept beside it and never shown.
//!
//! - A charged run adds its time to its repo's block ([`roll_billing::ci::BLOCK_MS`]) in the write
//!   that finishes its record: a busy repo ends thousands of runs a minute and still makes one row
//!   in ten minutes.
//! - [`CiFeed`] hands roll billing the blocks once they're closed. A block's time is read inside
//!   the write, so one that closed [`GRACE_MS`] ago takes nothing more.
//! - Before a head's checks run on roll's machines, [`Code::ci_refused`] asks whether the account
//!   may: its spend cap, and the free plan's minutes.

use super::runs::{Charge, Free, UsageAdd};
use crate::Code;
use async_trait::async_trait;
use code_sql::{Conn, Value, params};
use roll_billing::ci::{BLOCK_MS, Block};
use roll_billing::{Feed, FeedPage};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// How long after a block closes it may still be written: a write that waits longer than this for
/// the database has failed.
const GRACE_MS: i64 = 120_000;
/// Blocks kept after they closed, for looking into a bill.
const KEEP_MS: i64 = 40 * 86_400_000;
const PAGE: i64 = 1000;
/// How long an answer about an account stands: a busy project asks hundreds of times a second.
const ANSWER: Duration = Duration::from_secs(10);

/// A run's time at its size: what it's worth, and what its machine cost roll.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Metered {
    ms: i64,
    millicpus: i64,
    cost: i64,
}

impl Metered {
    pub(crate) fn of(b: &crate::Billing, had: Duration) -> Metered {
        let provider = b.billed(had).as_millis() as i64;
        Metered { ms: had.as_millis() as i64, millicpus: b.millicpus, cost: crate::pricing::over(b.hourly_cost, provider) }
    }

    /// The owner's to pay.
    pub(crate) fn owners(self) -> Charge {
        Charge { billed_ms: self.ms, millicpus: self.millicpus, cost: self.cost, price: roll_billing::ci::price(self.millicpus, self.ms), to: "owner", free: None }
    }

    /// roll's to pay, and why.
    pub(crate) fn rolls(self, kind: Free, why: &str) -> Charge {
        Charge { billed_ms: self.ms, millicpus: self.millicpus, cost: self.cost, price: 0, to: "roll", free: Some((kind, why.into())) }
    }
}

/// Add charged runs' time to their repos' blocks, in the write that finishes the runs: each an
/// owner, a repo, its name, and thousandths of a vCPU by milliseconds.
pub(crate) fn add<'a>(c: &Conn<'_>, runs: impl IntoIterator<Item = (&'a str, &'a str, &'a str, i64)>) -> code_sql::Result<()> {
    let at = code_sql::now_ms();
    let at = at - at.rem_euclid(BLOCK_MS);
    let rows: Vec<[Value; 5]> = runs
        .into_iter()
        .filter(|r| r.3 > 0)
        .map(|(owner, repo, name, n)| [Value::Int(at), Value::Text(owner.into()), Value::Text(repo.into()), Value::Text(name.into()), Value::Int(n)])
        .collect();
    if !rows.is_empty() {
        c.execute_many(
            "INSERT INTO ci_blocks (at_ms, owner_id, repo_id, repo_name, millicpu_ms) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (at_ms, owner_id, repo_id) DO UPDATE SET millicpu_ms = ci_blocks.millicpu_ms + excluded.millicpu_ms, repo_name = excluded.repo_name",
            rows.iter(),
        )?;
    }
    Ok(())
}

/// The closed blocks, as roll billing reads them.
pub struct CiFeed(pub Weak<Code>);

impl CiFeed {
    /// The closed blocks after `after`, oldest first.
    fn read(code: &Code, after: &str, now: i64) -> Result<FeedPage, String> {
        let (at, owner, repo) = cursor(after)?;
        let rows: Vec<(i64, String, String, String, i64)> = code
            .db
            .sql()
            .query(
                "SELECT at_ms, owner_id, repo_id, repo_name, millicpu_ms FROM ci_blocks \
                 WHERE at_ms <= ? AND (at_ms > ? OR (at_ms = ? AND (owner_id > ? OR (owner_id = ? AND repo_id > ?)))) ORDER BY at_ms, owner_id, repo_id LIMIT ?",
                params![now - BLOCK_MS - GRACE_MS, at, at, owner, owner, repo, PAGE],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .map_err(|e| e.to_string())?;
        let next = rows.last().map_or_else(|| after.to_string(), |(at, owner, repo, ..)| format!("{at} {owner} {repo}"));
        let more = rows.len() as i64 == PAGE;
        let mut items = Vec::with_capacity(rows.len());
        for (at_ms, owner_id, repo_id, repo_name, millicpu_ms) in rows {
            let account = code.sandbox_account(&owner_id, None)?;
            items.push(Block { account, owner_id, repo_id, repo_name, at_ms, millicpu_ms }.usage());
        }
        Ok(FeedPage { items, next, more })
    }
}

fn cursor(after: &str) -> Result<(i64, &str, &str), String> {
    if after.is_empty() {
        return Ok((-1, "", ""));
    }
    let mut p = after.splitn(3, ' ');
    match (p.next().and_then(|n| n.parse().ok()), p.next(), p.next()) {
        (Some(at), Some(owner), Some(repo)) => Ok((at, owner, repo)),
        _ => Err(format!("CI's billing cursor {after:?} isn't one of its own")),
    }
}

#[async_trait]
impl Feed for CiFeed {
    fn product(&self) -> &'static str {
        roll_billing::ci::PRODUCT
    }

    async fn page(&self, after: &str) -> Result<FeedPage, String> {
        let Some(code) = self.0.upgrade() else { return Err("roll code is stopping".into()) };
        let after = after.to_string();
        tokio::task::spawn_blocking(move || CiFeed::read(&code, &after, code_sql::now_ms())).await.map_err(|e| e.to_string())?
    }
}

/// Why an account's checks don't run on roll's machines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The plan's free minutes are used up and it charges for no more.
    Minutes,
    SpendCap,
}

impl Refused {
    /// As the check says it.
    pub fn says(self) -> &'static str {
        match self {
            Refused::Minutes => "this month's free CI minutes are used up. It runs again next month, or as soon as the plan is changed",
            Refused::SpendCap => "this month's spend cap is reached. It runs again once the cap is raised, or next month",
        }
    }
}

/// Accounts asked about lately, and what roll billing said.
#[derive(Default)]
pub(crate) struct Answers(parking_lot::Mutex<std::collections::HashMap<String, (Instant, Option<Refused>)>>);

impl Code {
    /// Who pays for a repo's runs, for the write that finishes one.
    pub(crate) fn ci_usage_of<'a>(&self, owner_id: &'a str, repo_name: &'a str) -> UsageAdd<'a> {
        UsageAdd { owner_id, repo_name, billed: self.roll_billing().is_some() }
    }

    /// roll billing pulls what roll CI's runs come to.
    pub fn ci_feed(self: &Arc<Self>) -> Arc<dyn Feed> {
        Arc::new(CiFeed(Arc::downgrade(self)))
    }

    /// Whether `owner_id`'s checks are refused on roll's machines now. An answer stands for
    /// [`ANSWER`]; when roll billing can't be asked, checks run.
    pub fn ci_refused(&self, owner_id: &str) -> Option<Refused> {
        let billing = self.roll_billing()?;
        if let Some((at, said)) = self.ci_answers.0.lock().get(owner_id)
            && at.elapsed() < ANSWER
        {
            return *said;
        }
        let said = match self.sandbox_account(owner_id, None).map(|a| billing.check_ci(&a, self.ci_unreported(owner_id))) {
            Ok(Ok(())) => None,
            Ok(Err(roll_billing::Error::CiMinutes(_))) => Some(Refused::Minutes),
            Ok(Err(roll_billing::Error::SpendCap(_))) => Some(Refused::SpendCap),
            Ok(Err(e)) => {
                tracing::warn!(owner = owner_id, error = %e, "asking roll billing whether checks may run");
                None
            }
            Err(e) => {
                tracing::warn!(owner = owner_id, error = %e, "finding whose account checks are");
                None
            }
        };
        let mut all = self.ci_answers.0.lock();
        if all.len() > 100_000 {
            all.clear();
        }
        all.insert(owner_id.to_string(), (Instant::now(), said));
        said
    }

    /// What an owner has used that roll billing hasn't read yet, at list price: its last blocks, and
    /// GitHub's jobs that still run.
    pub(super) fn ci_unreported(&self, owner_id: &str) -> i64 {
        let since = code_sql::now_ms() - 2 * BLOCK_MS - GRACE_MS;
        let sum = self.db.sql().query_row("SELECT COALESCE(SUM(millicpu_ms), 0) FROM ci_blocks WHERE owner_id = ? AND at_ms > ?", params![owner_id, since], |r| r.get::<_, i64>(0));
        let running = crate::ci_runners::actions::store::unbilled(self.db.sql(), owner_id).unwrap_or(0);
        roll_billing::ci::price(sum.unwrap_or(0).saturating_add(running.saturating_mul(1000)), 1)
    }

    /// Blocks long since billed go.
    pub(crate) fn ci_prune_blocks(&self) {
        if let Err(e) = self.db.sql().execute("DELETE FROM ci_blocks WHERE at_ms < ?", [code_sql::now_ms() - KEEP_MS]) {
            tracing::warn!(error = %e, "pruning CI's billed blocks");
        }
    }
}
