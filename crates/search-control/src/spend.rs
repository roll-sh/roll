//! Spend caps and usage across a person's clusters.
//!
//! A cluster's spend cap (`spend_cap_usd`, off by default) is the most its UTC month may cost as
//! `GET …/usage` prices it. The metering pass of the node that owns a capped cluster (loaded there,
//! or asleep and placed there: [`Control::enforce_spend_caps`]) compares its month so far (one
//! rollup row, `search_usage_months`) with its cap after recording the pass's usage, and records
//! when it reached it (`spend_capped_at`, a compare-and-swap on the cap it judged). Its description
//! then carries why (`search_server::ClusterSpec::spend_capped`), and at the cap:
//!
//! - **Refused** with 429 (`reason_code: spend_cap`), by the node before the cluster wakes: every
//!   request of its clients and of linked clusters; and roll's own in-process requests that are
//!   billable work (`search_server::node::billable`: anything but a delete or a read on
//!   `search_es::rest::reads_only`'s list, so a GET that runs a script or a pipeline is billable):
//!   the console, the per-index routes, migrations and copies (refused up front too, and a copy
//!   under way stops), query suggestions (not built, not woken for), judgment lists from clicks.
//! - **Exempt**: the control plane's own reads on that list (the cluster's page, indices,
//!   mappings, settings, usage, metrics; such a read may wake it, billed as memory until it
//!   sleeps again), deletes (they only lower what it stores), and managing it
//!   ([`Control::call_unbilled`]: keys and browser keys, roles, users, settings, remotes, repositories), changing
//!   the cap included.
//! - **Stopped**: what it's running (cancellable tasks: a by-query run in the background, a
//!   restore) is cancelled and it unloads (always-on ones too), so its own scheduled jobs stop
//!   with it; it isn't woken for its jobs, nor loaded as always-on, until the cap lifts. Up at
//!   its cap all the same (an exempt read below, roll's reseal after a key rotation), its job
//!   scheduler is held by the node (`search_server::Node`, from
//!   `ClusterSpec::spend_capped`): what came due starts when the cap lifts.
//! - A key only a loaded cluster could check is checked against the cluster's own API keys as the
//!   node kept them when the cap unloaded it (`search_server::Node`'s `capped_keys`): one of its
//!   keys gets the 429 and why; anyone else a missing cluster's 401, with no cap, id or amount.
//!
//! Raising or removing the cap (`PATCH …`) lifts it at once; a new month lifts it at the first
//! pass. What a cap can't stop: storage keeps accruing (nothing is deleted), and the month can
//! pass the cap by what one metering interval (60 s) used before the pass saw it. A branch of a
//! capped cluster starts with the cap and a month of its own.

use crate::control::{Control, ControlError, Result, now};
use crate::store::{SearchCluster, UsageTotals};
use crate::Cost;
use serde::Serialize;

/// The largest cap a cluster takes, in US dollars.
pub const MAX_SPEND_CAP_USD: f64 = 1e9;

/// Checks a cap as given: a positive, finite number of US dollars (`None`: no cap).
pub fn check_cap(v: Option<f64>) -> Result<Option<f64>> {
    match v {
        Some(c) if !(c.is_finite() && c > 0.0 && c <= MAX_SPEND_CAP_USD) => {
            Err(ControlError::Invalid(format!("spend_cap_usd: a number of US dollars above 0 and at most {MAX_SPEND_CAP_USD}, or null for no cap")))
        }
        v => Ok(v),
    }
}

/// Why a cluster at its cap refuses work, as clients read it.
pub fn capped_reason(c: &SearchCluster) -> Option<String> {
    c.spend_capped_at?;
    let cap = c.spend_cap_usd.map(|v| format!(" of [{v:.2}] USD")).unwrap_or_default();
    Some(format!(
        "cluster [{}] reached its monthly spend cap{cap}: it takes no requests until the month ends or the cap is raised or removed \
         (its settings at /dashboard/open/search/{}?place=settings&item=limits, or PATCH /v1/search/clusters/{} with spend_cap_usd)",
        c.name, c.id, c.id
    ))
}

/// When `c` reached `cap` this month, given its cost so far (`None`: under it, or no cap).
fn capped_at(c: &SearchCluster, cap: Option<f64>, month_usd: f64, now_s: i64) -> Option<i64> {
    let cap = cap?;
    (month_usd >= cap).then(|| c.spend_capped_at.unwrap_or(now_s))
}

/// One cluster in [`Control::usage_across`]: a live one, or a deleted one (kept for restoring, or
/// purged) that cost something in the window.
#[derive(Serialize)]
pub struct ClusterUsage {
    pub cluster_id: String,
    pub name: String,
    #[serde(flatten)]
    pub totals: UsageTotals,
    pub stored_bytes: i64,
    pub cost: Cost,
    /// This UTC month so far, and the cap (`None`: none).
    pub month_usd: f64,
    pub spend_cap_usd: Option<f64>,
    pub spend_capped_at: Option<i64>,
    /// When it was deleted (Unix seconds): its usage still counts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<i64>,
    /// Its storage is gone for good (it can't be restored).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub purged: bool,
}

/// `GET /v1/search/usage`: each cluster's own, and their sums.
#[derive(Serialize)]
pub struct UsageAcross {
    pub days: i64,
    /// The sums of `clusters`; `None` when the gate narrows `clusters` after this answer is
    /// built (a scoped token's request: its sums would count clusters it may not see), so a
    /// client sums the rows it gets.
    pub total: Option<Total>,
    pub clusters: Vec<ClusterUsage>,
}

#[derive(Serialize, Default)]
pub struct Total {
    pub requests: i64,
    pub request_cpu_seconds: f64,
    pub inference_cpu_seconds: f64,
    pub loaded_gib_hours: f64,
    pub stored_gib_months: f64,
    pub stored_bytes: i64,
    pub cost_usd: f64,
    pub month_usd: f64,
}

/// What [`Control::usage_across`] counts: the clusters a caller sees, live, deleted and purged.
#[derive(Default)]
pub struct Counted {
    pub live: Vec<SearchCluster>,
    pub deleted: Vec<crate::store::DeletedCluster>,
    pub purged: Vec<crate::store::Purged>,
}


impl Control {
    /// Runs a request on `c` that only manages it (keys, roles, users, settings, remotes,
    /// repositories): it runs past the spend cap, as the owner's changes must (nothing it does is
    /// billable work).
    pub(crate) async fn call_unbilled(&self, c: &SearchCluster, req: search_es::EsRequest) -> search_es::EsResponse {
        self.call_any(c, req, true).await
    }

    /// Refuses starting billable work on `c` (a migration, a copy) at its spend cap.
    pub(crate) fn check_not_capped(&self, c: &SearchCluster) -> Result<()> {
        match capped_reason(c) {
            Some(why) => Err(ControlError::Busy(why)),
            None => Ok(()),
        }
    }

    /// Compares `c`'s month so far with its cap now (a `PATCH` that set it: lifted at once by a
    /// cap above this month's cost, reached at once by one below) and applies what changed.
    pub(crate) async fn recheck_spend_cap(&self, c: SearchCluster) -> Result<SearchCluster> {
        Ok(self.judge_spend_cap(c, now()).await?)
    }

    /// Every capped cluster this node judges against its cap (the metering pass's, after its usage
    /// is in the catalog): the one loaded here, or asleep and placed here. Each is one rollup row
    /// and its storage changes ([`crate::store::Store::month_totals`]); another node's clusters are
    /// its own to judge. One that fails is logged and the rest go on.
    pub(crate) async fn enforce_spend_caps(&self) -> anyhow::Result<()> {
        let now_s = now();
        for c in self.store.spend_capped().await? {
            // `loaded_on` is best effort: a node that died with it loaded leaves it set, so one
            // that names no live node counts as none (else nobody judges it, and a new month never
            // lifts the cap).
            let elsewhere = c.loaded_on.as_deref().is_some_and(|n| {
                self.cluster_leases().is_some_and(|l| n != l.cluster().node_id() && l.cluster().nodes().iter().any(|x| x.id == n))
            });
            let here = self.node.get_loaded(&c.name).is_some() || (!elsewhere && self.wakes_here(&c.name));
            if !here {
                continue;
            }
            let name = c.name.clone();
            if let Err(e) = self.judge_spend_cap(c, now_s).await {
                tracing::warn!(cluster = name, error = %e, "judging a search cluster's spend cap failed");
            }
        }
        Ok(())
    }

    /// Records whether `c` is at its cap (a compare-and-swap on what it was and the cap it was
    /// judged against: a settings change never writes it, so none undoes this). At the cap, what's
    /// loaded here gets the new description, its running tasks (a by-query run in the
    /// background, a restore) are cancelled and it unloads, so nothing it runs bills on; under it
    /// again (a cap raised, a new month), an always-on one loads.
    async fn judge_spend_cap(&self, c: SearchCluster, now_s: i64) -> anyhow::Result<SearchCluster> {
        let at = capped_at(&c, c.spend_cap_usd, self.month_cost(&c.id, now_s).await?, now_s);
        let changed = at.is_some() != c.spend_capped_at.is_some() && self.store.set_spend_capped(&c.id, c.spend_cap_usd, c.spend_capped_at, at).await?;
        let c = if changed { SearchCluster { spend_capped_at: at, ..c } } else { c };
        let loaded = self.node.get_loaded(&c.name);
        if changed || loaded.as_ref().is_some_and(|l| l.spec().spend_capped.is_some() != c.spend_capped_at.is_some()) {
            self.apply_spec_now(&c.name).await;
        }
        if c.spend_capped_at.is_some()
            && let Some(l) = loaded
        {
            search_es::api::tasks::cancel_all(&l.cluster, "the cluster reached its monthly spend cap");
            drop(l);
            // Tasks end at their next check; a cluster that can't unload yet is tried next pass.
            self.node.unload(&c.name).await;
        }
        if changed {
            tracing::info!(cluster = c.name, capped = at.is_some(), cap = c.spend_cap_usd, "search cluster spend cap");
            if at.is_none() {
                self.open_always_on(&c).await;
            }
        }
        Ok(c)
    }

    /// Usage over the last `days` of what `counted` holds, each with its month so far and its
    /// cap: live clusters, and deleted or purged ones that cost something in the window. `total`
    /// sums them, unless `narrowed` (the gate filters the rows after this).
    pub async fn usage_across(&self, counted: Counted, days: i64, narrowed: bool) -> Result<UsageAcross> {
        let mut rows = Vec::with_capacity(counted.live.len());
        for c in counted.live {
            let u = self.usage_by(&c.id, c.created_at, c.stored_bytes, days).await?;
            rows.push(row(u, c.name, c.spend_cap_usd, c.spend_capped_at, None, false));
        }
        for d in counted.deleted {
            let c = d.cluster;
            let u = self.usage_by(&c.id, c.created_at, c.stored_bytes, days).await?;
            if cost_anything(&u) {
                rows.push(row(u, c.name, c.spend_cap_usd, c.spend_capped_at, Some(d.deleted_at), false));
            }
        }
        for p in counted.purged {
            let u = self.usage_by(&p.id, p.created_at, 0, days).await?;
            if cost_anything(&u) {
                rows.push(row(u, p.name, None, None, p.deleted_at.or(Some(p.purged_at)), true));
            }
        }
        let total = (!narrowed).then(|| {
            let mut t = Total::default();
            for r in &rows {
                t.requests = t.requests.saturating_add(r.totals.requests);
                t.request_cpu_seconds += r.totals.request_cpu_seconds;
                t.inference_cpu_seconds += r.totals.inference_cpu_seconds;
                t.loaded_gib_hours += r.totals.loaded_gib_hours;
                t.stored_gib_months += r.totals.stored_gib_months;
                t.stored_bytes = t.stored_bytes.saturating_add(r.stored_bytes);
                t.cost_usd += r.cost.total_usd;
                t.month_usd += r.month_usd;
            }
            t
        });
        Ok(UsageAcross { days, total, clusters: rows })
    }
}

fn cost_anything(u: &crate::control::Usage) -> bool {
    u.cost.total_usd > 0.0 || u.month_usd > 0.0
}

fn row(u: crate::control::Usage, name: String, cap: Option<f64>, capped_at: Option<i64>, deleted_at: Option<i64>, purged: bool) -> ClusterUsage {
    ClusterUsage {
        cluster_id: u.cluster_id,
        name,
        totals: u.totals,
        stored_bytes: u.stored_bytes,
        cost: u.cost,
        month_usd: u.month_usd,
        spend_cap_usd: cap,
        spend_capped_at: capped_at,
        deleted_at,
        purged,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_are_positive_dollars() {
        assert_eq!(check_cap(None).unwrap(), None);
        assert_eq!(check_cap(Some(5.0)).unwrap(), Some(5.0));
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, 2e9] {
            assert!(check_cap(Some(bad)).is_err(), "{bad}");
        }
    }
}
