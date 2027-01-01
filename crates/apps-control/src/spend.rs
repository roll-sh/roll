//! Spend limits (docs/apps/README.md, "Spend limits"): a project's monthly alert threshold and
//! hard limit, in US dollars at roll's prices, over its services' metered use this calendar
//! month (UTC). Crossing the alert writes `spend.alert` to the event log (notifications send
//! it); crossing the hard limit writes `spend.limit` and caps the project: its instances stop,
//! nothing wakes or deploys, and visitors get a 402 page, until the month turns or the limit is
//! raised. One node (`apps:spend`) decides; every node keeps the capped services in memory.

use crate::integrations::{Payer, UsedDay};
use crate::store::Store;
use crate::{Apps, AppsConfig, Code, Error, Result};
use chrono::{Datelike, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// `(month, its first millisecond)`: the month as `year * 12 + month - 1`, UTC.
pub fn month_of(now_ms: i64) -> (i64, i64) {
    let t = Utc.timestamp_millis_opt(now_ms).single().unwrap_or_default();
    let start = Utc.with_ymd_and_hms(t.year(), t.month(), 1, 0, 0, 0).single().unwrap_or_default();
    (t.year() as i64 * 12 + t.month0() as i64, start.timestamp_millis())
}

/// A project's limits and where it stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Limits {
    pub alert_usd: Option<f64>,
    pub hard_usd: Option<f64>,
    /// The month an alert went out for.
    pub alerted: Option<i64>,
    /// The month it's capped for.
    pub capped: Option<i64>,
}

/// Where [`Accounts`] is kept.
const ACCOUNTS: &str = "accounts";

/// Who pays for each project that used anything this month (or has services), and which accounts
/// used their allowance: one node writes it, every node reads it.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Accounts {
    month: i64,
    projects: BTreeMap<String, String>,
    over: BTreeSet<String>,
    /// Those whose use goes on their bill: `over` is then what their plan says, not the allowance.
    #[serde(default)]
    billed: BTreeSet<String>,
}

/// How many days before this one are told to who bills: what an hour that just ended adds late.
const DAYS_TOLD: i64 = 2;

impl Accounts {
    fn read(s: &Store) -> Result<Accounts> {
        match s.get_state(ACCOUNTS)? {
            Some(v) => serde_json::from_str(&v).map_err(|e| Error::Internal(format!("accounts' use: {e}"))),
            None => Ok(Accounts::default()),
        }
    }
}

impl AppsConfig {
    /// Whether this deployment runs `run`: its region, and how much it may take at once.
    pub fn check_run(&self, run: &crate::model::Run) -> Result<()> {
        self.regions.check(run)?;
        let vcpus = (run.cpu + run.sidecars.iter().map(|s| s.cpu).sum::<f64>()) * f64::from(run.max_instances);
        match self.service_vcpus {
            Some(most) if vcpus > most => Err(Error::BadRequest(format!("cpu times max_instances is at most {most} vCPUs here, and this asks for {vcpus}: lower one of them"))),
            _ => Ok(()),
        }
    }
}

impl Apps {
    /// `GET /v1/apps/projects/{project}/usage?month=YYYY-MM` (Railway's usage by service): a
    /// month's use (this one by default) by service and environment at roll's prices, each
    /// service's previews as one row, deleted services as one, most costly first; this month's
    /// projected to its end at the pace so far.
    pub async fn project_usage_view(self: &Arc<Self>, project: &str, month: Option<&str>) -> Result<Value> {
        let now = code_sql::now_ms();
        let (current, current_start) = month_of(now);
        let (m, start) = match month {
            None => (current, current_start),
            Some(s) => {
                let parsed = s.split_once('-').and_then(|(y, mo)| Some((y.parse::<i32>().ok()?, mo.parse::<u32>().ok()?))).filter(|(y, mo)| (2020..=2100).contains(y) && (1..=12).contains(mo));
                let Some((y, mo)) = parsed else { return Err(Error::BadRequest("month is YYYY-MM".into())) };
                let start = Utc.with_ymd_and_hms(y, mo, 1, 0, 0, 0).single().unwrap_or_default().timestamp_millis();
                (y as i64 * 12 + mo as i64 - 1, start)
            }
        };
        if m > current {
            return Err(Error::BadRequest("that month hasn't started".into()));
        }
        let next = { let (y, mo) = ((m + 1) / 12, (m + 1) % 12 + 1); Utc.with_ymd_and_hms(y as i32, mo as u32, 1, 0, 0, 0).single().unwrap_or_default().timestamp_millis() };
        let p = project.to_string();
        let (rows, gone) = self.db(move |s| s.project_usage_rows(&p, start / 3_600_000, next / 3_600_000)).await?;
        let prices = self.cfg.prices;
        let mut out: Vec<Value> = Vec::new();
        let mut previews: std::collections::BTreeMap<(String, String), crate::store::UsageAdd> = Default::default();
        for (sid, name, env, ephemeral, u) in rows {
            if ephemeral {
                let p = previews.entry((sid, name)).or_default();
                p.cpu_seconds += u.cpu_seconds;
                p.gb_seconds += u.gb_seconds;
                p.requests += u.requests;
                p.egress_bytes += u.egress_bytes;
                p.build_seconds += u.build_seconds;
                p.stored_gb_hours += u.stored_gb_hours;
                continue;
            }
            out.push(json!({ "service": sid, "name": name, "environment": env, "usd": round(prices.cost(&u)), "cpu_seconds": u.cpu_seconds, "gb_seconds": u.gb_seconds, "requests": u.requests, "egress_bytes": u.egress_bytes, "build_seconds": u.build_seconds, "stored_gb_hours": u.stored_gb_hours }));
        }
        for ((sid, name), u) in previews {
            out.push(json!({ "service": sid, "name": name, "environment": null, "previews": true, "usd": round(prices.cost(&u)), "cpu_seconds": u.cpu_seconds, "gb_seconds": u.gb_seconds, "requests": u.requests, "egress_bytes": u.egress_bytes, "build_seconds": u.build_seconds, "stored_gb_hours": u.stored_gb_hours }));
        }
        let gone_usd = prices.cost(&gone);
        if gone_usd > 0.0 {
            out.push(json!({ "service": null, "name": null, "environment": null, "deleted": true, "usd": round(gone_usd), "cpu_seconds": gone.cpu_seconds, "gb_seconds": gone.gb_seconds, "requests": gone.requests, "egress_bytes": gone.egress_bytes, "build_seconds": gone.build_seconds, "stored_gb_hours": gone.stored_gb_hours }));
        }
        out.sort_by(|a, b| b["usd"].as_f64().unwrap_or(0.0).total_cmp(&a["usd"].as_f64().unwrap_or(0.0)));
        let total: f64 = out.iter().map(|r| r["usd"].as_f64().unwrap_or(0.0)).sum();
        let projected = (m == current).then(|| {
            let (elapsed, length) = ((now - start).max(1) as f64, (next - start) as f64);
            round(total * length / elapsed)
        });
        let label = format!("{:04}-{:02}", m / 12, m % 12 + 1);
        Ok(json!({ "month": label, "total_usd": round(total), "projected_usd": projected, "rows": out }))
    }

    /// `GET /v1/apps/projects/{project}/limits`: the limits, this month's spend, whether capped.
    pub async fn limits(self: &Arc<Self>, project: &str) -> Result<Value> {
        let p = project.to_string();
        let l = self.db(move |s| s.spend_limits(&p)).await?.unwrap_or_default();
        let (month, start) = month_of(code_sql::now_ms());
        let p = project.to_string();
        let used = self.db(move |s| s.project_usage(&p, start / 3_600_000)).await?;
        let account = self.allowance(project).await?;
        Ok(json!({
            "alert_usd": l.alert_usd,
            "hard_usd": l.hard_usd,
            "month_usd": round(self.cfg.prices.cost(&used)),
            "capped": l.capped == Some(month),
            "account": account.map(|a| json!({ "limit_usd": self.cfg.account_usd.filter(|_| !a.billed), "month_usd": round(a.usd), "capped": a.over, "billed": a.billed })),
        }))
    }

    /// `PUT …/limits {alert_usd, hard_usd}` (null: none). A change clears this month's alert
    /// and cap: the next pass (within 30 s) decides them again against the new limits.
    pub async fn set_limits(self: &Arc<Self>, project: &str, body: Value, actor: Option<String>) -> Result<Value> {
        let o = body.as_object().cloned().unwrap_or_default();
        crate::only_fields(&o, &["alert_usd", "hard_usd"])?;
        let usd = |k: &str| -> Result<Option<f64>> {
            match o.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v.as_f64().filter(|x| x.is_finite() && *x > 0.0 && *x <= 1_000_000.0).map(Some).ok_or_else(|| Error::BadRequest(format!("{k} is a number of dollars, more than 0"))),
            }
        };
        let (alert, hard) = (usd("alert_usd")?, usd("hard_usd")?);
        if let (Some(a), Some(h)) = (alert, hard)
            && a > h
        {
            return Err(Error::BadRequest("alert_usd is at most hard_usd".into()));
        }
        // Both are set each time: one left out is cleared, so both sides are said.
        let before = self.limits(project).await?;
        let both = serde_json::json!({ "alert_usd": o.get("alert_usd").cloned().unwrap_or(Value::Null), "hard_usd": o.get("hard_usd").cloned().unwrap_or(Value::Null) });
        let changes = crate::audit::changes(&both, &before, &serde_json::json!({ "alert_usd": alert, "hard_usd": hard }), |_| true);
        let entry = crate::Audit::project("limits", project, actor, serde_json::json!({ "changes": changes }));
        let p = project.to_string();
        self.audited([entry], move |s| s.set_spend_limits(&p, alert, hard)).await?;
        self.refresh_capped().await;
        self.limits(project).await
    }

    /// Whether a service's project is capped this month (as this node last read it).
    pub fn capped(&self, service: &str) -> bool {
        self.capped.lock().contains(service)
    }

    /// A 409 for anything that would spend more in a capped project (deploys of every kind).
    /// A paused environment deploys nothing until it's resumed.
    pub(crate) async fn refuse_paused(self: &Arc<Self>, service: &str, env: &str) -> Result<()> {
        let (sid, e) = (service.to_string(), env.to_string());
        if self.db(move |s| Ok(s.environment(&sid, &e).map(|r| r.paused).unwrap_or(false))).await? {
            // Paused by a rollback with its data: that's what to wait for, not a resume.
            self.refuse_data_rollback(service, env, "deploying").await?;
            return Err(Error::Refused(Code::Paused, "this environment is paused: resume it to deploy".into()));
        }
        Ok(())
    }

    /// Owned environments with a pause schedule ([`crate::freeze::PauseSchedule`]): paused as
    /// a window starts, resumed as it ends, only what the schedule itself paused (a person's
    /// pause stays theirs, and their resume inside a window holds until the next one).
    pub(crate) async fn pause_pass(self: &Arc<Self>, services: &[crate::store::ServiceRow], now: i64) {
        let Ok(envs) = self.db(|s| s.all_environments()).await else { return };
        for e in envs.into_iter().filter(|e| e.pause_schedule.is_some() && services.iter().any(|s| s.id == e.service && self.owns(&s.id))) {
            let on = e.pause_schedule.as_ref().is_some_and(|p| p.on(now));
            // A rollback with its data holds it as it is (it puts back what it paused itself).
            if !on && self.refuse_data_rollback(&e.service, &e.name, "resuming").await.is_err() {
                continue;
            }
            let key = format!("sched-paused:{}/{}", e.service, e.name);
            let (k, k2) = (key.clone(), key.clone());
            let ours = self.db(move |s| s.get_state(&k)).await.ok().flatten();
            let log = self.logs.sink(format!("env:{}/{}", e.service, e.name), crate::logs::Stream::System);
            match (on, e.paused, ours.as_deref()) {
                // A window started: paused, and marked as the schedule's, once per window.
                (true, false, None) => {
                    let w = now.to_string();
                    if self.db(move |s| s.claim_state(&k2, &w)).await.unwrap_or(false) && self.set_env_paused(&e.service, &e.name, true).await.is_ok() {
                        log.line("paused by its schedule");
                    }
                }
                // Its window ended: resumed if the schedule paused it (not a person's "held"),
                // and only while its mark is still there, in the write that takes it: a transfer
                // accepted since the mark was read took it, and stays paused.
                (false, true, Some(mark)) if mark != "held" => {
                    if self.pause_env(&e.service, &e.name, false, Some((&key, mark))).await.is_ok_and(|resumed| resumed) {
                        log.line("resumed by its schedule");
                    }
                }
                (false, _, Some(_)) => {
                    let _ = self.db(move |s| s.take_state(&k2)).await;
                }
                _ => {}
            }
        }
    }

    /// A person's deploy into a frozen environment ([`crate::freeze`]): a 409 that says why, or
    /// with `override` let through and written in the audit log.
    pub(crate) async fn refuse_frozen(self: &Arc<Self>, service: &str, env: &str, over: bool, actor: Option<String>) -> Result<()> {
        let (sid, e) = (service.to_string(), env.to_string());
        let freeze = self.db(move |s| Ok(s.environment(&sid, &e).ok().and_then(|r| r.freeze))).await?;
        let Some(f) = freeze.filter(|f| f.on(code_sql::now_ms())) else { return Ok(()) };
        if !over {
            return Err(Error::Refused(Code::Frozen, format!("{}: deploying anyway takes the header `X-Roll-Override: 1`, an admin's call (rolling back to what was live never is)", f.says())));
        }
        self.audit("freeze.overridden", service, env, actor, serde_json::json!({ "reason": f.reason })).await;
        Ok(())
    }

    pub(crate) fn refuse_capped(&self, service: &str) -> Result<()> {
        if let Some(billed) = self.over_allowance.lock().get(service) {
            return Err(self.allowance_used(*billed));
        }
        if self.capped(service) {
            return Err(Error::Refused(Code::SpendLimit, "this project reached its spending limit for the month: raise the limit to go on".into()));
        }
        Ok(())
    }

    /// Every node, every `spend_every`: the capped services from the store, onto the
    /// environments loaded here; and on the node holding `apps:spend`, each project's spend
    /// against its limits first.
    pub(crate) async fn spender(self: Arc<Self>) {
        loop {
            if self.deps.cluster.singleton("apps:spend") {
                self.judge_spend().await;
                self.judge_accounts().await;
            }
            self.refresh_capped().await;
            tokio::select! {
                _ = tokio::time::sleep(self.cfg.spend_every) => {}
                _ = self.stop.cancelled() => return,
            }
        }
    }

    async fn judge_spend(self: &Arc<Self>) {
        let (month, start) = month_of(code_sql::now_ms());
        let Ok(all) = self.db(|s| s.all_spend_limits()).await else { return };
        for (project, l) in all {
            let p = project.clone();
            let Ok(used) = self.db(move |s| s.project_usage(&p, start / 3_600_000)).await else { continue };
            let usd = self.cfg.prices.cost(&used);
            let name = self.project_name(&project).unwrap_or_else(|_| project.clone());
            let data = |limit: f64| json!({ "project": project, "project_name": name, "usd": round(usd), "limit_usd": limit });
            if let Some(a) = l.alert_usd
                && usd >= a
                && l.alerted != Some(month)
            {
                let (p, d) = (project.clone(), data(a));
                if self.db(move |s| s.spend_crossed(&p, "spend.alert", month, &d)).await.is_ok() {
                    tracing::info!(project = %project, usd, alert = a, "apps: a project crossed its spend alert");
                }
            }
            if let Some(h) = l.hard_usd
                && usd >= h
                && l.capped != Some(month)
            {
                let (p, d) = (project.clone(), data(h));
                if self.db(move |s| s.spend_crossed(&p, "spend.limit", month, &d)).await.is_ok() {
                    tracing::warn!(project = %project, usd, "apps: a project reached its spend limit; its services are stopped");
                }
            }
            self.judge_spike(&project, &name, code_sql::now_ms() / 3_600_000 - 1).await;
        }
    }

    /// Who pays for the projects, when accounts are held to anything: to the allowance or a plan.
    fn paid_by(&self) -> Option<Arc<dyn crate::integrations::Payers>> {
        self.payers.get().filter(|p| self.cfg.account_usd.is_some() || p.bills()).cloned()
    }

    /// Each account's use this month over all its projects, against its allowance, or for one that's
    /// billed what its plan says: who is over it is written once for every node ([`Accounts`]). Then
    /// whoever bills is told what was used.
    async fn judge_accounts(self: &Arc<Self>) {
        let Some(payers) = self.paid_by() else { return };
        let (limit, today) = (self.cfg.account_usd, code_sql::now_ms().div_euclid(86_400_000));
        let asked = payers.clone();
        let (month, start) = month_of(code_sql::now_ms());
        let prices = self.cfg.prices;
        let judged = self
            .db(move |s| {
                let before = Accounts::read(s)?;
                let mut now = Accounts { month, ..Default::default() };
                let mut spent: BTreeMap<String, f64> = BTreeMap::new();
                for (project, used) in s.usage_by_project(start / 3_600_000)? {
                    let account = match asked.payer(&project) {
                        Ok(Payer::Account(a)) => a,
                        Ok(Payer::Roll) => continue,
                        // A deleted project's use stays its account's: deleting it and making another
                        // never starts the month again. So does one whose account can't be read now.
                        Ok(Payer::Gone) | Err(_) => match before.projects.get(&project).filter(|_| before.month == month) {
                            Some(a) => a.clone(),
                            None => continue,
                        },
                    };
                    *spent.entry(account.clone()).or_default() += prices.cost(&used);
                    now.projects.insert(project, account);
                }
                for (account, usd) in &spent {
                    let covers = asked.billed(account).map_err(Error::Internal)?;
                    if covers.is_some() {
                        now.billed.insert(account.clone());
                    }
                    if !covers.unwrap_or_else(|| limit.is_none_or(|most| *usd < most)) {
                        now.over.insert(account.clone());
                    }
                }
                if now != before {
                    s.set_state(ACCOUNTS, &serde_json::to_string(&now).map_err(|e| Error::Internal(e.to_string()))?)?;
                }
                let days = if asked.bills() { s.usage_by_project_day(today - DAYS_TOLD)? } else { Vec::new() };
                let over = now.over.difference(&before.over).cloned().collect::<Vec<_>>();
                Ok((over, now, days))
            })
            .await;
        let (over, accounts, days) = match judged {
            Ok(judged) => judged,
            Err(e) => return tracing::warn!(error = %e, "apps: accounts' use couldn't be read"),
        };
        for account in over {
            tracing::warn!(%account, billed = accounts.billed.contains(&account), "apps: an account used its allowance for the month, or its plan covers no more; its services are stopped");
        }
        let days: Vec<UsedDay> = days
            .into_iter()
            .filter_map(|(project, day, used)| {
                let account = accounts.projects.get(&project)?.clone();
                let name = self.project_name(&project).unwrap_or_else(|_| "a deleted project".into());
                Some(UsedDay { billed: accounts.billed.contains(&account), project, name, day, account, used })
            })
            .collect();
        if !days.is_empty()
            && let Err(e) = payers.used(days, prices).await
        {
            tracing::warn!(error = %e, "apps: what was used couldn't be put on the bill; the next pass says it again");
        }
    }

    fn allowance_used(&self, billed: bool) -> Error {
        Error::Refused(
            Code::SpendLimit,
            match billed {
                true => "this account's plan covers no more this month: it reached its spend cap, or an invoice isn't paid. Its billing page says which".into(),
                false => format!("this account has used the ${:.2} of apps it may use in a month, which a person shares with the organisations they made: they start again when the month turns, or with a plan", self.cfg.account_usd.unwrap_or_default()),
            },
        )
    }

    /// Nothing new in a project whose account used its allowance.
    pub(crate) async fn refuse_over_allowance(self: &Arc<Self>, project: &str) -> Result<()> {
        match self.allowance(project).await? {
            Some(a) if a.over => Err(self.allowance_used(a.billed)),
            _ => Ok(()),
        }
    }

    /// What `project`'s account used this month over all its projects, and whether that's all it
    /// may; `None`: nothing limits it.
    async fn allowance(self: &Arc<Self>, project: &str) -> Result<Option<Allowance>> {
        let Some(payers) = self.paid_by() else { return Ok(None) };
        let (month, start) = month_of(code_sql::now_ms());
        let (project, prices) = (project.to_string(), self.cfg.prices);
        self.db(move |s| {
            let Payer::Account(account) = payers.payer(&project).map_err(Error::Internal)? else { return Ok(None) };
            let a = Accounts::read(s)?;
            let covers = payers.billed(&account).map_err(Error::Internal)?;
            if a.month != month {
                return Ok(Some(Allowance { usd: 0.0, over: covers == Some(false), billed: covers.is_some() }));
            }
            let mut usd = 0.0;
            for (p, _) in a.projects.iter().filter(|(_, who)| **who == account) {
                usd += prices.cost(&s.project_usage(p, start / 3_600_000)?);
            }
            Ok(Some(Allowance { usd, over: covers.map_or_else(|| a.over.contains(&account), |more| !more), billed: covers.is_some() }))
        })
        .await
    }

    /// A spend spike (AWS Cost Anomaly Detection's): `hour`'s cost at least [`SPIKE_USD`] and
    /// [`SPIKE_TIMES`] the median of the same hour of the week over the last four weeks, with two
    /// weeks of history at least; `spend.spike` once for it.
    async fn judge_spike(self: &Arc<Self>, project: &str, name: &str, hour: i64) {
        let p = project.to_string();
        let Ok((first, costs)) = self
            .db(move |s| {
                let cost = |h: i64| -> Result<crate::store::UsageAdd> {
                    let (rows, gone) = s.project_usage_rows(&p, h, h + 1)?;
                    Ok(rows.into_iter().map(|r| r.4).fold(gone, |a, u| a.plus(&u)))
                };
                Ok((s.project_first_hour(&p)?, (0..=4).map(|k| cost(hour - k * 168)).collect::<Result<Vec<_>>>()?))
            })
            .await
        else {
            return;
        };
        if first.is_none_or(|f| f > hour - 2 * 168) {
            return;
        }
        let usd: Vec<f64> = costs.iter().map(|u| self.cfg.prices.cost(u)).collect();
        // The weeks it existed in only (an hour before its first counts for nothing, not $0).
        let mut past: Vec<f64> = (1..=4).filter(|k| first.is_some_and(|f| hour - k * 168 >= f)).map(|k| usd[k as usize]).collect();
        past.sort_by(|a, b| a.total_cmp(b));
        let usual = match past.len() {
            0 | 1 => return,
            n if n % 2 == 0 => (past[n / 2 - 1] + past[n / 2]) / 2.0,
            n => past[n / 2],
        };
        if usd[0] < SPIKE_USD || usd[0] < usual * SPIKE_TIMES {
            return;
        }
        let (p, d) = (project.to_string(), json!({ "project": project, "project_name": name, "usd": round(usd[0]), "usual_usd": round(usual), "hour": hour }));
        if let Ok(true) = self.db(move |s| s.spend_spiked(&p, hour, &d)).await {
            tracing::info!(project = %project, usd = usd[0], usual, "apps: a project's spending spiked");
        }
    }

    /// Read the capped services and tell every environment loaded here.
    pub(crate) async fn refresh_capped(self: &Arc<Self>) {
        // One at a time, read to apply: a pass that read before a raised limit cleared the cap
        // can't apply its stale list after the raise applied the fresh one.
        let _one = self.capped_refresh.lock().await;
        let (month, _) = month_of(code_sql::now_ms());
        let Ok(ids) = self.db(move |s| s.capped_services(month)).await else { return };
        let mut ids: HashSet<String> = ids.into_iter().collect();
        // What an account may use, as the node that judges it last wrote it. One that can't be read
        // leaves what this node knows.
        if self.paid_by().is_some() {
            let over = self.db(move |s| {
                let a = Accounts::read(s)?;
                let over: HashMap<&String, bool> = a.projects.iter().filter(|(_, who)| a.month == month && a.over.contains(*who)).map(|(p, who)| (p, a.billed.contains(who))).collect();
                Ok(match over.is_empty() {
                    true => HashMap::new(),
                    false => s.services_by_project()?.into_iter().filter_map(|(id, p)| Some((id, *over.get(&p)?))).collect::<HashMap<String, bool>>(),
                })
            });
            let Ok(over) = over.await else { return };
            ids.extend(over.keys().cloned());
            *self.over_allowance.lock() = over;
        }
        for l in self.lives() {
            l.set_capped(ids.contains(&l.service));
        }
        // Jobs already running (a job lasts up to a day) stop too.
        for id in &ids {
            self.cancel_service_jobs(id);
        }
        *self.capped.lock() = ids;
    }
}

/// What an account used of apps this month, and whether that's all it may.
struct Allowance {
    usd: f64,
    over: bool,
    /// Its use is on its bill, and `over` its plan's word.
    billed: bool,
}

/// A spike is an hour of at least this many dollars,
pub const SPIKE_USD: f64 = 1.0;
/// and this many times its usual.
pub const SPIKE_TIMES: f64 = 3.0;

fn round(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}
