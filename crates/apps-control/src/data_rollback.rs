//! The data rolled back with the code (docs/apps/README.md, "The data rolled back with the code";
//! Heroku Postgres' rollback, Render's and Railway's point-in-time restores).
//!
//! - **Restore points.** Before a deployment's pre-deploy command runs, each roll Postgres and
//!   Redis the environment links (its own branch of it, for an environment with data of its own)
//!   is asked where it is now ([`Resources::restore_point`]: read, never copied, a round trip at
//!   most), and the answers are kept with the deployment. One that can't be read is kept with
//!   why, and the deploy goes on.
//! - **A rollback with its data** (`POST …/rollback {data: true}`) goes back to the restore points
//!   of the first deployment after the one rolled back to that recorded them: the data as it was
//!   before anything after that deployment could change it. Before anything changes, every
//!   database must be rewindable (recorded, still linked, inside its product's history) and the
//!   caller must be allowed its product's restore route ([`Resources::may_rewind`]: roll-access
//!   decides it as it would the caller's own request); otherwise it's refused, naming each.
//! - **Steps**, each kept before the next ([`DataRollback`]) and each in the audit log: the
//!   environment goes into maintenance (what it had before is kept and put back), each database is
//!   rewound through its product's own restore route as the caller ([`Resources::rewind`], through
//!   rolld's gate with the caller's own grant, never roll apps' rights; the product keeps what it
//!   had as a branch or an archive), the image is rolled back as any rollback is (a new deployment
//!   that goes live through `Store::switch_active`), and once it's live the environment leaves
//!   maintenance.
//! - **A crash midway** is resumed on the service's owner from the last kept step: when it takes
//!   the service (`resume_service`) and from the keeper, which gives a service with an unfinished
//!   one an owner. A rewind that may have run before the crash is asked again: going back to the
//!   same point twice leaves the same data (and one more kept copy).
//! - **A failure** ends it as `failed`, said in the log and the audit log. Before any database was
//!   rewound, the environment's maintenance goes back to what it was; after, it stays in
//!   maintenance (the live code would meet data from before it), for a person to decide.

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use tracing::warn;

use crate::integrations::Acting;
use crate::logs::{LogSink, Stream};
use crate::model::{DataRollback, DataRollbackDb, DataRollbackState, DeployStatus, LinkKind, RestorePoint, Trigger};
use crate::{Apps, Error, Result};

/// The kinds whose products rewind in place.
const KINDS: [LinkKind; 2] = [LinkKind::Postgres, LinkKind::Redis];

/// How long the rolled-back image may take to go live before the rollback fails (its build is
/// none: an image again, health-checked).
const LIVE_WITHIN: Duration = Duration::from_secs(30 * 60);

/// What a rollback with its data would rewind (`dry_run`), and whether it may.
#[derive(Clone, Debug, Serialize)]
pub struct DataRollbackPlan {
    pub to: String,
    pub from: Option<String>,
    /// The deployment whose restore points it goes back to.
    pub points_of: String,
    pub databases: Vec<PlanDb>,
    /// Every database can be rewound, and the caller may rewind each.
    pub ready: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PlanDb {
    #[serde(flatten)]
    pub point: RestorePoint,
    /// Why it can't be rewound to that point, if so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unrewindable: Option<String>,
    /// Whether the caller may rewind it (its product's restore route, as roll-access decides it).
    pub allowed: bool,
}

impl Apps {
    /// Each linked roll Postgres and Redis' restore point, kept with deployment `dep` (once: a
    /// retried deploy keeps the first). Never fails the deploy.
    pub(crate) async fn record_restore_points(self: &Arc<Self>, service: &str, env: &str, dep: &str, log: &LogSink) {
        let (sid, e) = (service.to_string(), env.to_string());
        let found = self
            .db(move |s| {
                let links = s.links(&sid)?;
                let own = s.env_data(&sid, &e)?;
                let branches = if own { s.env_branches(&sid, &e)? } else { Vec::new() };
                Ok((links, own, branches))
            })
            .await;
        let Ok((links, own, branches)) = found else { return };
        let mut asked = Vec::new();
        for (kind, r, _) in links.into_iter().filter(|(k, _, _)| KINDS.contains(k)) {
            let branch = match own {
                false => None,
                // The environment's own branch of it; none yet is a database it doesn't use.
                true => match branches.iter().find(|(k, br, _)| *k == kind && *br == r).and_then(|(_, _, m)| serde_json::from_str::<Value>(&m.kept).ok()).and_then(|k| k["id"].as_str().map(str::to_string)) {
                    Some(b) => Some(b),
                    None => continue,
                },
            };
            asked.push((kind, r, branch));
        }
        if asked.is_empty() {
            return;
        }
        let resources = self.deps.resources.clone();
        let points = futures::future::join_all(asked.into_iter().map(|(kind, r, branch)| {
            let resources = resources.clone();
            async move {
                let at = code_sql::now_ms() / 1000;
                let failed = |why: String| RestorePoint { kind, r#ref: r.clone(), branch: branch.clone(), at, lsn: None, timeline: None, error: Some(why) };
                match resources.restore_point(kind, &r, branch.as_deref()).await {
                    Ok(Some(p)) => p,
                    Ok(None) => failed(format!("roll {} can't rewind it", kind.as_str())),
                    Err(e) => failed(format!("{e:#}")),
                }
            }
        }))
        .await;
        let sys = log.stream(Stream::System);
        for p in &points {
            match &p.error {
                Some(why) => sys.line(format!("restore point: {} wasn't read ({why}); a rollback with its data can't rewind it to this deployment", p.label())),
                None => sys.line(format!("restore point: {} at {}{}", p.label(), p.at, p.lsn.as_ref().map(|l| format!(" (LSN {l})")).unwrap_or_default())),
            }
        }
        let did = dep.to_string();
        if let Err(e) = self.db(move |s| s.put_restore_points(&did, &points)).await {
            warn!(deployment = dep, error = %e, "apps: restore points weren't kept");
        }
    }

    /// What a rollback with its data to `to` (`None`: the deployment before what runs, as
    /// `…/rollback` finds it, `from` as there) would rewind, checked as it would be before it
    /// begins, as `who`.
    pub async fn data_rollback_plan(self: &Arc<Self>, service: &str, env: &str, to: Option<&str>, from: Option<&str>, who: &Acting) -> Result<DataRollbackPlan> {
        self.refuse_capped(service)?;
        self.refuse_paused(service, env).await?;
        let (_, row) = self.service_env(service, env).await?;
        if row.ephemeral {
            return Err(Error::BadRequest(format!("{env} is a preview: its data is roll previews' branch, never rewound with a rollback")));
        }
        let Some(active) = row.active.clone() else { return Err(Error::Refused(crate::Code::NotDeployed, format!("{env} has nothing live to roll back from"))) };
        let to = match to {
            Some(t) => t.to_string(),
            None => self.previous_target(service, env, from).await?,
        };
        let old = self.deployment(service, env, &to).await?;
        if old.id == active {
            return Err(Error::Refused(crate::Code::Stale, format!("{to} is what's live in {env}: there's nothing to roll back")));
        }
        // The data as it was while it ran: one that never went live had none.
        if old.status == DeployStatus::Ready {
            return Err(Error::BadRequest(format!("{to} never went live, so there's no data of its time to go back to: roll back without data")));
        }
        if old.image.is_none() || old.pruned_at.is_some() {
            return Err(Error::Refused(crate::Code::ImageGone, format!("{to} has no image kept to roll back to")));
        }
        let (sid, e, after) = (service.to_string(), env.to_string(), old.created_at);
        let Some((points_of, points)) = self.db(move |s| s.restore_points_after(&sid, &e, after)).await? else {
            return Err(Error::Conflict(format!("no deployment after {to} recorded where its databases were, so there's nothing to rewind them to: roll back without data")));
        };
        let sid = service.to_string();
        let links = self.db(move |s| s.links(&sid)).await?;
        let mut databases = Vec::new();
        for p in points {
            let unrewindable = match &p.error {
                Some(why) => Some(format!("its restore point wasn't recorded ({why})")),
                None if !links.iter().any(|(k, r, _)| *k == p.kind && *r == p.r#ref) => Some("it isn't linked any more".into()),
                None => self.deps.resources.rewindable(&p).await.err().map(|e| format!("{e:#}")),
            };
            let allowed = self.deps.resources.may_rewind(who, &p).await;
            databases.push(PlanDb { point: p, unrewindable, allowed });
        }
        let ready = !databases.is_empty() && databases.iter().all(|d| d.unrewindable.is_none() && d.allowed);
        Ok(DataRollbackPlan { to, from: Some(active), points_of, databases, ready })
    }

    /// `POST …/rollback {data: true}`: checked as [`Apps::data_rollback_plan`] says, refused
    /// before anything changes, then driven in the background on this node (the service's
    /// owner). The record as it began.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_data_rollback(self: &Arc<Self>, service: &str, env: &str, to: Option<&str>, from: Option<&str>, who: Acting, actor: Option<String>, keep_variables: bool) -> Result<DataRollback> {
        let plan = self.data_rollback_plan(service, env, to, from, &who).await?;
        if plan.databases.is_empty() {
            return Err(Error::Conflict(format!("{env} links no roll Postgres or Redis to rewind: roll back without data")));
        }
        let lacking: Vec<String> = plan.databases.iter().filter(|d| !d.allowed).map(|d| d.point.label()).collect();
        if !lacking.is_empty() {
            return Err(Error::Forbidden(format!("rewinding needs your own right to each database's restore route, which you lack on {}: nothing was changed", lacking.join(", "))));
        }
        let unrewindable: Vec<String> = plan.databases.iter().filter_map(|d| d.unrewindable.as_ref().map(|why| format!("{} ({why})", d.point.label()))).collect();
        if !unrewindable.is_empty() {
            return Err(Error::Conflict(format!("these can't be rewound to before {}: {}. Nothing was changed; roll back without data", plan.points_of, unrewindable.join("; "))));
        }
        let d = DataRollback {
            id: crate::model::new_id("drb"),
            service: service.to_string(),
            environment: env.to_string(),
            to: plan.to.clone(),
            from: plan.from.clone(),
            points_of: plan.points_of.clone(),
            state: DataRollbackState::Maintenance,
            databases: plan.databases.into_iter().map(|p| DataRollbackDb { point: p.point, state: "pending".into(), kept: None, error: None }).collect(),
            deployment: None,
            keep_variables,
            actor: actor.clone(),
            error: None,
            started_at: code_sql::now_ms(),
            finished_at: None,
        };
        let (rec, acting) = (d.clone(), who.as_kept());
        if let Err(going) = self.db(move |s| s.start_data_rollback(&rec, &acting)).await? {
            return Err(Error::Refused(crate::Code::Stale, format!("a rollback with its data is going in {env} already ({going})")));
        }
        let names: Vec<String> = d.databases.iter().map(|x| x.point.label()).collect();
        self.audit("data_rollback.started", service, env, actor, json!({ "data_rollback": d.id, "to": d.to, "from": d.from, "points_of": d.points_of, "databases": names })).await;
        self.settle_data_rollbacks(service);
        Ok(d)
    }

    /// `GET …/data-rollback`: the environment's newest rollback with its data.
    pub async fn latest_data_rollback(self: &Arc<Self>, service: &str, env: &str) -> Result<DataRollback> {
        self.service_env(service, env).await?;
        let (sid, e) = (service.to_string(), env.to_string());
        self.db(move |s| s.latest_data_rollback(&sid, &e)).await?.ok_or_else(|| Error::NotFound(format!("{env} has had no rollback with its data")))
    }

    /// Drive each of the service's unfinished rollbacks with their data that nothing in this
    /// process drives yet, on the service's owner only.
    pub(crate) fn settle_data_rollbacks(self: &Arc<Self>, service: &str) {
        if !self.owns(service) {
            return;
        }
        let Ok(ids) = self.store.unfinished_data_rollbacks(service) else { return };
        for id in ids {
            if !self.data_rollbacks.lock().insert(id.clone()) {
                continue;
            }
            let this = self.clone();
            tokio::spawn(async move {
                if let Err(e) = this.drive_data_rollback(&id).await {
                    warn!(data_rollback = %id, error = %e, "apps: a rollback with its data stopped short; it's driven on again");
                }
                this.data_rollbacks.lock().remove(&id);
            });
        }
    }

    /// Each step left of rollback `id`, each kept before the next.
    async fn drive_data_rollback(self: &Arc<Self>, id: &str) -> Result<()> {
        loop {
            let rid = id.to_string();
            let Some((d, acting)) = self.db(move |s| s.data_rollback(&rid)).await? else { return Ok(()) };
            if d.state.finished() || !self.owns(&d.service) || self.stop.is_cancelled() {
                return Ok(());
            }
            let (service, env) = (d.service.clone(), d.environment.clone());
            let sys = self.logs.sink(format!("env:{service}/{env}"), Stream::System);
            match d.state {
                DataRollbackState::Maintenance => {
                    let (sid, e, rid) = (service.clone(), env.clone(), id.to_string());
                    let prior = self.db(move |s| s.environment(&sid, &e)).await?.maintenance;
                    let p = prior.clone();
                    self.db(move |s| s.keep_prior_maintenance(&rid, p.as_deref())).await?;
                    // One in maintenance already stays as it is (its note too).
                    if prior.is_none() {
                        self.set_rollback_maintenance(&service, &env, Some("")).await?;
                    }
                    sys.line(format!("rollback with its data ({id}): in maintenance while its databases are rewound"));
                    self.audit("data_rollback.maintenance", &service, &env, d.actor.clone(), json!({ "data_rollback": id, "was_in_maintenance": prior.is_some() })).await;
                    self.advance(id, |r| r.state = DataRollbackState::Rewinding).await?;
                }
                DataRollbackState::Rewinding => {
                    let Some(who) = Acting::from_kept(&acting) else {
                        return self.fail_data_rollback(&d, "who asked for it can't be acted as".into()).await;
                    };
                    for (i, db) in d.databases.iter().enumerate().filter(|(_, x)| x.state == "pending") {
                        let label = db.point.label();
                        sys.line(format!("rollback with its data ({id}): rewinding {label} to {}", db.point.at));
                        match self.deps.resources.rewind(&who, &db.point).await {
                            Ok(kept) => {
                                let k = kept.clone();
                                self.advance(id, move |r| {
                                    r.databases[i].state = "rewound".into();
                                    r.databases[i].kept = Some(k.clone());
                                })
                                .await?;
                                sys.line(format!("rollback with its data ({id}): {label} rewound; what it held until now is kept as {kept}"));
                                self.audit("data_rollback.rewound", &service, &env, d.actor.clone(), json!({ "data_rollback": id, "database": label, "at": db.point.at, "lsn": db.point.lsn, "kept": kept })).await;
                            }
                            Err(e) => {
                                let why = format!("{e:#}");
                                let w = why.clone();
                                self.advance(id, move |r| {
                                    r.databases[i].state = "failed".into();
                                    r.databases[i].error = Some(w.clone());
                                })
                                .await?;
                                let rid = id.to_string();
                                let Some((d, _)) = self.db(move |s| s.data_rollback(&rid)).await? else { return Ok(()) };
                                return self.fail_data_rollback(&d, format!("{label} wasn't rewound: {why}")).await;
                            }
                        }
                    }
                    self.advance(id, |r| r.state = DataRollbackState::Deploying).await?;
                }
                DataRollbackState::Deploying => {
                    let dep = match d.deployment.clone() {
                        Some(dep) => dep,
                        None => {
                            // One a crash left made but not kept: found again, never made twice.
                            let (sid, e) = (service.clone(), env.clone());
                            let all = self.db(move |s| s.deployments(&sid, &e, 100, None)).await?;
                            let made = all.iter().find(|x| x.trigger == Trigger::Rollback && x.rollback_of.as_deref() == Some(d.to.as_str()) && x.created_at >= d.started_at).map(|x| x.id.clone());
                            let dep = match made {
                                Some(m) => m,
                                None => match self.rollback(&service, &env, &d.to, d.actor.clone(), d.keep_variables, false).await {
                                    Ok(x) => x.id,
                                    Err(e) => return self.fail_data_rollback(&d, format!("the image wasn't rolled back: {e}")).await,
                                },
                            };
                            let m = dep.clone();
                            self.advance(id, move |r| r.deployment = Some(m.clone())).await?;
                            sys.line(format!("rollback with its data ({id}): rolling the image back to {} ({dep})", d.to));
                            self.audit("data_rollback.deploying", &service, &env, d.actor.clone(), json!({ "data_rollback": id, "to": d.to, "deployment": dep })).await;
                            dep
                        }
                    };
                    match self.wait_live(&dep, d.started_at).await? {
                        Ok(()) => {}
                        Err(why) => return self.fail_data_rollback(&d, why).await,
                    }
                    let rid = id.to_string();
                    let prior = self.db(move |s| s.keep_prior_maintenance(&rid, None)).await?;
                    self.set_rollback_maintenance(&service, &env, prior.as_deref()).await?;
                    self.advance(id, |r| {
                        r.state = DataRollbackState::Done;
                        r.finished_at = Some(code_sql::now_ms());
                    })
                    .await?;
                    sys.line(format!("rollback with its data ({id}): {dep} is live; out of maintenance"));
                    self.audit("data_rollback.done", &service, &env, d.actor.clone(), json!({ "data_rollback": id, "deployment": dep, "in_maintenance": prior.is_some() })).await;
                    return Ok(());
                }
                DataRollbackState::Done | DataRollbackState::Failed => return Ok(()),
            }
        }
    }

    /// Until `dep` is live: `Err(why)` once it can't be (failed, canceled, replaced, or not live
    /// within [`LIVE_WITHIN`] of the rollback's start).
    async fn wait_live(self: &Arc<Self>, dep: &str, started_at: i64) -> Result<std::result::Result<(), String>> {
        loop {
            let did = dep.to_string();
            let d = self.db(move |s| s.deployment(&did)).await?;
            match d.status {
                DeployStatus::Active => return Ok(Ok(())),
                DeployStatus::Failed | DeployStatus::Canceled | DeployStatus::Superseded | DeployStatus::Removed | DeployStatus::Inactive => {
                    return Ok(Err(format!("the image's rollback {dep} didn't go live ({})", d.status.as_str())));
                }
                _ => {}
            }
            if code_sql::now_ms() - started_at > LIVE_WITHIN.as_millis() as i64 {
                return Ok(Err(format!("the image's rollback {dep} wasn't live within {} minutes", LIVE_WITHIN.as_secs() / 60)));
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                _ = self.stop.cancelled() => return Err(Error::Unavailable("stopping".into())),
            }
        }
    }

    /// The environment's maintenance set as a rollback with its data wants it, and served so at
    /// once.
    async fn set_rollback_maintenance(self: &Arc<Self>, service: &str, env: &str, message: Option<&str>) -> Result<()> {
        let (sid, e, m) = (service.to_string(), env.to_string(), message.map(str::to_string));
        self.db(move |s| s.set_maintenance(&sid, &e, m.as_deref())).await?;
        self.live(service, env).forget_gate();
        self.changed(service);
        Ok(())
    }

    async fn advance(self: &Arc<Self>, id: &str, f: impl FnMut(&mut DataRollback) + Send + 'static) -> Result<DataRollback> {
        let rid = id.to_string();
        let mut f = f;
        self.db(move |s| s.update_data_rollback(&rid, &mut f)).await
    }

    /// Ended as `failed`: before any database was rewound, its maintenance goes back to what it
    /// was; after, it stays in maintenance (the live code would meet data from before it).
    async fn fail_data_rollback(self: &Arc<Self>, d: &DataRollback, why: String) -> Result<()> {
        let rewound: Vec<String> = d.databases.iter().filter(|x| x.state == "rewound").map(|x| x.point.label()).collect();
        let (service, env, id) = (d.service.clone(), d.environment.clone(), d.id.clone());
        if rewound.is_empty() {
            let rid = id.clone();
            let prior = self.db(move |s| s.keep_prior_maintenance(&rid, None)).await?;
            self.set_rollback_maintenance(&service, &env, prior.as_deref()).await?;
        }
        let w = why.clone();
        self.advance(&id, move |r| {
            r.state = DataRollbackState::Failed;
            r.error = Some(w.clone());
            r.finished_at = Some(code_sql::now_ms());
        })
        .await?;
        let sys = self.logs.sink(format!("env:{service}/{env}"), Stream::System);
        match rewound.is_empty() {
            true => sys.line(format!("rollback with its data ({id}) failed: {why}. Nothing was rewound, and its maintenance is as it was")),
            false => sys.line(format!("rollback with its data ({id}) failed: {why}. {} rewound already, so it stays in maintenance until you end it (roll apps env --serve)", rewound.join(", "))),
        }
        self.audit("data_rollback.failed", &service, &env, d.actor.clone(), json!({ "data_rollback": id, "error": why, "rewound": rewound, "in_maintenance": !rewound.is_empty() })).await;
        Ok(())
    }
}
