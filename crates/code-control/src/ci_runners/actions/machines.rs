//! The machines of GitHub jobs: made as jobs come, told what they are once GitHub registered
//! their runner, and deleted the moment their job ends.
//!
//! Making the machine and registering its runner go on at once, and the machine asks for its
//! runner's config when it's up ([`Code::action_task`]), so a job waits for the slower of the two,
//! not for both.

use super::sets::{Listening, Set};
use super::store::{self, Reach, Runner, State};
use super::{ActionsConfig, SIZES};
use crate::agents::sandbox::{BackendError, ROLL_ACCOUNT, SandboxBackend, SandboxSpec, Size, Tier};
use crate::ci_runners::hosted::GB_PER_VCPU;
use crate::ci_runners::share;
use crate::{Code, hash_token};
use gh_scaleset::{ApiErrorKind, Error, JobCompleted, JobStarted};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const DISK_GB: u32 = 100;
/// A machine no job came to in this long goes, and its runner with it: its job was cancelled, or
/// taken by another.
const UNUSED: i64 = 10 * 60_000;
/// One the machines service never answered about is looked for this long.
const LOST: i64 = 10 * 60_000;
/// How long a job may have run when its owner's spend cap, or free minutes, are reached: a longer
/// one is stopped, or it would go on for days.
const PAST_CAP: i64 = 30 * 60_000;
/// How long a machine's question for its task is held.
const HELD: Duration = Duration::from_secs(45);
const SWEEP: &str = "ci:actions:sweep";
/// GitHub holds registrations back once one takes this long.
const SLOW: Duration = Duration::from_secs(3);
/// How long a repository's default branch is remembered.
const BRANCH_FOR: Duration = Duration::from_secs(600);

fn seal_scope(id: &str) -> String {
    format!("gh-runner:{id}")
}

/// A new machine's row, and its token.
pub(super) fn new_row(installation: u64, owner_id: &str, account: &str, label: &str, vcpus: u32, state: State) -> (Runner, String) {
    let token = format!("rlca_{}", crate::chatops::random_hex(24));
    let now = code_sql::now_ms();
    let row = Runner {
        id: crate::new_id("ghr"),
        installation,
        owner_id: owner_id.into(),
        account: account.into(),
        label: label.into(),
        vcpus,
        token_hash: hash_token(&token),
        backend_id: None,
        state,
        created_at: now,
        state_at: now,
        name: None,
        jit: None,
        repo: None,
        run_id: None,
        started_at: None,
        scope: None,
    };
    (row, token)
}

fn spec(cfg: &ActionsConfig, id: &str, token: String, vcpus: u32) -> SandboxSpec {
    SandboxSpec {
        id: id.into(),
        name: id.into(),
        size: Size { name: format!("ci-{vcpus}"), cpu: vcpus, memory_gb: vcpus * GB_PER_VCPU, disk_gb: DISK_GB, tier: Tier::Vm, cost: None },
        env: BTreeMap::from([("ROLL_API_URL".to_string(), cfg.api.clone()), ("ROLL_CI_ACTIONS_MACHINE".into(), id.into()), ("ROLL_CI_ACTIONS_TOKEN".into(), token)]),
        // roll's own: a job's price is roll CI's, never also a machine's.
        account: ROLL_ACCOUNT.into(),
        copy_of: None,
        unset: Vec::new(),
    }
}

/// What a machine that asks for its task is told.
pub(super) enum Task {
    Run(String),
    /// Nothing yet: ask again.
    Wait,
    Gone,
}

impl Code {
    /// The machine of row `id` and its GitHub runner; `token` is `None` for one that was booted
    /// already.
    pub(super) async fn make_action_machine(self: Arc<Self>, set: Arc<Set>, id: String, token: Option<String>) {
        let Some((a, cfg)) = self.actions() else { return };
        // While roll's machines are full most tries come to nothing: GitHub, which lets an organisation
        // register so many runners, hears only of machines there are.
        let first = token.is_some() && share::full(self.db.sql()).unwrap_or(false);
        let made = async {
            let Some(token) = token else { return Ok(()) };
            if !first && set.org.slow.load(Ordering::Relaxed) {
                // Not worth a machine that sits there: its runner comes first.
                while store::by_id(self.db.sql(), &id).ok().flatten().is_some_and(|r| r.state == State::Making && r.jit.is_none()) {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
            let made = self.boot(&*a.backend, cfg, &id, token, set.vcpus).await;
            if made.as_ref().is_err_and(BackendError::no_room) {
                // Refused, so nothing was made, and its runner isn't registered any more either.
                let _ = store::delete(self.db.sql(), &id);
            }
            made
        };
        let registered = self.register(&set, &id);
        let (made, registered) = match first {
            true => match made.await {
                Ok(()) => (Ok(()), registered.await),
                Err(e) => (Err(e), Err(String::new())),
            },
            false => tokio::join!(made, registered),
        };
        let why = match (made, registered) {
            (Ok(()), Ok(_)) => {
                if set.queued.load(Ordering::Relaxed)
                    && let Err(e) = share::got(self.db.sql(), &set.who())
                {
                    tracing::warn!(runner = %id, error = %e, "GitHub Actions: a machine was had");
                }
                return;
            }
            (Err(e), registered) if e.no_room() => {
                // Its job waits at GitHub for its account's next turn.
                set.queued.store(true, Ordering::Relaxed);
                if let Err(e) = share::refused(self.db.sql(), &set.who()) {
                    tracing::warn!(runner = %id, error = %e, "GitHub Actions: roll's machines are full");
                }
                if let Ok(runner) = registered {
                    let _ = set.org.client.remove_runner(runner).await;
                }
                return set.more.notify_one();
            }
            (Err(e), _) => format!("its machine: {e}"),
            (_, Err(e)) => format!("its runner: {e}"),
        };
        tracing::warn!(runner = %id, installation = set.org.installation, label = set.label, why, "GitHub Actions: a job's machine couldn't be had");
        self.finish_action(&id, code_sql::now_ms()).await;
    }

    async fn boot(&self, backend: &dyn SandboxBackend, cfg: &ActionsConfig, id: &str, token: String, vcpus: u32) -> Result<(), BackendError> {
        let Some((a, _)) = self.actions() else { return Ok(()) };
        let _one = a.making.acquire().await.map_err(|_| BackendError::Transient("roll is stopping".into()))?;
        let there = backend.create_missing(&spec(cfg, id, token, vcpus)).await?;
        if !store::made(self.db.sql(), id, &there).map_err(|e| BackendError::Transient(e.to_string()))? {
            // Let go while it was made: the sweep may have been past it already, or tries again.
            if let Err(e) = backend.delete(&there).await {
                tracing::warn!(runner = id, error = %e, "GitHub Actions: deleting a machine (tried again)");
            }
        }
        Ok(())
    }

    /// Register `id`'s runner at GitHub and keep its config for the machine to ask for. GitHub's id
    /// of it.
    async fn register(&self, set: &Set, id: &str) -> Result<i64, String> {
        let sealer = self.ai.sealer.as_ref().ok_or("no ROLL_SECRET_KEY")?;
        let mut tries = 0;
        loop {
            tries += 1;
            // A new name each time: GitHub may have registered the last one and its answer got lost.
            let name = format!("roll-{}-{tries}", id.trim_start_matches("ghr_"));
            // Before GitHub knows it: a job may start before its answer is read here.
            if !store::named(self.db.sql(), id, &name).map_err(|e| e.to_string())? {
                return Err("let go meanwhile".into());
            }
            let began = Instant::now();
            match set.org.client.jit_config(set.id, &name, "_work").await {
                Ok(jit) => {
                    set.org.slow.store(began.elapsed() > SLOW, Ordering::Relaxed);
                    let sealed = sealer.seal(&seal_scope(id), jit.encoded.expose());
                    if !store::ready(self.db.sql(), id, &sealed).map_err(|e| e.to_string())? {
                        let _ = set.org.client.remove_runner(jit.runner.id).await;
                        return Err("let go meanwhile".into());
                    }
                    return Ok(jit.runner.id);
                }
                Err(e) if tries < 4 && (e.is_transient() || matches!(e, Error::Api { kind: ApiErrorKind::RunnerExists, .. })) => {
                    set.org.slow.store(true, Ordering::Relaxed);
                    let wait = match e {
                        Error::RateLimited { retry_after, .. } => retry_after.unwrap_or(Duration::from_secs(60)),
                        _ => Duration::from_secs(1),
                    };
                    tokio::time::sleep(wait.min(Duration::from_secs(300))).await;
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    /// The machine whose token this is.
    pub(super) fn action_machine(&self, id: &str, token: &str) -> crate::Result<Option<Runner>> {
        Ok(store::by_token(self.db.sql(), &hash_token(token), id)?)
    }

    /// What machine `id` is to run: held until it's known, for most of a minute.
    pub(super) async fn action_task(&self, id: &str, token: &str) -> crate::Result<Task> {
        let until = Instant::now() + HELD;
        loop {
            let Some(r) = self.action_machine(id, token)? else { return Ok(Task::Gone) };
            if let Some(sealed) = &r.jit {
                let sealer = self.ai.sealer.as_ref().ok_or_else(|| crate::Error::Unavailable("no ROLL_SECRET_KEY".into()))?;
                let jit = sealer.open(&seal_scope(&r.id), sealed).map_err(|e| crate::Error::Internal(anyhow::anyhow!("a runner's config: {e}")))?;
                return Ok(Task::Run(jit));
            }
            if Instant::now() >= until {
                return Ok(Task::Wait);
            }
            // Hundreds may wait booted; one a job waits for is told sooner.
            tokio::time::sleep(Duration::from_millis(if r.state == State::Spare { 500 } else { 150 })).await;
        }
    }

    /// GitHub: a job started on one of `org`'s runners.
    pub(super) async fn action_started(self: &Arc<Self>, org: &Listening, job: &JobStarted) {
        let r = match store::by_name(self.db.sql(), &job.runner_name) {
            Ok(Some(r)) if r.installation == org.installation => r,
            Ok(_) => return,
            Err(e) => return tracing::warn!(runner = %job.runner_name, error = %e, "GitHub Actions: a job started"),
        };
        let now = code_sql::now_ms();
        let at = job.job.runner_assign_time.map_or(now, |t| t.timestamp_millis()).clamp(r.created_at.min(now), now);
        let (owner, repo) = (job.job.owner_name.clone(), job.job.repository_name.clone());
        match store::started(self.db.sql(), &r.id, &format!("{owner}/{repo}"), job.job.workflow_run_id, at) {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => return tracing::warn!(runner = %r.id, error = %e, "GitHub Actions: a job started"),
        }
        // Not in the listener's way: the job's first cache call waits for it instead.
        let (code, run) = (self.clone(), job.job.workflow_run_id);
        tokio::spawn(async move {
            let reach = code.action_reach(r.installation, &owner, &repo, run).await;
            if let Err(e) = store::reaches(code.db.sql(), &r.id, &reach) {
                tracing::warn!(runner = %r.id, error = %e, "GitHub Actions: what a job may reach");
            }
        });
    }

    /// GitHub: a job of one of the installation's runners ended.
    pub(super) async fn action_completed(self: &Arc<Self>, installation: u64, job: &JobCompleted) {
        match store::by_name(self.db.sql(), &job.runner_name) {
            Ok(Some(r)) if r.installation == installation => {
                let now = code_sql::now_ms();
                self.finish_action(&r.id, job.job.finish_time.map_or(now, |t| t.timestamp_millis().min(now))).await;
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(runner = %job.runner_name, error = %e, "GitHub Actions: a job ended"),
        }
    }

    /// Machine `id` is done, or not wanted: billed for its job, and deleted.
    pub(super) async fn finish_action(self: &Arc<Self>, id: &str, at: i64) {
        match store::finish(self.db.sql(), id, at, self.roll_billing().is_some()) {
            Ok(true) => {
                let (code, id) = (self.clone(), id.to_string());
                tokio::spawn(async move { code.delete_action_machine(&id).await });
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(runner = id, error = %e, "GitHub Actions: ending a machine (tried again)"),
        }
    }

    /// Delete it at the machines service, then its row: a failure keeps the row, and the sweep
    /// tries again.
    async fn delete_action_machine(&self, id: &str) {
        let Some((a, _)) = self.actions() else { return };
        let Ok(Some(r)) = store::by_id(self.db.sql(), id) else { return };
        let there = match r.backend_id {
            Some(b) => Ok(Some(b)),
            // Its create may have been answered after all, or its answer lost.
            None => a.backend.find(id).await,
        };
        let gone = match there {
            Ok(Some(b)) => a.backend.delete(&b).await,
            Ok(None) if code_sql::now_ms() - r.created_at < LOST => return,
            Ok(None) => Ok(()),
            Err(e) => Err(e),
        };
        match gone {
            Ok(()) => {
                let _ = store::delete(self.db.sql(), id);
            }
            Err(e) => tracing::warn!(runner = id, error = %e, "GitHub Actions: deleting a machine (tried again)"),
        }
    }

    /// On one node, once a minute: what's left to delete, machines no job came to, machines that
    /// went away under their job, and the ones kept booted.
    pub(super) async fn sweep_actions(self: &Arc<Self>) {
        let Some((a, cfg)) = self.actions() else { return };
        let c = self.clone();
        if !tokio::task::spawn_blocking(move || c.singleton(SWEEP)).await.unwrap_or(false) {
            return;
        }
        let (db, now) = (self.db.sql(), code_sql::now_ms());
        for r in store::in_state(db, State::Going, now - 30_000, 500).unwrap_or_default() {
            self.delete_action_machine(&r.id).await;
        }
        for r in store::in_state(db, State::Making, now - UNUSED, 500).unwrap_or_default() {
            tracing::info!(runner = %r.id, "GitHub Actions: no job came to a machine");
            self.finish_action(&r.id, now).await;
        }
        // The spend cap holds for what runs already too.
        for r in store::in_state(db, State::Busy, now - PAST_CAP, 20_000).unwrap_or_default() {
            if let Some(why) = self.ci_refused(&r.owner_id) {
                tracing::info!(runner = %r.id, owner = %r.owner_id, why = why.says(), "GitHub Actions: a long job is stopped");
                self.finish_action(&r.id, now).await;
            }
        }
        // Ones that aren't there any more: their server went, or the job powered it off.
        match a.backend.tagged().await {
            Ok(there) => {
                let there: HashSet<String> = there.into_iter().map(|t| t.sandbox_id).collect();
                for state in [State::Making, State::Busy, State::Spare] {
                    for r in store::in_state(db, state, now - 120_000, 20_000).unwrap_or_default() {
                        if r.backend_id.is_some() && !there.contains(&r.id) {
                            self.finish_action(&r.id, now).await;
                        }
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "GitHub Actions: listing machines"),
        }
        // Room there isn't is no room for ones nobody has a job for.
        if !share::full(db).unwrap_or(false) {
            for (vcpus, most) in cfg.spares.clone() {
                self.keep_spares(vcpus, most).await;
            }
        }
        if let Some(cache) = self.actions_cache()
            && let Err(e) = cache.sweep().await
        {
            tracing::warn!(error = %e, "GitHub Actions: sweeping the cache");
        }
    }

    async fn keep_spares(self: &Arc<Self>, vcpus: u32, most: u32) {
        let label = SIZES.iter().find(|(_, v)| *v == vcpus).map_or("roll", |(l, _)| l);
        for _ in 0..most {
            let (row, token) = new_row(0, "", "", label, vcpus, State::Spare);
            if !store::insert_spare(self.db.sql(), &row, most).unwrap_or(false) {
                return;
            }
            let code = self.clone();
            tokio::spawn(async move {
                let Some((a, cfg)) = code.actions() else { return };
                if let Err(e) = code.boot(&*a.backend, cfg, &row.id, token, vcpus).await {
                    tracing::warn!(runner = %row.id, error = %e, "GitHub Actions: a machine to keep booted");
                    code.finish_action(&row.id, code_sql::now_ms()).await;
                }
            });
        }
    }

    /// What the job of a workflow run may read and write in the cache, by GitHub's own rules: its
    /// branch's entries and the default branch's, and only its branch's to write. A fork's run
    /// writes where nobody else reads. When GitHub can't be asked, the job has a place of its own.
    async fn action_reach(&self, installation: u64, owner: &str, repo: &str, run: i64) -> Reach {
        let alone = |read| Reach { write: format!("run:{run}"), read, trusted: false };
        let Some(hub) = self.github_hub() else { return alone(Vec::new()) };
        let base = match self.github_default_branch(installation, owner, repo).await {
            Some(b) => vec![format!("refs/heads/{b}")],
            None => Vec::new(),
        };
        match hub.client.workflow_run(installation, owner, repo, run.max(0) as u64).await {
            Ok(r) => reach_of(&r, owner, repo, base),
            Err(e) => {
                tracing::warn!(owner, repo, run, error = %e, "GitHub Actions: reading a run; its job's cache is its own");
                alone(base)
            }
        }
    }

    async fn github_default_branch(&self, installation: u64, owner: &str, repo: &str) -> Option<String> {
        let (a, _) = self.actions()?;
        let name = format!("{owner}/{repo}").to_ascii_lowercase();
        if let Some((at, b)) = a.branches.lock().get(&name)
            && at.elapsed() < BRANCH_FOR
        {
            return Some(b.clone());
        }
        let b = self.github_hub()?.client.repository(installation, owner, repo).await.ok()?.default_branch?;
        let mut all = a.branches.lock();
        if all.len() > 50_000 {
            all.clear();
        }
        all.insert(name, (Instant::now(), b.clone()));
        Some(b)
    }
}

fn reach_of(r: &code_github::model::WorkflowRun, owner: &str, repo: &str, base: Vec<String>) -> Reach {
    let own = r.head_repository.as_ref().is_some_and(|h| h.full_name.eq_ignore_ascii_case(&format!("{owner}/{repo}")));
    match (&r.head_branch, own) {
        (Some(b), true) => {
            // A pull request's base branch before the default one.
            let mut read: Vec<String> = r.pull_requests.iter().filter_map(|p| Some(format!("refs/heads/{}", p.base.as_ref()?.name))).take(1).collect();
            read.extend(base);
            Reach { write: format!("refs/heads/{b}"), read, trusted: true }
        }
        // A fork's, or one GitHub says too little about: kept to the branch it came from.
        (b, _) => {
            let from = r.head_repository.as_ref().map_or("", |h| h.full_name.as_str());
            Reach { write: format!("fork:{from}:{}", b.as_deref().unwrap_or_default()), read: base, trusted: false }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fork_writes_only_where_nobody_else_reads() {
        let run = |json: serde_json::Value| serde_json::from_value::<code_github::model::WorkflowRun>(json).unwrap();
        let main = || vec!["refs/heads/main".to_string()];
        let own = run(serde_json::json!({ "id": 1, "event": "pull_request", "head_branch": "fix", "head_repository": { "id": 1, "name": "app", "full_name": "Acme/App" }, "pull_requests": [{ "number": 3, "base": { "ref": "next" } }] }));
        assert_eq!(reach_of(&own, "acme", "app", main()), Reach { write: "refs/heads/fix".into(), read: vec!["refs/heads/next".into(), "refs/heads/main".into()], trusted: true });
        // A fork's branch may be called main too.
        let fork = run(serde_json::json!({ "id": 1, "event": "pull_request_target", "head_branch": "main", "head_repository": { "id": 2, "name": "app", "full_name": "someone/app" }, "pull_requests": [] }));
        assert_eq!(reach_of(&fork, "acme", "app", main()), Reach { write: "fork:someone/app:main".into(), read: main(), trusted: false });
        // Its repository was deleted since.
        let lost = run(serde_json::json!({ "id": 1, "event": "pull_request", "head_branch": "main", "head_repository": null }));
        assert!(!reach_of(&lost, "acme", "app", main()).trusted);
    }
}
