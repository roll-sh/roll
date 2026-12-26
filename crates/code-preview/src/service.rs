//! What triggers checks and previews.
//!
//! - **Changes**: every new head of an open change runs the repo's checks against that head, as
//!   roll CI decides them (`code_control::ci`, docs/code/ci-decisions.md: skipped when nothing
//!   they read changed, a pass on the same inputs reused, left to a later stage by history).
//!   Results land on the change, and a result for a head the change has moved past is dropped.
//!   With `[preview] auto`, the change also gets a preview, which sleeps until visited.
//! - **Post-merge**: landings on a repo's default branch run its checks on the new head. While a
//!   run is going, later landings coalesce into one more run on the latest head, so a repo
//!   landing thousands of changes an hour runs checks back to back, not thousands of times. A
//!   tree the merge queue (or a change's head) already passed isn't run again. A failure opens
//!   one `broken-main` work item (P0) for an agent to pick up. The item closes itself when checks
//!   pass again, unless an agent already claimed it.
//! - A change that lands or closes loses its preview (and its data branches).

use crate::config::{FILE, RollToml};
use code_control::Code;
use code_control::ci::reports::Reports;
use code_control::ci::{Job, RollTomlAt, Stage};
use code_control::broken::Source;
use code_control::Runner;
use code_control::cluster::RepoOwnership;
use code_control::model::{Change, ChangeState, Check, CheckStatus, RepoRow};
use code_store::{ChangesetId, Landed};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;
use tracing::{info, warn};

pub use code_control::broken::BROKEN_MAIN;

pub struct Service {
    code: Arc<Code>,
    runner: Arc<dyn Runner>,
    /// The head each open change last had checks started for.
    started: Mutex<HashMap<String, String>>,
    /// Post-merge runs per repo: whether one is going, and the newest head waiting for the next.
    main: Mutex<HashMap<String, MainRun>>,
    /// Finished changes whose preview is being removed: one removal at a time, however many
    /// `change` events say the change finished (a check reported late re-sends its state).
    removing: Mutex<std::collections::HashSet<String>>,
    behind: Mutex<Behind>,
}

/// Catching up with changes whose events this node missed ([`Service::catch_up`]).
#[derive(Default)]
struct Behind {
    looking: bool,
    /// More was missed since the look began.
    again: bool,
}

#[derive(Default)]
struct MainRun {
    running: bool,
    pending: Option<ChangesetId>,
    /// When the last run started, if it left the default branch green.
    green_at: Option<std::time::Instant>,
}

impl Service {
    pub fn new(code: Arc<Code>, runner: Arc<dyn Runner>) -> Arc<Service> {
        Arc::new(Service { code, runner, started: Mutex::new(HashMap::new()), main: Mutex::new(HashMap::new()), removing: Mutex::default(), behind: Mutex::default() })
    }

    fn work_dir(&self) -> PathBuf {
        self.code.config.home.join("code").join("checks")
    }

    /// Follow changes and landings until the control plane goes away. In a cluster, only for
    /// the repos this node owns: a repo taken over resumes its checks here.
    pub fn start(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        // Subscribe before anything else, so nothing that happens while we clean up is missed.
        let mut changes = this.code.subscribe();
        let mut landed = this.code.store.subscribe_all();
        let mut ownership = this.code.subscribe_ownership();
        let clustered = this.code.cluster().is_some();
        let dir = self.work_dir();
        tokio::spawn(async move {
            let _ = tokio::fs::remove_dir_all(&dir).await;
            this.runner.remove_leftovers().await;
            // Run records past what a repo keeps go, on the repo's owner (an hourly look, so a
            // quiet repo's old records go too).
            this.code.start_ci_pruning();
            if !clustered {
                // Runs the old process had going ended with it: their records say so.
                this.code.ci_runs_lost(None).await;
                this.recover();
            }
            loop {
                tokio::select! {
                    ev = changes.recv() => match ev {
                        Ok(ev) if ev.kind == "change" && this.code.owns_repo(&ev.repo_id) => this.on_change(&ev.data),
                        Ok(_) => {}
                        // More came at once than it could follow: what it missed is in the database.
                        Err(RecvError::Lagged(n)) => {
                            warn!(missed = n, "following changes fell behind: looking for heads whose checks didn't start");
                            this.catch_up();
                        }
                        Err(RecvError::Closed) => return,
                    },
                    ev = landed.recv() => match ev {
                        Ok(l) if this.code.owns_repo(&l.repo) => this.on_landed(l),
                        Ok(_) => {}
                        Err(RecvError::Lagged(n)) => {
                            warn!(missed = n, "post-merge checks fell behind on landings: looking for default branches that weren't checked");
                            let this = this.clone();
                            tokio::task::spawn_blocking(move || this.recover_mains());
                        }
                        Err(RecvError::Closed) => return,
                    },
                    Some(o) = ownership.recv() => match o {
                        RepoOwnership::Acquired(repo) => this.resume_repo(&repo),
                        // What a runner keeps for a repo lives only on its owner.
                        RepoOwnership::Lost(repo) => {
                            let runner = this.runner.clone();
                            tokio::spawn(async move { runner.drop_repo(&repo).await });
                        }
                    }
                }
            }
        })
    }

    /// A repo this node just took over: checks that were queued or running on the node that had
    /// it run again here, and so do the default branch's if its head wasn't checked green.
    pub fn resume_repo(self: &Arc<Self>, repo_id: &str) {
        // Runs the node that had it left going are lost, unless that node still finishes them.
        let (code, repo) = (self.code.clone(), repo_id.to_string());
        tokio::spawn(async move {
            code.ci_runs_lost(Some(&repo)).await;
            code.ci_prune(&repo).await;
        });
        let open = match self.code.db.changes(repo_id, Some(ChangeState::Open), 10_000) {
            Ok(open) => open,
            Err(e) => return warn!(repo = %repo_id, error = %e, "listing open changes to resume their checks"),
        };
        for c in open {
            let interrupted =
                c.checks.iter().any(|k| k.source == "runner" && matches!(k.status, CheckStatus::Queued | CheckStatus::Running));
            if interrupted && let Ok(data) = serde_json::to_value(&c) {
                info!(change = %c.id, "resuming checks interrupted by a move to this node");
                self.started.lock().remove(&c.id);
                self.on_change(&data);
            }
        }
        self.resume_main(repo_id);
    }

    /// The default branch's head runs its checks again unless it was checked green: its run (or
    /// roll's retries of it) didn't outlive the process or the move.
    fn resume_main(self: &Arc<Self>, repo_id: &str) {
        let Ok(r) = self.code.repo_by_id(repo_id) else { return };
        let Ok(Some(head)) = self.code.head(&r) else { return };
        let last_green = self.code.db.repo_queue(repo_id).ok().and_then(|q| q.last_green);
        if last_green.as_deref() != Some(code_control::cs_id(&head).as_str()) {
            self.run_main(r, head);
        }
    }

    /// After a restart: checks that were queued or running died with the old process (their
    /// containers are gone), so run them again on each open change's current head.
    pub fn recover(self: &Arc<Self>) {
        let open = match self.code.db.open_changes(10_000) {
            Ok(open) => open,
            Err(e) => return warn!(error = %e, "listing open changes to resume their checks"),
        };
        for c in open {
            let interrupted =
                c.checks.iter().any(|k| k.source == "runner" && matches!(k.status, CheckStatus::Queued | CheckStatus::Running));
            if interrupted && let Ok(data) = serde_json::to_value(&c) {
                info!(change = %c.id, "resuming checks interrupted by a restart");
                self.on_change(&data);
            }
        }
        self.recover_mains();
    }

    /// Default branches here whose head wasn't checked green (roll was retrying it, it was still
    /// running, or its landing was missed) are checked again, as on a takeover; a red one already
    /// has its item.
    fn recover_mains(self: &Arc<Self>) {
        match self.code.db.repos(None) {
            Ok(repos) => {
                for r in repos.into_iter().filter(|r| self.code.owns_repo(&r.id)) {
                    let open = self.code.open_broken_main(&r, Source::Runner).map(|o| !o.is_empty()).unwrap_or(false);
                    if !open {
                        self.resume_main(&r.id);
                    }
                }
            }
            Err(e) => warn!(error = %e, "listing repos to resume their default branch's checks"),
        }
    }

    /// Start the checks of every open change here that hasn't heard of any: what a burst of events
    /// made this node miss. One look at a time, and one more when another was asked for meanwhile.
    fn catch_up(self: &Arc<Self>) {
        {
            let mut behind = self.behind.lock();
            if behind.looking {
                behind.again = true;
                return;
            }
            behind.looking = true;
        }
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                let at = this.clone();
                let missed = tokio::task::spawn_blocking(move || at.code.db.unchecked_changes(10_000)).await;
                match missed {
                    Ok(Ok(missed)) => {
                        for c in missed.into_iter().filter(|c| this.code.owns_repo(&c.repo_id)) {
                            if let Ok(data) = serde_json::to_value(&c) {
                                this.on_change(&data);
                            }
                        }
                    }
                    Ok(Err(e)) => warn!(error = %e, "listing open changes to catch up with them"),
                    Err(_) => {}
                }
                // The burst goes on: once a few seconds is enough.
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                let mut behind = this.behind.lock();
                if !std::mem::take(&mut behind.again) {
                    behind.looking = false;
                    return;
                }
            }
        });
    }

    fn on_change(self: &Arc<Self>, data: &Value) {
        let s = |k: &str| data.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        let (id, head, state) = (s("id"), s("head"), s("state"));
        match ChangeState::parse(&state) {
            Some(over @ (ChangeState::Landed | ChangeState::Closed)) => {
                self.started.lock().remove(&id);
                // A landed one's go on: their passes stand for the same tree on the default branch.
                if over == ChangeState::Closed && let Some(repo) = data.get("repo_id").and_then(Value::as_str) {
                    self.code.ci_closed(repo, &id);
                }
                if !data.get("preview").is_none_or(Value::is_null) && self.removing.lock().insert(id.clone()) {
                    let this = self.clone();
                    tokio::spawn(async move {
                        let code = &this.code;
                        // Read when it runs: a removal that just finished left no preview.
                        if let Ok(c) = code.change_or_404(&id)
                            && c.preview.is_some()
                            && let Ok(r) = code.repo_by_id(&c.repo_id)
                            && let Err(e) = code.delete_preview(&r, &c).await
                        {
                            warn!(change = %id, error = %e, "removing a finished change's preview");
                        }
                        this.removing.lock().remove(&id);
                    });
                }
            }
            // A fork's pull request: running its code (with the repo's data) waits for a writer.
            Some(ChangeState::Open | ChangeState::Queued)
                if data.get("trusted").and_then(Value::as_bool) == Some(false)
                    && data.get("run_approved").and_then(Value::as_bool) != Some(true) => {}
            Some(ChangeState::Open | ChangeState::Queued) => {
                {
                    let mut started = self.started.lock();
                    if started.get(&id) == Some(&head) {
                        return;
                    }
                    if started.len() > 100_000 {
                        started.clear();
                    }
                    started.insert(id.clone(), head.clone());
                }
                let this = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = this.check_change(&id, &head).await {
                        warn!(change = %id, error = %format!("{e:#}"), "running a change's checks");
                    }
                });
            }
            _ => {}
        }
    }

    /// The change, if its head is still `head`.
    fn current(&self, id: &str, head: &str) -> Option<Change> {
        self.code.change_or_404(id).ok().filter(|c| c.head == head && matches!(c.state, ChangeState::Open | ChangeState::Queued))
    }

    async fn check_change(self: &Arc<Self>, id: &str, head: &str) -> anyhow::Result<()> {
        let Some(c) = self.current(id, head) else { return Ok(()) };
        let r = self.code.repo_by_id(&c.repo_id)?;
        let cs = self.code.store.resolve_or_404(&r.id, head)?;
        // Most trees have no roll.toml.
        let text = match self.code.roll_toml_at(&r.id, &cs).await? {
            RollTomlAt::None => return Ok(()),
            RollTomlAt::Text(t) => t,
            RollTomlAt::Unreadable(_) => String::new(),
        };
        if let Ok(RollToml { preview: Some(p), .. }) = RollToml::parse(&text)
            && p.auto
            && self.code.previews.read().is_some()
        {
            let code = self.code.clone();
            let (r, c) = (r.clone(), c.clone());
            tokio::spawn(async move {
                if let Err(e) = code.create_preview(&r, &c).await {
                    warn!(change = %c.id, error = %e, "creating a preview");
                }
            });
        }
        let settings = self.code.settings(&r).await;
        // A fork's head (approved to run) neither reads nor keeps passes.
        let job = Job { repo: &r, settings: &settings, stage: Stage::Change, cs, trusted: c.trusted && !c.outside, change: Some(&c), base: None, only: None, probe: false, changes: std::slice::from_ref(&c.number), rerun: None, look: false };
        let reports = Reports::new(&self.code, &c.id, head);
        let live = || reports.live();
        let report = |k: &Check| reports.say(k);
        reports.during(self.code.ci_check(&job, &*self.runner, &live, &report)).await?;
        if live() && job.trusted {
            self.code.look_after(&r, &c).await;
        }
        Ok(())
    }

    fn on_landed(self: &Arc<Self>, l: Landed) {
        if l.already {
            return;
        }
        let Ok(r) = self.code.repo_by_id(&l.repo) else { return };
        if l.ref_name.strip_prefix("refs/heads/").unwrap_or(&l.ref_name) != r.default_branch {
            return;
        }
        // The branch's head now: a batch lands as one move that announces each of its changesets,
        // and only its tip (the tree the queue tested) needs checking.
        let head = self.code.head(&r).ok().flatten().unwrap_or(l.changeset);
        self.run_main(r, head);
    }

    /// Post-merge checks on `cs`, coalesced with a run already going.
    fn run_main(self: &Arc<Self>, r: RepoRow, cs: ChangesetId) {
        {
            let mut main = self.main.lock();
            let run = main.entry(r.id.clone()).or_default();
            if run.running {
                run.pending = Some(cs);
                return;
            }
            run.running = true;
        }
        let this = self.clone();
        tokio::spawn(async move {
            let mut cs = cs;
            let mut attempt = 0u32;
            loop {
                if attempt == 0 {
                    cs = this.wait_for_turn(&r, cs).await;
                }
                let started = std::time::Instant::now();
                match this.check_main(&r.id, cs).await {
                    Ok(None) => {
                        attempt = 0;
                        this.code.set_ci_trouble(&r.id, "main", None);
                    }
                    // roll couldn't run a check itself: no broken-main item and no blame. The head
                    // is tried again (doubling, then probing), shown on the repo meanwhile; a
                    // newer head takes its place.
                    Ok(Some((check, why))) => {
                        attempt += 1;
                        let retry = this.code.config.ci_retry;
                        let since = this.code.ci_trouble(&r.id).into_iter().find(|t| t.scope == "main").map_or_else(code_control::db::now, |t| t.since);
                        let t = code_control::ci::Trouble {
                            changes: Vec::new(),
                            scope: "main",
                            state: if attempt <= retry.attempts { "retrying" } else { "stalled" },
                            check,
                            attempt: attempt.min(retry.attempts),
                            of: retry.attempts,
                            why: why.chars().take(300).collect(),
                            since,
                        };
                        warn!(repo = %r.full_name(), changeset = %code_control::cs_id(&cs), "post-merge checks: {}", t.said());
                        this.code.set_ci_trouble(&r.id, "main", Some(t));
                        tokio::time::sleep(retry.wait(attempt)).await;
                        let mut main = this.main.lock();
                        let run = main.entry(r.id.clone()).or_default();
                        if let Some(next) = run.pending.take() {
                            cs = next;
                            attempt = 0;
                        }
                        continue;
                    }
                    Err(e) => warn!(repo = %r.full_name(), error = %format!("{e:#}"), "post-merge checks"),
                }
                let green = this.code.open_broken_main(&r, Source::Runner).is_ok_and(|o| o.is_empty());
                let mut main = this.main.lock();
                let run = main.entry(r.id.clone()).or_default();
                run.green_at = green.then_some(started);
                match run.pending.take() {
                    // The same head again (one batch's landings): it was just checked.
                    Some(next) if next == cs => {
                        run.running = false;
                        return;
                    }
                    Some(next) => cs = next,
                    None => {
                        run.running = false;
                        return;
                    }
                }
            }
        });
    }

    /// Wait out `[main] every` since the last run of a green default branch; the newest head that
    /// landed by then is the one to check.
    async fn wait_for_turn(&self, r: &RepoRow, cs: ChangesetId) -> ChangesetId {
        let Some(last) = self.main.lock().get(&r.id).and_then(|m| m.green_at) else { return cs };
        let every = std::time::Duration::from_secs(self.code.settings(r).await.main.every_s);
        if let Some(left) = every.checked_sub(last.elapsed()) {
            tokio::time::sleep(left).await;
        }
        self.main.lock().get_mut(&r.id).and_then(|m| m.pending.take()).unwrap_or(cs)
    }

    /// Check the default branch at `cs`: `Some((check, why))` when roll couldn't run one itself
    /// (its runner, an image pull): that isn't the head's result, so nothing is decided from it.
    async fn check_main(&self, repo_id: &str, cs: ChangesetId) -> anyhow::Result<Option<(String, String)>> {
        let r = self.code.repo_by_id(repo_id)?;
        let settings = self.code.settings(&r).await;
        let job = Job { repo: &r, settings: &settings, stage: Stage::Main, cs, trusted: true, change: None, base: None, only: None, probe: false, changes: &[], rerun: None, look: false };
        let results = match self.code.ci_check(&job, &*self.runner, &|| true, &|_| {}).await {
            Ok(results) => results,
            // The runner couldn't plan: roll's side.
            Err(e) => return Ok(Some((FILE.into(), format!("{e:#}")))),
        };
        if let Some(k) = results.iter().find(|k| k.errored()) {
            // What did run and fail here still counts (reported, and bisected); the head is
            // never green, and the check roll couldn't run is retried.
            let ran: Vec<Check> = results.iter().filter(|k| !k.satisfied() && k.ran()).cloned().collect();
            if !ran.is_empty() {
                self.after_main(&r, &cs, &ran).await?;
            }
            return Ok(Some((k.name.clone(), k.summary.clone().unwrap_or_default())));
        }
        self.after_main(&r, &cs, &results).await?;
        Ok(None)
    }

    /// Open a `broken-main` item for failures no open one is about, or close them when main is
    /// green. A new failure is bisected back to the last green head, and the change that broke it
    /// gets a revert (landed right away with `[main] auto_revert`). Items opened for external
    /// CI statuses (`status:<context>`) are handled by code-control, not here.
    async fn after_main(&self, r: &RepoRow, cs: &ChangesetId, results: &[Check]) -> anyhow::Result<()> {
        // The repo moved to another node, which checks its head again.
        if !self.code.owns_repo(&r.id) {
            return Ok(());
        }
        let open = self.code.open_broken_main(r, Source::Runner)?;
        // Anything that didn't pass counts against main (a cancelled or unfinished run too): only
        // passes and skips the rules prove safe make it green.
        let failed: Vec<&Check> = results.iter().filter(|k| !k.satisfied()).collect();
        if failed.is_empty() {
            if results.is_empty() {
                return Ok(());
            }
            self.code.set_green(r, cs)?;
            // Items an agent claimed stay theirs; a revert roll opened isn't needed any more.
            self.code.main_green(r, cs, open)?;
            return Ok(());
        }
        let failing: BTreeSet<String> = failed.iter().map(|k| k.name.clone()).collect();
        let Some(new) = self.code.new_break(r, cs, &failing)? else { return Ok(()) };
        let failed: Vec<&Check> = failed.into_iter().filter(|k| new.checks.contains(&k.name)).collect();
        let failing = new.checks;
        let mut note = None;
        // Bisect, blame and revert only when every failing check actually ran and failed here:
        // a failure the tree's own roll.toml caused (a table that doesn't load, a check it no
        // longer declares) is main's, but says nothing about which landing to revert.
        let culprit = if failed.iter().all(|k| k.ran()) {
            let found = match new.reverted {
                None => self.code.find_culprit(r, cs, &failing).await,
                // Bisecting from the last green head would find what was reverted again. The
                // revert's own head says whether it broke since, or something else did before.
                Some(at) => {
                    note = Some(format!("The change that broke it first was reverted in `{}`, and it still fails: something else broke it too.", code_control::cs_id(&at)));
                    let settings = self.code.settings(r).await;
                    match self.code.test_at(r, &settings, &at, Some(&failing), None, code_control::queue::Under::base_now()).await {
                        Ok(t) if !t.incomplete && t.failed().is_disjoint(&failing) => self.code.find_culprit_after(r, at, cs, &failing).await,
                        Ok(_) => Ok(None),
                        Err(e) => Err(e),
                    }
                }
            };
            match found {
                Ok(c) => c,
                Err(e) => {
                    warn!(repo = %r.full_name(), error = %format!("{e:#}"), "bisecting a broken default branch");
                    None
                }
            }
        } else {
            None
        };
        let failed: Vec<(String, Option<String>)> = failed.iter().map(|k| (k.name.clone(), k.summary.clone())).collect();
        self.code.report_broken_main(r, cs, Source::Runner, &failed, culprit, note).await?;
        Ok(())
    }
}
