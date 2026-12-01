//! Spend caps and usage across a person's clusters.
//!
//! A cluster's spend cap (`spend_cap_usd`, off by default) is the most its UTC month may cost
//! as `GET …/usage` prices it. Every metering pass ([`Control::enforce_spend_caps`], after the
//! pass recorded its usage) compares each capped cluster's month so far with its cap and records
//! when it reached it (`spend_capped_at`); the cluster's description then carries why
//! (`search_server::ClusterSpec::spend_capped`), and its data plane answers 429 with that reason
//! to every client and linked cluster, without waking it. The control plane's reads keep working
//! and so does changing the cap: raising or removing it (`PATCH …`) lifts it at once, and a new
//! month lifts it at the first pass. Requests the control plane runs for a person (the console,
//! searches, writes) are refused like clients' ([`Control::call_billed`]). An always-on
//! cluster at its cap is unloaded, and no cluster at its cap is woken for its background jobs.
//!
//! What a cap can't stop: storage keeps accruing (nothing is deleted), and the month's cost can
//! pass the cap by what one metering interval (60 s) used before the pass saw it.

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
         (the cluster's Usage tab at /dashboard/search/{}, or PATCH /v1/search/clusters/{} with spend_cap_usd)",
        c.name, c.id, c.id
    ))
}

/// When `c` reached `cap` this month, given its cost so far (`None`: under it, or no cap).
fn capped_at(c: &SearchCluster, cap: Option<f64>, month_usd: f64, now_s: i64) -> Option<i64> {
    let cap = cap?;
    (month_usd >= cap).then(|| c.spend_capped_at.unwrap_or(now_s))
}

/// One cluster in [`Control::usage_across`].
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
}

/// `GET /v1/search/usage`: the sums, and each cluster's own.
#[derive(Serialize)]
pub struct UsageAcross {
    pub days: i64,
    pub total: Total,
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

impl Control {
    /// Runs a person's request on `c` through the control plane (the console, and the routes
    /// that search and write for them), refused with 429 as a client's would be when `c` is at
    /// its spend cap and `req` is billable work: anything but a read that doesn't search (listing
    /// indices, mappings and settings still answer).
    pub(crate) async fn call_billed(&self, c: &SearchCluster, req: search_es::EsRequest) -> search_es::EsResponse {
        if let Some(why) = capped_reason(c) {
            let dialect = crate::control::dialect(&c.flavor).unwrap_or(search_es::Dialect::Elasticsearch);
            let read = matches!(req.method.to_ascii_uppercase().as_str(), "GET" | "HEAD");
            if !read || search_es::rest::searches(dialect, &req.method, &req.uri) {
                return search_es::rest::error_response(&search_es::EsError::too_many_requests(why).with_meta("reason_code", "spend_cap"), &req, dialect);
            }
        }
        self.call(c, req).await
    }

    /// Compares `c`'s month so far with its cap now (a `PATCH` that set it: lifted at once by a
    /// cap above this month's cost, reached at once by one below) and applies what changed.
    pub(crate) async fn recheck_spend_cap(&self, c: SearchCluster) -> Result<SearchCluster> {
        Ok(self.judge_spend_cap(c, now()).await?)
    }

    /// Every capped cluster's month against its cap (the metering pass's, after its usage is in
    /// the catalog; every node of a fleet runs it, and their writes agree).
    pub(crate) async fn enforce_spend_caps(&self) -> anyhow::Result<()> {
        let now_s = now();
        for c in self.store.spend_capped().await? {
            self.judge_spend_cap(c, now_s).await?;
        }
        Ok(())
    }

    /// Records whether `c` is at its cap (a compare-and-swap on what it was: a settings change
    /// never writes it, so none undoes this). A cluster that just reached it gets its new
    /// description on this node and is unloaded if always on; one whose cap went up or whose month
    /// ended is open again. What's loaded here follows the catalog, whichever node wrote it.
    async fn judge_spend_cap(&self, c: SearchCluster, now_s: i64) -> anyhow::Result<SearchCluster> {
        let at = capped_at(&c, c.spend_cap_usd, self.month_cost(&c, now_s).await?, now_s);
        let changed = at.is_some() != c.spend_capped_at.is_some() && self.store.set_spend_capped(&c.id, c.spend_capped_at, at).await?;
        let c = if changed { SearchCluster { spend_capped_at: at, ..c } } else { c };
        let loaded = self.node.get_loaded(&c.name);
        if changed || loaded.as_ref().is_some_and(|l| l.spec().spend_capped.is_some() != c.spend_capped_at.is_some()) {
            self.apply_spec_now(&c.name).await;
        }
        if c.spend_capped_at.is_some() && loaded.is_some() && c.idle_timeout_s == 0 {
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

    /// Usage over the last `days` of `clusters` (a person's, as the route narrows them), each with
    /// its month so far and its cap, and their sums.
    pub async fn usage_across(&self, clusters: Vec<SearchCluster>, days: i64) -> Result<UsageAcross> {
        let now_s = now();
        let mut out = UsageAcross { days, total: Total::default(), clusters: Vec::with_capacity(clusters.len()) };
        for c in clusters {
            let u = self.usage_of(&c, days).await?;
            let month_usd = self.month_cost(&c, now_s).await?;
            let t = &mut out.total;
            t.requests = t.requests.saturating_add(u.totals.requests);
            t.request_cpu_seconds += u.totals.request_cpu_seconds;
            t.inference_cpu_seconds += u.totals.inference_cpu_seconds;
            t.loaded_gib_hours += u.totals.loaded_gib_hours;
            t.stored_gib_months += u.totals.stored_gib_months;
            t.stored_bytes = t.stored_bytes.saturating_add(u.stored_bytes);
            t.cost_usd += u.cost.total_usd;
            t.month_usd += month_usd;
            out.clusters.push(ClusterUsage {
                cluster_id: c.id,
                name: c.name,
                totals: u.totals,
                stored_bytes: u.stored_bytes,
                cost: u.cost,
                month_usd,
                spend_cap_usd: c.spend_cap_usd,
                spend_capped_at: c.spend_capped_at,
            });
        }
        Ok(out)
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
