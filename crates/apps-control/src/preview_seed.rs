//! A preview's first-deploy command (`run.preview_seed`, roll.toml `[app.run] preview_seed`;
//! Heroku review apps' `scripts.postdeploy`, Render's `initialDeployHook`): once in a preview
//! (`pv-`, ephemeral) environment after its first deploy goes live, as a job (`job:<id>`'s log,
//! its row in the environment's jobs) with the preview's own variables.
//!
//! Once per environment as made: the switch that puts an environment's first deployment live
//! writes its record (`due`) in the same transaction ([`crate::store::Switch::seed`]), and only
//! the service's owner moves it on (`starting`, `running`, then how it ended). A restart or a
//! takeover resumes a `due` one from [`Apps::resume_service`] and calls one it finds `starting` or
//! `running` interrupted, never running it again. A new environment of the same name is made
//! with a new `created_at`, so it's a new record.
//!
//! The command is always the repo's own: the service's settings with `roll.toml` read at the
//! default branch's head on top (the landing rules' "read from the default branch's head"), never
//! the change being previewed, so a fork's preview runs it too and can't choose it. A failure is
//! said in the environment's log, on the preview (`Environment.preview_seed`) and as `job.failed`
//! (`command: preview_seed`); the deploy stays live either way.

use crate::config::{Apply, EnvScope};
use crate::logs::Stream;
use crate::model::{RunStatus, Source};
use crate::store::{EnvRow, ServiceRow};
use crate::Apps;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Where a preview's seed is: what its record holds and the environment shows.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct PreviewSeed {
    pub status: SeedStatus,
    /// The job that runs it (`job_…`), once there's one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    /// Why it failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SeedStatus {
    /// Its first deploy went live; the owner hasn't started it yet.
    #[default]
    Due,
    Starting,
    Running,
    Succeeded,
    Failed,
    /// No command at the default branch's head when it went live: nothing ran (nor will).
    Skipped,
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
        serde_json::to_string(&PreviewSeed { status, job, error }).unwrap_or_default()
    }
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
        // Due → starting in one write: one caller on one node goes on.
        let k = key.clone();
        let claimed = self.db(move |s| s.update_state(&k, |old| old.and_then(read).filter(|r| r.status == SeedStatus::Due).map(|_| PreviewSeed::of(SeedStatus::Starting, None, None)))).await;
        if !matches!(claimed, Ok(Some(_))) {
            return;
        }
        let log = self.logs.sink(format!("env:{service}/{env}"), Stream::System);
        let cmd = match self.seed_command(&svc, &row).await {
            Ok(Some(cmd)) => cmd,
            Ok(None) => {
                self.end_seed(&key, PreviewSeed::of(SeedStatus::Skipped, None, None)).await;
                return;
            }
            Err(e) => {
                self.seed_failed(service, env, &key, format!("its command wasn't read from the default branch: {e:#}")).await;
                return;
            }
        };
        let (job, task) = match self.start_job_watched(service, env, serde_json::json!({ "command": cmd })).await {
            Ok(started) => started,
            Err(e) => {
                self.seed_failed(service, env, &key, format!("its job didn't start: {e}")).await;
                return;
            }
        };
        log.line(format!("preview seed: {cmd} (job {})", job.id));
        self.end_seed(&key, PreviewSeed::of(SeedStatus::Running, Some(job.id.clone()), None)).await;
        self.changed(service);
        let (this, sid, en, id) = (self.clone(), service.to_string(), env.to_string(), job.id.clone());
        tokio::spawn(async move {
            let (status, code) = task.await.unwrap_or((RunStatus::Failed, None));
            if status == RunStatus::Succeeded {
                this.logs.sink(format!("env:{sid}/{en}"), Stream::System).line(format!("preview seed done (job {id})"));
                this.end_seed(&key, PreviewSeed::of(SeedStatus::Succeeded, Some(id), None)).await;
            } else {
                // The job's own failure is its `job.failed` already: said here, not again.
                let why = format!("{}{}", status.as_str(), code.map(|c| format!(" (exit {c})")).unwrap_or_default());
                this.logs.sink(format!("env:{sid}/{en}"), Stream::System).line(format!("preview seed failed: {why} (job {id}); the deployment stays live"));
                this.end_seed(&key, PreviewSeed::of(SeedStatus::Failed, Some(id), Some(why))).await;
            }
            this.changed(&sid);
        });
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
            Source::Image { .. } | Source::Upload => None,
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

    async fn seed_failed(self: &Arc<Self>, service: &str, env: &str, key: &str, why: String) {
        self.logs.sink(format!("env:{service}/{env}"), Stream::System).line(format!("preview seed failed: {why}; the deployment stays live"));
        let (sid, en, data) = (service.to_string(), env.to_string(), serde_json::json!({ "command": "preview_seed", "error": why }));
        let _ = self.db(move |s| s.add_event("job.failed", &sid, &en, None, &data)).await;
        self.end_seed(key, PreviewSeed::of(SeedStatus::Failed, None, Some(why))).await;
        self.changed(service);
    }

    /// The record moved on, only while it's there (a deleted environment's stays gone).
    async fn end_seed(self: &Arc<Self>, key: &str, value: String) {
        let k = key.to_string();
        let _ = self.db(move |s| s.update_state(&k, |old| old.map(|_| value.clone()))).await;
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
                    let why = "interrupted: the node running it stopped or the service moved; it doesn't run again".to_string();
                    self.logs.sink(format!("env:{service}/{env}"), Stream::System).line(format!("preview seed failed: {why}"));
                    self.end_seed(&key, PreviewSeed::of(SeedStatus::Failed, rec.job.clone(), Some(why))).await;
                }
                _ => {}
            }
        }
    }

    /// What an environment shows of its seed (a skipped one shows nothing).
    pub(crate) async fn preview_seed_of(self: &Arc<Self>, row: &EnvRow) -> Option<PreviewSeed> {
        if !seeds(row) {
            return None;
        }
        let key = seed_key(&row.service, &row.name, row.created_at);
        let value = self.db(move |s| s.state(&key)).await.ok().flatten()?;
        read(&value).filter(|r| r.status != SeedStatus::Skipped)
    }
}

fn read(value: &str) -> Option<PreviewSeed> {
    serde_json::from_str(value).ok()
}
