//! A preview's first-deploy command (`run.preview_seed`, roll.toml `[app.run] preview_seed`;
//! Heroku review apps' `scripts.postdeploy`, Render's `initialDeployHook`): once in a preview
//! (`pv-`, ephemeral) environment after its first deploy goes live, as a job (`job:<id>`'s log,
//! its row in the environment's jobs) with the preview's own variables. It's the app's own
//! command, in its image, reaching its template previews (docs/apps/README.md, "A preview's
//! first-deploy command"); roll previews' project-level `seed` fills roll's branched data before
//! anything deploys (docs/previews.md, "Seeds").
//!
//! Once per environment as made: the switch that puts an environment's first deployment live
//! writes its record (`due`) in the same transaction ([`crate::store::Switch::seed`]), and only
//! the service's owner moves it on (`starting`, `running`, then how it ended), each move a
//! compare-and-set from the record it read: a node that lost the service writes nothing over the
//! new owner's. A restart or a takeover resumes a `due` one from [`Apps::resume_service`] and
//! calls one it finds `starting` or `running` interrupted, never running it again. A data reset
//! ([`Apps::reset_preview_data`]) cancels one under way (`cancelled`, its job stopped) and sets it
//! `due` again, for the next deploy that goes live, keyed on the reset's time: a seed claimed from
//! it waits for the template previews the reset makes, never the ones it deletes. A new
//! environment of the same name is made with a new `created_at`, so it's a new record.
//!
//! The command is always the repo's own: the service's settings with `roll.toml` read at the
//! default branch's head on top (the landing rules' "read from the default branch's head"), never
//! the change being previewed. What it runs is the preview's build: a fork's preview runs the
//! repo's command in the fork's image, against its own template previews (empty, made for it), as
//! its web process runs. A service whose data is its own volume skips it (a job doesn't mount the
//! volume). A failure is said in the environment's log, on the preview (`Environment.preview_seed`)
//! and as `job.failed` (`command: preview_seed`); the deploy stays live either way.

use crate::config::{Apply, EnvScope};
use crate::logs::Stream;
use crate::model::{RunStatus, Source};
use crate::store::{EnvRow, ServiceRow};
use crate::{Apps, Error, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

/// How long a seed waits for its preview's template databases to take connections.
const WAIT_FOR_TEMPLATES: Duration = Duration::from_secs(300);

/// Where a preview's seed is: what its record holds and the environment shows.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct PreviewSeed {
    pub status: SeedStatus,
    /// The job that runs it (`job_…`), once there's one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    /// Why it failed, or was skipped, when it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// A data reset's time (the database's clock): a seed due from it counts a template preview
    /// as up only when it was made since, or it's the one a reset made and this one kept. Kept
    /// in the record, never shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<i64>,
    /// The claim that started it (random): a record set due again and claimed again is another
    /// run, never this one's. Kept in the record, never shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SeedStatus {
    /// Its first deploy went live (or its data was reset); the owner hasn't started it yet.
    #[default]
    Due,
    Starting,
    Running,
    Succeeded,
    Failed,
    /// Nothing ran: no command at the default branch's head when it went live (not shown), or
    /// one that couldn't reach the data (`error` says why).
    Skipped,
    /// A data reset stopped it under way (its job too); the reset sets it `due` again.
    Cancelled,
}

/// The record's key: one per environment as made.
pub(crate) fn seed_key(service: &str, env: &str, created_at: i64) -> String {
    format!("preview_seed:{service}/{env}:{created_at}")
}

/// Whether an environment is a preview that gets a seed: a `pv-` one that's ephemeral (never
/// production, a lasting environment, or a person's own throwaway one).
pub(crate) fn seeds(env: &EnvRow) -> bool {
    env.ephemeral && env.name.starts_with("pv-")
}

impl PreviewSeed {
    fn of(status: SeedStatus, job: Option<String>, error: Option<String>) -> String {
        PreviewSeed { status, job, error, ..Default::default() }.value()
    }

    fn value(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// Why a seed a data reset stopped didn't finish.
const CANCELLED: &str = "cancelled: its preview's data was reset (it runs again after the next deploy)";

/// Why a seed of a service whose data is its own volume doesn't run.
const VOLUME_SKIP: &str = "a job doesn't mount the volume: a seed fills linked databases only";

/// How a seed skipped for a left-out template database starts saying why: one skipped so runs
/// again once none is left out ([`Apps::seed_due_after_left_out`]).
const LEFT_OUT_SKIP: &str = "a linked database was left out at the deployment's cap";

/// Why a seed doesn't run while `out` (the linked templates left out, each with why) are.
fn left_out_skip(out: &[(String, &'static str)]) -> String {
    let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
    format!("{LEFT_OUT_SKIP} ({}: {}); {}", names.join(", "), out[0].1, crate::template_previews::RETRIED)
}

impl Apps {
    /// Run a preview's seed if its record says it's due, on the service's owner only.
    pub(crate) async fn preview_seed(self: &Arc<Self>, service: &str, env: &str) {
        if !self.owns(service) {
            return;
        }
        let (sid, e) = (service.to_string(), env.to_string());
        let Ok((svc, row)) = self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?))).await else { return };
        if !seeds(&row) {
            return;
        }
        let key = seed_key(service, env, row.created_at);
        // Due → starting in one write: one caller on one node goes on. The claim is its own (a
        // reset's `due` claimed again is another run), and keeps the reset's time to wait on.
        let (k, claim) = (key.clone(), crate::model::random(12));
        let claimed = self.db(move |s| s.update_state(&k, |old| old.and_then(read).filter(|r| r.status == SeedStatus::Due).map(|r| PreviewSeed { status: SeedStatus::Starting, after: r.after, claim: Some(claim.clone()), ..Default::default() }.value()))).await;
        let Ok(Some(starting)) = claimed else { return };
        let after = read(&starting).and_then(|r| r.after);
        let log = self.logs.sink(format!("env:{service}/{env}"), Stream::System);
        let cmd = match self.seed_command(&svc, &row).await {
            Ok(Some(cmd)) => cmd,
            Ok(None) => {
                self.move_seed(service, &key, &starting, PreviewSeed::of(SeedStatus::Skipped, None, None)).await;
                return;
            }
            Err(e) => {
                self.seed_failed(service, env, &key, &starting, format!("its command wasn't read from the default branch: {e:#}")).await;
                return;
            }
        };
        if svc.run.volume.is_some() {
            log.line(format!("preview seed skipped: {VOLUME_SKIP}"));
            self.move_seed(service, &key, &starting, PreviewSeed::of(SeedStatus::Skipped, None, Some(VOLUME_SKIP.into()))).await;
            self.changed(service);
            return;
        }
        // A linked database left out: the app's command would fail without its variables, saying
        // nothing about why. Skipped, saying so, until none is (the reset's `after` kept).
        let out = self.left_out_templates(&svc, env).await;
        if !out.is_empty() {
            let why = left_out_skip(&out);
            log.line(format!("preview seed skipped: {why}"));
            self.move_seed(service, &key, &starting, PreviewSeed { status: SeedStatus::Skipped, error: Some(why), after, ..Default::default() }.value()).await;
            self.changed(service);
            return;
        }
        if let Err(why) = self.wait_for_templates(&svc, &row, &key, &starting, after).await {
            if let Some(why) = why {
                self.seed_failed(service, env, &key, &starting, why).await;
            }
            return;
        }
        // Still this node's, and still the record it claimed: else the new owner's settle decides.
        if !self.owns(service) || !self.seed_is(&key, &starting).await {
            return;
        }
        let (job, task) = match self.start_job_watched(service, env, serde_json::json!({ "command": cmd })).await {
            Ok(started) => started,
            Err(e) => {
                self.seed_failed(service, env, &key, &starting, format!("its job didn't start: {e}")).await;
                return;
            }
        };
        let running = PreviewSeed::of(SeedStatus::Running, Some(job.id.clone()), None);
        if !self.move_seed(service, &key, &starting, running.clone()).await {
            // A data reset cancelled it (or the service moved) as its job started: the job stops
            // before it writes into what the reset empties.
            if let Some(t) = self.cancels.lock().get(&job.id) {
                t.cancel();
            }
            log.line(format!("preview seed cancelled before it ran (job {}): its preview's data was reset, or the service moved", job.id));
            return;
        }
        log.line(format!("preview seed: {cmd} (job {})", job.id));
        self.changed(service);
        let (this, sid, en, id) = (self.clone(), service.to_string(), env.to_string(), job.id.clone());
        tokio::spawn(async move {
            let (status, code) = task.await.unwrap_or((RunStatus::Failed, None));
            // Said only when it's still this run's record: one a reset cancelled was said there.
            let log = this.logs.sink(format!("env:{sid}/{en}"), Stream::System);
            if status == RunStatus::Succeeded {
                if this.move_seed(&sid, &key, &running, PreviewSeed::of(SeedStatus::Succeeded, Some(id.clone()), None)).await {
                    log.line(format!("preview seed done (job {id})"));
                }
            } else {
                // The job's own failure is its `job.failed` already: said here, not again.
                let why = format!("{}{}", status.as_str(), code.map(|c| format!(" (exit {c})")).unwrap_or_default());
                if this.move_seed(&sid, &key, &running, PreviewSeed::of(SeedStatus::Failed, Some(id.clone()), Some(why.clone()))).await {
                    log.line(format!("preview seed failed: {why} (job {id}); the deployment stays live"));
                }
            }
            this.changed(&sid);
        });
    }

    /// Until each template preview `row` links takes connections (its environment of the
    /// preview's name has a deployment live, past its health check, and none on the way), bounded
    /// by [`WAIT_FOR_TEMPLATES`]. After a data reset (`after`) only the incarnation it left counts:
    /// one made since, or the one an earlier reset made that it kept ([`crate::template_previews::reset_made`]);
    /// one missing is being made again. With no reset, one missing was left out (the preview came
    /// up without it). `Err(None)`: the service moved, or the record did (a reset cancelled it);
    /// nothing to write. `Err(Some(why))`: they didn't come up.
    async fn wait_for_templates(self: &Arc<Self>, svc: &ServiceRow, row: &EnvRow, key: &str, claimed: &str, after: Option<i64>) -> std::result::Result<(), Option<String>> {
        if self.cfg.template_previews == 0 {
            return Ok(());
        }
        let templates = self.linked_templates(svc).await.unwrap_or_default();
        let until = tokio::time::Instant::now() + WAIT_FOR_TEMPLATES;
        loop {
            let mut waiting = Vec::new();
            for (t, _) in &templates {
                let (tid, e) = (t.id.clone(), row.name.clone());
                let up = self
                    .db(move |s| {
                        let Some(r) = s.environment_if(&tid, &e)? else { return Ok(after.is_none()) };
                        // A lasting one, or one left out at the node's cap (it never comes up).
                        if !r.ephemeral || s.get_state(&format!("{}{tid}/{e}", crate::template_previews::LEFT_OUT))?.is_some() {
                            return Ok(true);
                        }
                        let current = after.is_none_or(|a| r.created_at >= a) || crate::template_previews::reset_made(s, &r)?;
                        Ok(current && r.active.is_some() && !s.pending_deployments(&tid)?.iter().any(|d| d.environment == e))
                    })
                    .await
                    .unwrap_or(false);
                if !up {
                    waiting.push(t.name.clone());
                }
            }
            if waiting.is_empty() {
                return Ok(());
            }
            if !self.owns(&svc.id) || !self.seed_is(key, claimed).await {
                return Err(None);
            }
            if tokio::time::Instant::now() >= until {
                return Err(Some(format!("its template databases ({}) didn't take connections within {} minutes", waiting.join(", "), WAIT_FOR_TEMPLATES.as_secs() / 60)));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// The command a preview's seed runs: the service's (and the environment's own) run settings
    /// with roll.toml at the default branch's head on top, as a build would apply them to a
    /// preview. Never the change's file. A source with no branch (an image, uploads) has the
    /// service's settings only.
    async fn seed_command(self: &Arc<Self>, svc: &ServiceRow, row: &EnvRow) -> anyhow::Result<Option<String>> {
        let head = match &svc.source {
            Source::Repo { repo, .. } => match self.deps.sources.clone() {
                Some(sources) => Some(sources.resolve(repo, None).await?.sha),
                None => anyhow::bail!("roll code isn't on this node"),
            },
            Source::Git { url, .. } => Some(crate::git_source::head(&self.git_remote(&svc.id, url).await, None).await?.0),
            Source::Image { .. } | Source::Upload { .. } => None,
        };
        let file = match &head {
            Some(sha) => self.app_config_at(svc, sha).await,
            None => None,
        };
        let base = svc.for_env(row)?;
        let run = match &file {
            Some(f) => f.apply(&base.build, &base.run, Some(EnvScope { name: &row.name, ephemeral: true }))?.1,
            None => base.run,
        };
        Ok(run.preview_seed)
    }

    async fn seed_failed(self: &Arc<Self>, service: &str, env: &str, key: &str, from: &str, why: String) {
        if !self.move_seed(service, key, from, PreviewSeed::of(SeedStatus::Failed, None, Some(why.clone()))).await {
            return;
        }
        self.logs.sink(format!("env:{service}/{env}"), Stream::System).line(format!("preview seed failed: {why}; the deployment stays live"));
        let (sid, en, data) = (service.to_string(), env.to_string(), serde_json::json!({ "command": "preview_seed", "error": why }));
        let _ = self.db(move |s| s.add_event("job.failed", &sid, &en, None, &data)).await;
        self.changed(service);
    }

    /// The record moved on from `from` (the value this node last wrote or read), on the service's
    /// owner only: a deleted environment's stays gone, and a record another node moved since (a
    /// takeover's "interrupted", a reset's `due`) is left as it is. Whether it moved.
    async fn move_seed(self: &Arc<Self>, service: &str, key: &str, from: &str, to: String) -> bool {
        if !self.owns(service) {
            return false;
        }
        let (k, f) = (key.to_string(), from.to_string());
        self.db(move |s| s.swap_state(&k, &f, &to)).await.unwrap_or(false)
    }

    async fn seed_is(self: &Arc<Self>, key: &str, value: &str) -> bool {
        let k = key.to_string();
        self.db(move |s| s.state(&k)).await.ok().flatten().is_some_and(|v| v == value)
    }

    /// A service's preview seeds after a restart or a takeover: a due one runs, and one a lost
    /// process had started (`starting`, or `running` with its job not on this node) failed as
    /// interrupted, never run twice.
    pub(crate) async fn settle_preview_seeds(self: &Arc<Self>, service: &str) {
        let prefix = format!("preview_seed:{service}/");
        let p = prefix.clone();
        let Ok(rows) = self.db(move |s| s.states_from(&p)).await else { return };
        for (key, value) in rows {
            let Some((env, _)) = key[prefix.len()..].rsplit_once(':') else { continue };
            let Some(rec) = read(&value) else { continue };
            match rec.status {
                SeedStatus::Due => {
                    let (this, sid, en) = (self.clone(), service.to_string(), env.to_string());
                    tokio::spawn(async move { this.preview_seed(&sid, &en).await });
                }
                SeedStatus::Starting | SeedStatus::Running if !rec.job.as_ref().is_some_and(|j| self.running_jobs.lock().contains_key(j)) => {
                    let why = "interrupted: the node running it stopped or the service moved (a data reset runs it again)".to_string();
                    if self.move_seed(service, &key, &value, PreviewSeed::of(SeedStatus::Failed, rec.job.clone(), Some(why.clone()))).await {
                        self.logs.sink(format!("env:{service}/{env}"), Stream::System).line(format!("preview seed failed: {why}"));
                    }
                }
                _ => {}
            }
        }
    }

    /// What an environment shows of its seed (one skipped for want of a command shows nothing).
    pub(crate) async fn preview_seed_of(self: &Arc<Self>, row: &EnvRow) -> Option<PreviewSeed> {
        if !seeds(row) {
            return None;
        }
        let key = seed_key(&row.service, &row.name, row.created_at);
        let value = self.db(move |s| s.state(&key)).await.ok().flatten()?;
        read(&value).filter(|r| r.status != SeedStatus::Skipped || r.error.is_some()).map(|r| PreviewSeed { after: None, claim: None, ..r })
    }

    /// `POST …/environments/{env}/data/reset` (roll previews' reset, any writer's): a preview's
    /// template previews emptied ([`Apps::empty_template_previews`]: a fresh empty volume and new
    /// sealed passwords each, as at their making; one a reset just made that nothing used is kept,
    /// so a reset per linking service empties a shared one once), and its seed set `due` again,
    /// for the next deploy that goes live (its variables hold the new passwords only then). A seed
    /// under way is cancelled first: its record compare-and-sets to `cancelled` and its job stops.
    /// Safe twice; with no template previews nothing is emptied. Only a seed whose job another
    /// process runs (a takeover's, until its settle ends it) is a 409: ask again.
    pub async fn reset_preview_data(self: &Arc<Self>, service: &str, env: &str) -> Result<serde_json::Value> {
        if !env.starts_with("pv-") {
            return Err(Error::BadRequest(format!("{env} isn't a preview's environment (pv-…): only a preview's data is reset")));
        }
        let (sid, e) = (service.to_string(), env.to_string());
        let (svc, row) = self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?))).await?;
        if !row.ephemeral {
            return Err(Error::BadRequest(format!("{env} was kept (not ephemeral): its data is its own")));
        }
        // Which template previews it empties, decided first: a seed due from here waits for what
        // the reset leaves, never one it's about to delete.
        let plan = self.reset_plan(&svc, &row).await?;
        // The seed next: a reset that fails part way leaves it due, and asking again is safe. One
        // under way is cancelled (the reset wins: it would run against what's emptied).
        let key = seed_key(service, env, row.created_at);
        let now = self.db(|s| s.now()).await?;
        let due = PreviewSeed { status: SeedStatus::Due, after: Some(now), ..Default::default() }.value();
        let local: std::collections::HashSet<String> = self.running_jobs.lock().keys().cloned().collect();
        let (k, d) = (key.clone(), due.clone());
        let moved = self
            .db(move |s| {
                let mut moved = Ok(None);
                s.update_state(&k, |old| {
                    moved = Ok(None);
                    let rec = old.and_then(read)?;
                    match rec.status {
                        SeedStatus::Running if !rec.job.as_ref().is_some_and(|j| local.contains(j)) => {
                            moved = Err(());
                            None
                        }
                        SeedStatus::Starting | SeedStatus::Running => {
                            // With the reset's time: a run-again landing before the reset's next
                            // write keeps it, so its run waits for what the reset leaves.
                            let v = PreviewSeed { status: SeedStatus::Cancelled, job: rec.job.clone(), error: Some(CANCELLED.into()), after: Some(now), claim: None }.value();
                            moved = Ok(Some((v.clone(), rec.job)));
                            Some(v)
                        }
                        _ => Some(d.clone()),
                    }
                })?;
                Ok(moved)
            })
            .await?;
        let Ok(cancelled) = moved else {
            return Err(Error::Conflict(format!("{env}'s seed runs in a process that stopped or lost the service: ask again once its new owner ends it")));
        };
        let log = self.logs.sink(format!("env:{service}/{env}"), Stream::System);
        if let Some((was, job)) = cancelled {
            if let Some(t) = job.as_ref().and_then(|j| self.cancels.lock().get(j).cloned()) {
                t.cancel();
            }
            log.line(format!("preview seed {CANCELLED}{}", job.map(|j| format!(" (job {j})")).unwrap_or_default()));
            let k = key.clone();
            self.db(move |s| s.swap_state(&k, &was, &due)).await?;
        }
        let (emptied, said) = self.empty_template_previews(&svc, &row, plan).await?;
        if !emptied.is_empty() {
            log.line(format!("data reset: {} emptied (a new volume and passwords each); the next deploy picks them up", emptied.join(", ")));
        }
        for line in &said {
            log.line(line.clone());
        }
        let seed = self.preview_seed_of(&row).await.map(|r| r.status);
        self.changed(service);
        Ok(serde_json::json!({ "emptied": emptied, "seed": seed, "notes": said }))
    }

    /// `POST …/environments/{env}/preview-seed` (a person's "run it again"; any writer's, who may
    /// run any job there): a `failed` or `cancelled` seed (or a `skipped` one, now that it has a
    /// command and no volume) set `due` again, a compare-and-set from the record it read. It runs
    /// now when the live deployment is the one it would run from (live, awake, nothing on the
    /// way, no change since it went live), else after the next deploy that goes live, as a data
    /// reset's does. One already `due` is left as it is; one that succeeded runs again only on
    /// fresh data (a reset), and one under way is a 409.
    pub async fn seed_again(self: &Arc<Self>, service: &str, env: &str) -> Result<serde_json::Value> {
        if !env.starts_with("pv-") {
            return Err(Error::BadRequest(format!("{env} isn't a preview's environment (pv-…): only a preview has a seed")));
        }
        let (sid, e) = (service.to_string(), env.to_string());
        let (svc, row) = self.db(move |s| Ok((s.service(&sid)?, s.environment(&sid, &e)?))).await?;
        if !seeds(&row) {
            return Err(Error::BadRequest(format!("{env} was kept (not ephemeral): only a preview has a seed")));
        }
        if svc.run.volume.is_some() {
            return Err(Error::Conflict(format!("its seed doesn't run: {VOLUME_SKIP}")));
        }
        match self.seed_command(&svc, &row).await {
            Ok(Some(_)) => {}
            Ok(None) => return Err(Error::Conflict(format!("{} has no preview_seed (run.preview_seed, or roll.toml's [app.run] at the default branch's head)", svc.name))),
            Err(e) => return Err(Error::Conflict(format!("its command wasn't read from the default branch: {e:#}"))),
        }
        let out = self.left_out_templates(&svc, env).await;
        if !out.is_empty() {
            return Err(Error::Conflict(format!("its seed doesn't run: {}", left_out_skip(&out))));
        }
        let k = seed_key(service, env, row.created_at);
        // Read and set in one write: what it was decides, and nothing moves it in between.
        // `Ok(())`: set due; `Err(was)`: left as it was (None: there's no record yet).
        let moved = self
            .db(move |s| {
                let mut moved = Err(None);
                s.update_state(&k, |old| {
                    let rec = old.and_then(read);
                    // Skipped: for want of a command, for a volume or for a database left out,
                    // none so now (checked above).
                    let again = rec.as_ref().is_some_and(|r| matches!(r.status, SeedStatus::Failed | SeedStatus::Cancelled | SeedStatus::Skipped));
                    moved = if again { Ok(()) } else { Err(rec.clone()) };
                    // A data reset's time kept (one it cancelled carries it): its run waits for
                    // the databases the reset leaves, never the ones it deletes.
                    again.then(|| PreviewSeed { after: rec.and_then(|r| r.after), ..Default::default() }.value())
                })?;
                Ok(moved)
            })
            .await?;
        if let Err(was) = moved {
            return match was.map(|r| r.status) {
                None => Err(Error::Conflict(format!("nothing has gone live in {env} yet: its seed runs after its first deploy"))),
                Some(SeedStatus::Due) => Ok(serde_json::json!({ "seed": SeedStatus::Due, "now": false })),
                Some(SeedStatus::Succeeded) => Err(Error::Conflict(format!("{env}'s seed succeeded: a data reset (roll previews' reset) runs it again, on fresh data"))),
                Some(_) => Err(Error::Conflict(format!("{env}'s seed is running: wait for it to end"))),
            };
        }
        let now = self.seed_runs_now(&svc, &row).await;
        let log = self.logs.sink(format!("env:{service}/{env}"), Stream::System);
        log.line(if now { "preview seed due again: it runs now" } else { "preview seed due again: it runs after the next deploy goes live" });
        if now {
            let (this, sid, e) = (self.clone(), service.to_string(), env.to_string());
            tokio::spawn(async move { this.preview_seed(&sid, &e).await });
        }
        self.changed(service);
        Ok(serde_json::json!({ "seed": SeedStatus::Due, "now": now }))
    }

    /// `env`'s seed, skipped while a database it links was left out, set due again (one write, from
    /// what it read; the reset's time kept) now that none is: it runs after the next deploy that
    /// goes live, which carries the database's passwords.
    pub(crate) async fn seed_due_after_left_out(self: &Arc<Self>, svc: &ServiceRow, env: &EnvRow) {
        if !seeds(env) {
            return;
        }
        let k = seed_key(&svc.id, &env.name, env.created_at);
        let set = self.db(move |s| s.update_state(&k, |old| old.and_then(read).filter(|r| r.status == SeedStatus::Skipped && r.error.as_deref().is_some_and(|e| e.starts_with(LEFT_OUT_SKIP))).map(|r| PreviewSeed { after: r.after, ..Default::default() }.value()))).await;
        if let Ok(Some(_)) = set {
            self.logs.sink(format!("env:{}/{}", svc.id, env.name), Stream::System).line("preview seed due again: its linked databases are up; it runs after the next deploy goes live");
            self.changed(&svc.id);
        }
    }

    /// Whether the environment's live deployment is the one a seed set due now would run from:
    /// one is live and awake, none is on the way, and nothing changed since it went live (else
    /// the next deploy's switch runs it, with what that deploy carries).
    async fn seed_runs_now(self: &Arc<Self>, svc: &ServiceRow, row: &EnvRow) -> bool {
        let Some(active) = row.active.clone() else { return false };
        let (sid, e) = (svc.id.clone(), row.name.clone());
        let on_the_way = self.db(move |s| Ok(s.pending_deployments(&sid)?.iter().any(|d| d.environment == e))).await.unwrap_or(true);
        if on_the_way || self.needs_deploy(svc, row, &active).await.unwrap_or(true) {
            return false;
        }
        self.load_live(&svc.id, &row.name).await.is_ok_and(|l| !l.paused())
    }
}

fn read(value: &str) -> Option<PreviewSeed> {
    serde_json::from_str(value).ok()
}
