//! Thread commands: create, configure, fork, archive, delete, rollback, publish.
//!
//! Ported from T3 Code's `ThreadLaunchService.ts` (worktree on a new branch, title from the first
//! prompt), `ProviderSwitchService.ts` (a provider switch is a handoff, not a fork),
//! `ThreadForkService.ts` (a portable fork from a stable run), `ThreadDeletion.ts` and
//! `CheckpointRollbackService.ts` (restore files, mark later runs rolled back, roll the provider
//! back natively or start it fresh with a summary).

use super::{BotPrivate, Fail, Host, NativeRef, Private, QueuedOnGithub, Res, Rt, Transfer, handoff, now, suffix};
use crate::git;
use crate::provider::{ForkAt, ForkFrom, RollbackStyle};
use crate::store::Store;
use agent_proto::*;
use std::path::{Path, PathBuf};

pub(crate) struct NewThread {
    pub project: ProjectId,
    pub provider: ProviderId,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub options: ModelOptions,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
    pub worktree: bool,
    pub title: Option<String>,
    pub orchestrator: bool,
    /// The roll bot's turn the thread is (`Private::bot_turn`).
    pub bot_turn: Option<String>,
    /// `Private::guide`.
    pub guide: Option<String>,
}

/// Why a roll bot's thread doesn't run on `provider` where it works.
pub(super) fn no_checkout(provider: &ProviderId) -> Fail {
    Fail::Invalid(format!("{} can't leave a checkout's own settings and hooks out, so a bot's thread doesn't work in one on it: use Claude Code or Codex", provider.0))
}

/// Marks what roll bots made before [`Private::guide`] was kept, so it goes on without the
/// checkout's own config: the threads they started, and the agents and forks of those and of a
/// bot's own turn. Who started a thread is only in its command's receipt: this runs at every
/// start, before old receipts are forgotten.
pub(super) fn mark_bots_threads(store: &Store) -> anyhow::Result<()> {
    let mut bots = store.made_by_agents()?;
    let mut threads: Vec<(Thread, Option<Private>)> = Vec::new();
    for entity in store.list(EntityKind::Thread)? {
        let Entity::Thread(t) = entity else { continue };
        // A state that can't be read fails its own thread when that's used, never the daemon.
        let private = store.thread_state::<Private>(&t.id).map(Option::unwrap_or_default).inspect_err(|e| tracing::warn!("reading the state of {}: {e:#}", t.id)).ok();
        if private.as_ref().is_some_and(Private::of_bot) {
            bots.insert(t.id.0.clone());
        }
        threads.push((t, private));
    }
    // Down each lineage, whatever order the records come in.
    loop {
        let before = bots.len();
        bots.extend(threads.iter().filter(|(t, _)| t.lineage.as_ref().is_some_and(|l| bots.contains(&l.parent.0))).map(|(t, _)| t.id.0.clone()).collect::<Vec<_>>());
        if bots.len() == before {
            break;
        }
    }
    for (t, private) in threads {
        if let Some(mut private) = private.filter(|p| !p.of_bot() && bots.contains(&t.id.0)) {
            private.guide = Some(String::new());
            store.put_thread_state(&t.id, &private)?;
        }
    }
    Ok(())
}

impl Host {
    /// What the machine says about `model` of `provider`, if it lists it.
    pub(crate) fn model_info(&self, provider: &ProviderId, model: Option<&str>) -> Option<ModelInfo> {
        let info = self.info.borrow();
        let p = info.providers.iter().find(|p| &p.id == provider)?;
        match model {
            Some(m) => p.models.iter().find(|x| x.id == m),
            None => p.models.iter().find(|x| x.default).or(p.models.first()),
        }
        .cloned()
    }

    pub(crate) async fn thread_create(
        &self,
        spec: NewThread,
        prompt: Option<String>,
        attachments: Vec<Attachment>,
        grant: Option<CodeGrant>,
    ) -> Res<Reply> {
        check_options(&spec.options).map_err(Fail::Invalid)?;
        let project = self.project(&spec.project)?;
        self.offered(&spec.provider)?;
        let id = ThreadId::from_suffix(&suffix());
        // Even a single space can sit between two inline attachments.
        let prompt = if attachments.is_empty() { prompt.filter(|p| !p.trim().is_empty()) } else { Some(prompt.unwrap_or_default()) };
        let given = spec.title.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        let auto_title = given.is_none() && prompt.is_none();
        let title = given.unwrap_or_else(|| super::title_from(prompt.as_deref().unwrap_or(""), &attachments));
        // A repository with no commits yet has nothing to branch a worktree from, and nothing one
        // would protect: the thread works in the project folder (it can fork into a worktree once
        // there's a commit). A folder that isn't a repository still says it can't have worktrees.
        let repo = Path::new(&project.path);
        let unborn = git::root(repo).await.is_some() && git::head(repo).await?.is_none();
        let mut base = None;
        if spec.worktree && !unborn && let Some(grant) = grant {
            git::refresh_for_worktree(&project, &grant, None).await.map_err(Fail::git)?;
            if let Some(start) = &grant.start {
                base = git::green_base(repo, start).await?;
            }
        }
        let worktree = if spec.worktree && !unborn { Some(self.make_worktree(&project, &id, &title, base).await?) } else { None };
        let at = now();
        let thread = Thread {
            id: id.clone(),
            project: project.id.clone(),
            title,
            provider: spec.provider,
            model: spec.model,
            effort: spec.effort,
            options: spec.options,
            runtime_mode: spec.runtime_mode,
            interaction_mode: spec.interaction_mode,
            cwd: worktree.as_ref().map_or(project.path.clone(), |w| w.path.clone()),
            worktree,
            status: ThreadStatus::Idle,
            lineage: None,
            orchestrator: spec.orchestrator,
            active_run: None,
            queued: Vec::new(),
            run_count: 0,
            pending_requests: 0,
            diff: None,
            plan_ready: false,
            activity: None,
            usage: Usage::default(),
            context: None,
            error: None,
            change: None,
            work: None,
            created_at: at,
            updated_at: at,
            archived_at: None,
            inbox: Box::default(),
            private_to: None,
        };
        // The project's setup script runs what the checkout says (its `package.json`): not where a
        // bot starts a thread, since what the project has checked out may be a bot's doing.
        let sets_up = thread.worktree.is_some() && spec.guide.is_none();
        self.store.put_thread_state(&id, &Private { auto_title, bot_turn: spec.bot_turn, guide: spec.guide, ..Private::default() })?;
        self.put(vec![Entity::Thread(thread)])?;
        if sets_up {
            self.setup_worktree(&project.id, &id).await;
        }
        if let Some(text) = prompt {
            let mut rt = self.lock(&id).await?;
            // A run that can't start is recorded as failed on the thread; the thread exists.
            if let Err(Fail::Internal(e)) = self.start_run(&mut rt, crate::provider::TurnInput { text, attachments }).await {
                return Err(Fail::Internal(e));
            }
        }
        Ok(Reply::Created { id: id.0 })
    }

    /// A roll bot's turn (`bot.start`): a new thread in a worktree on `branch`, or the next run
    /// of the session's thread from an earlier turn, its provider restarted so it takes this
    /// turn's MCP server (and token).
    /// A bot's turn (`bot.start`): its thread goes on, or a new one starts on `branch` in a worktree
    /// of the repo's project. A lead's (`lead`) gets no checkout at all: an empty directory of its
    /// own under the daemon's `leads` project, which is no repository.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn bot_start(&self, spec: NewThread, prompt: String, thread: Option<ThreadId>, branch: String, mut bot: BotPrivate, lead: bool, private_to: Option<String>, grant: Option<CodeGrant>) -> Res<Reply> {
        // A lead starts no agents (docs/code/bots.md §7.5): it writes no code, and neither would they.
        if lead {
            bot.agents = 0;
        }
        bot.agents = bot.agents.min(super::tasks::BOT_AGENTS_MAX);
        if prompt.trim().is_empty() {
            return Err(Fail::Invalid("the prompt is empty".into()));
        }
        if let Some(pool) = &bot.pool {
            self.pool_use(&spec.provider, pool)?;
        }
        let mut dropped = Vec::new();
        if let Some(gw) = bot.gateway.take() {
            let gw = match self.keep_bot_gateway_key(gw)? {
                Ok((gw, d)) => {
                    dropped = d;
                    gw
                }
                Err(message) => return Ok(Reply::Error(agent_proto::ReplyError { code: agent_proto::ErrorCode::KeyGone, message })),
            };
            self.bot_gateway_use(&spec.provider, &gw)?;
            bot.gateway = Some(gw);
        }
        if let Some(id) = thread.filter(|id| self.store.thread_state::<Private>(id).ok().flatten().is_some_and(|p| p.bot.is_some())) {
            let mut rt = self.lock(&id).await?;
            if rt.active.is_some() {
                return Err(Fail::Conflict("the bot's thread is still running".into()));
            }
            rt.private.bot = Some(bot);
            // This turn's from now on; a thread a lowered turn ran stays lowered (`hold_lowered`).
            rt.private.bot_turn = spec.bot_turn;
            rt.thread.private_to = private_to;
            rt.thread.provider = spec.provider;
            rt.thread.model = spec.model;
            rt.thread.effort = spec.effort;
            rt.thread.runtime_mode = spec.runtime_mode;
            self.save_private(&rt)?;
            self.close_session(&mut rt).await;
            self.start_run(&mut rt, crate::provider::TurnInput { text: prompt, attachments: vec![] }).await?;
            return Ok(Reply::BotStarted { id: id.0, dropped });
        }
        self.offered(&spec.provider)?;
        let id = ThreadId::from_suffix(&suffix());
        let title = spec.title.unwrap_or_default();
        let (project, path, worktree, sets_up) = if lead {
            let project = self.leads_project().await?;
            let dir = Path::new(&project.path).join(id.as_str());
            crate::user::create_dir_all(&dir).await.map_err(|e| Fail::Internal(anyhow::anyhow!("making {}: {e}", dir.display())))?;
            let path = dir.to_str().ok_or_else(|| Fail::Invalid("the data directory is not UTF-8".into()))?.to_string();
            (project, path, None, false)
        } else {
            let project = self.project(&spec.project)?;
            if !git::valid_branch(&branch) {
                return Err(Fail::Invalid(format!("{branch:?} isn't a branch name")));
            }
            let repo = Path::new(&project.path);
            if git::root(repo).await.is_none() || git::head(repo).await?.is_none() {
                return Err(Fail::Invalid(format!("{} has no commits to work from", project.path)));
            }
            let path = self.worktree_path(project.id.as_str(), id.as_str());
            let existing = git::branch_exists(repo, &branch).await?;
            let start = grant.as_ref().and_then(|g| g.start.clone());
            let fetched = grant.is_some();
            let remote = match grant {
                Some(g) => git::refresh_for_worktree(&project, &g, (!existing).then_some(branch.as_str())).await.map_err(Fail::git)?,
                None => None,
            };
            let green = match &start {
                Some(s) if remote.is_none() => git::green_base(repo, s).await?,
                _ => None,
            };
            let base = match remote.or(green) {
                Some(commit) => commit,
                None => git::worktree_base(repo).await?.ok_or_else(|| Fail::Invalid("the repository has no commits yet".into()))?,
            };
            // The setup script runs only on what's on the default branch, as just fetched: a bot may
            // have written any other branch, a person's too, and nobody is asked.
            let sets_up = fetched && !existing && git::on_default(repo, &base).await?;
            if existing {
                git::worktree_checkout(repo, &path, &branch).await?;
            } else {
                git::worktree_add(repo, &path, &branch, &base).await?;
            }
            let path = path.to_str().ok_or_else(|| Fail::Invalid("the data directory is not UTF-8".into()))?.to_string();
            let worktree = Worktree { path: path.clone(), branch, base, removed_at: None };
            (project, path, Some(worktree), sets_up)
        };
        let at = now();
        let thread = Thread {
            id: id.clone(),
            project: project.id.clone(),
            title,
            provider: spec.provider,
            model: spec.model,
            effort: spec.effort,
            options: spec.options,
            runtime_mode: spec.runtime_mode,
            interaction_mode: spec.interaction_mode,
            cwd: path,
            worktree,
            status: ThreadStatus::Idle,
            lineage: None,
            orchestrator: false,
            active_run: None,
            queued: Vec::new(),
            run_count: 0,
            pending_requests: 0,
            diff: None,
            plan_ready: false,
            activity: None,
            usage: Usage::default(),
            context: None,
            error: None,
            change: None,
            work: None,
            created_at: at,
            updated_at: at,
            archived_at: None,
            inbox: Box::default(),
            private_to: private_to.clone(),
        };
        self.store.put_thread_state(&id, &Private { bot: Some(bot), bot_turn: spec.bot_turn, ..Private::default() })?;
        self.put(vec![Entity::Thread(thread)])?;
        if sets_up {
            self.setup_worktree(&project.id, &id).await;
        }
        let mut rt = self.lock(&id).await?;
        if let Err(Fail::Internal(e)) = self.start_run(&mut rt, crate::provider::TurnInput { text: prompt, attachments: vec![] }).await {
            return Err(Fail::Internal(e));
        }
        Ok(Reply::BotStarted { id: id.0, dropped })
    }

    /// Where turns with no checkout run, each in a folder of its thread's own.
    pub(super) fn leads_dir(&self) -> PathBuf {
        self.config.work_dir().join("leads")
    }

    /// The project leads' turns run under: `<home>/leads`, made the first time, never a
    /// repository (a lead writes no code, docs/code/bots.md §7.5).
    async fn leads_project(&self) -> Res<Project> {
        let dir = self.leads_dir();
        crate::user::create_dir_all(&dir).await.map_err(|e| Fail::Internal(anyhow::anyhow!("making {}: {e}", dir.display())))?;
        let dir = dir.to_str().ok_or_else(|| Fail::Invalid("the data directory is not UTF-8".into()))?.to_string();
        let id = match self.project_add(dir, Some("Bots' leads".into()), None, None).await? {
            Reply::Created { id } => ProjectId(id),
            other => return Err(Fail::Internal(anyhow::anyhow!("adding the leads' project answered {other:?}"))),
        };
        self.project(&id)
    }

    /// A worktree for a thread on a new `roll/<slug>` branch at `base` (unset: the project's HEAD,
    /// or its upstream when HEAD is only behind it, `git::worktree_base`).
    pub(crate) async fn make_worktree(&self, project: &Project, thread: &ThreadId, title: &str, base: Option<String>) -> Res<Worktree> {
        let repo = Path::new(&project.path);
        if git::root(repo).await.is_none() {
            return Err(Fail::Invalid(format!("{} is not a git repository, so it can't have worktrees", project.path)));
        }
        let base = match base {
            Some(base) => base,
            None => git::worktree_base(repo).await?.ok_or_else(|| Fail::Invalid("the repository has no commits yet".into()))?,
        };
        let branch = git::unique_branch(repo, &self.branch_prefix(), &git::slug(title)).await?;
        let path = self.worktree_path(project.id.as_str(), thread.as_str());
        git::worktree_add(repo, &path, &branch, &base).await?;
        let path = path.to_str().ok_or_else(|| Fail::Invalid("the data directory is not UTF-8".into()))?.to_string();
        Ok(Worktree { path, branch, base, removed_at: None })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn thread_configure(
        &self,
        thread: &ThreadId,
        title: Option<String>,
        provider: Option<ProviderId>,
        model: Option<String>,
        effort: Option<String>,
        options: Option<ModelOptions>,
        runtime_mode: Option<RuntimeMode>,
        interaction_mode: Option<InteractionMode>,
        bot_turn: Option<&str>,
    ) -> Res<Reply> {
        if let Some(o) = &options {
            check_options(o).map_err(Fail::Invalid)?;
        }
        let mut rt = self.lock(thread).await?;
        Self::own_turn(&rt.private, bot_turn)?;
        // Checked before anything changes: all of it or none.
        // An agent's words wait to run here (a steering restart, a queued message): they run at
        // `auto_edit` (agent_proto `feature::AGENT_CEILING`), so the mode isn't raised first.
        if let Some(mode) = runtime_mode {
            let queued = rt.thread.queued.iter().any(|m| rt.private.agent_queued.contains(&m.id));
            let pending = rt.active.as_ref().is_some_and(|a| a.restart_agent) || queued;
            if pending && super::runs::above(mode, rt.thread.runtime_mode) {
                return Err(Fail::Conflict("an agent's message is waiting to run in this thread at auto_edit: raise its mode once that's run".into()));
            }
        }
        if let Some(title) = title.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
            rt.thread.title = title;
            rt.private.auto_title = false;
        }
        if let Some(provider) = provider
            && provider != rt.thread.provider
        {
            self.offered(&provider)?;
            if rt.private.of_bot() && !provider.leaves_checkout_config() {
                return Err(no_checkout(&provider));
            }
            if rt.active.is_some() {
                return Err(Fail::Conflict("the thread is running: interrupt it before switching providers".into()));
            }
            // The next run hands the conversation over (`handoff_for`); the old provider's
            // native conversation is kept for a switch back.
            rt.thread.provider = provider;
            rt.thread.model = None;
            rt.thread.effort = None;
            rt.thread.options.clear();
            rt.thread.context = self.conversation_context(&rt, u32::MAX)?;
        }
        if let Some(model) = model
            && rt.thread.model.as_ref() != Some(&model)
        {
            // A new model keeps the options it takes (the machine knows which, once probed).
            self.probed(Some(&rt.thread.provider)).await;
            if let Some(info) = self.model_info(&rt.thread.provider, Some(&model)) {
                rt.thread.options = info.accepted(&rt.thread.options);
            }
            rt.thread.model = Some(model);
        }
        if effort.is_some() {
            rt.thread.effort = effort;
        }
        if let Some(options) = options {
            rt.thread.options = options;
        }
        // A lower runtime mode reaches a run that's going on before its next tool call
        // (`feature::THREAD_LOWERS_RUNNING`); anything else applies from the next run.
        let lowered = runtime_mode.is_some_and(|m| super::tasks::runtime_rank(m) < super::tasks::runtime_rank(rt.thread.runtime_mode));
        // A lowered bot turn's thread runs in auto_edit at most, whoever asks (`bot.lower`).
        if runtime_mode.is_some_and(|m| super::tasks::runtime_rank(m) > super::tasks::runtime_rank(RuntimeMode::AutoEdit)) && self.is_lowered(&rt.private) {
            return Err(Fail::Invalid("this thread's bot turn read outside text: it runs in auto_edit at most".into()));
        }
        if let Some(mode) = runtime_mode {
            rt.thread.runtime_mode = mode;
        }
        if let Some(mode) = interaction_mode {
            rt.thread.interaction_mode = mode;
        }
        self.save_private(&rt)?;
        self.put_thread(&mut rt)?;
        // Only a bot turn's thread (one the relay tagged, lowering turns): any other is as it always
        // was, its new mode for its next run.
        let tagged = rt.private.bot_turn.is_some() || rt.private.lowered;
        if let Some(mode) = runtime_mode.filter(|_| tagged) {
            // What the live session runs in decides, never the stored mode (a replay re-checks).
            self.lower_running(&mut rt).await?;
            drop(rt);
            if lowered {
                self.lower_descendants(thread, mode).await?;
            }
        }
        Ok(Reply::Ok)
    }

    /// The agents `parent` delegated to, and theirs, take a runtime mode no wider than its new
    /// `mode` in the same step, running ones before their next tool call: what a lowered thread
    /// read reaches them through its tasks (roll lowers a bot's turn that read outside text).
    async fn lower_descendants(&self, parent: &ThreadId, mode: RuntimeMode) -> Res<()> {
        let mut todo = vec![parent.clone()];
        // Each thread once, whatever the records say.
        let mut seen = std::collections::HashSet::from([parent.clone()]);
        while let Some(p) = todo.pop() {
            for child in self.children_of(&p)? {
                if !seen.insert(child.id.clone()) {
                    continue;
                }
                todo.push(child.id.clone());
                if super::tasks::runtime_rank(child.runtime_mode) <= super::tasks::runtime_rank(mode) {
                    continue;
                }
                let mut rt = self.lock(&child.id).await?;
                rt.thread.runtime_mode = mode;
                self.save_private(&rt)?;
                self.put_thread(&mut rt)?;
                self.lower_running(&mut rt).await?;
            }
        }
        Ok(())
    }

    /// A fork: its source's turn (or `bot_turn`, the turn whose token forked it) and lowered state,
    /// and the stricter of its source's runtime mode and `cap` (the caller's most).
    /// `agent_sender`: an agent asked, so the fork runs at `auto_edit` at most. `guide`: a bot
    /// asked (`Private::guide`, its source's when that has one).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn thread_fork(&self, source: &ThreadId, at: Option<RunId>, worktree: bool, cap: Option<RuntimeMode>, bot_turn: Option<String>, agent_sender: bool, guide: Option<String>) -> Res<Reply> {
        let mut src = self.lock(source).await?;
        // A bot's turn forks only its own threads.
        Self::own_turn(&src.private, bot_turn.as_deref())?;
        if !worktree {
            // The fork works in its parent's folder: a cleaned-up worktree comes back for it.
            self.ensure_worktree(&mut src).await?;
        }
        let runs = self.runs_of(source)?;
        let from = match &at {
            Some(id) => {
                let run = runs.iter().find(|r| &r.id == id).ok_or_else(|| Fail::NotFound(format!("no run {id}")))?;
                if !run.status.is_terminal() {
                    return Err(Fail::Conflict("a run can be forked once it has finished".into()));
                }
                if run.status == RunStatus::RolledBack {
                    return Err(Fail::Invalid("that run was rolled back".into()));
                }
                Some(run)
            }
            None => runs.iter().rev().find(|r| r.status.is_terminal() && r.status != RunStatus::RolledBack),
        };
        let upto = from.map_or(0, |r| r.ordinal);
        let kept: Vec<Run> = runs.iter().filter(|r| r.ordinal <= upto).cloned().collect();
        let items = handoff::items(&kept, &self.nodes_of(source)?);
        let coverage = format!(
            "This thread is a fork of \"{}\" after its run {upto}; this is what happened there.",
            src.thread.title
        );
        let preamble = if items.is_empty() {
            src.private.preamble.clone()
        } else {
            handoff::render(&coverage, src.private.preamble.as_deref(), &items, handoff::BUDGET)
        };

        let id = ThreadId::from_suffix(&suffix());
        let s = &src.thread;
        let worktree = if worktree {
            let project = self.project(&s.project)?;
            let checkpoint = match from.and_then(|r| r.checkpoint.as_ref()) {
                Some(cp) => match self.store.get(EntityKind::Checkpoint, cp.as_str())? {
                    Some(Entity::Checkpoint(c)) => Some(c.commit),
                    _ => None,
                },
                None => None,
            };
            let base = match &checkpoint {
                Some(commit) => git::parent(Path::new(&project.path), commit).await?,
                None => None,
            };
            let wt = self.make_worktree(&project, &id, &s.title, base).await?;
            if let Some(commit) = checkpoint {
                git::restore(Path::new(&wt.path), &commit).await?;
            }
            Some(wt)
        } else {
            None
        };
        let at_ms = now();
        let thread = Thread {
            id: id.clone(),
            project: s.project.clone(),
            title: s.title.clone(),
            provider: s.provider.clone(),
            model: s.model.clone(),
            effort: s.effort.clone(),
            options: s.options.clone(),
            // An agent's fork runs at `auto_edit` at most; and a bot turn's source caps it too (the
            // relay sends a cap only lowering turns).
            runtime_mode: {
                let mode = match s.runtime_mode {
                    RuntimeMode::FullAccess if agent_sender => RuntimeMode::AutoEdit,
                    mode => mode,
                };
                match cap {
                    Some(c) if (src.private.bot_turn.is_some() || src.private.lowered) && super::tasks::runtime_rank(c) < super::tasks::runtime_rank(mode) => c,
                    _ => mode,
                }
            },
            interaction_mode: s.interaction_mode,
            cwd: worktree.as_ref().map_or(s.cwd.clone(), |w| w.path.clone()),
            worktree,
            status: ThreadStatus::Idle,
            lineage: Some(Lineage {
                parent: s.id.clone(),
                relation: Relation::Fork,
                root: s.lineage.as_ref().map_or(s.id.clone(), |l| l.root.clone()),
                from_run: from.map(|r| r.id.clone()),
            }),
            // A fork of an orchestrator goes on orchestrating.
            orchestrator: s.orchestrator,
            active_run: None,
            queued: Vec::new(),
            run_count: 0,
            pending_requests: 0,
            diff: None,
            plan_ready: false,
            activity: None,
            usage: Usage::default(),
            // The parent's context at the fork point, until the fork's own conversation reports
            // (T3 shows the source's usage while a fork is pending or forked natively).
            context: from.and_then(|r| r.context),
            error: None,
            change: None,
            work: None,
            created_at: at_ms,
            updated_at: at_ms,
            archived_at: None,
            inbox: Box::default(),
            // A fork of a bot's private chat is as private.
            private_to: s.private_to.clone(),
        };
        // Nothing is forked yet: the fork's first session forks the parent's native conversation
        // when it can, else hands the summary over (T3's lazy fork resolution).
        let transfer = (upto > 0).then(|| Transfer::Pending { provider: s.provider.0.clone(), upto });
        let bot_turn = bot_turn.or_else(|| src.private.bot_turn.clone());
        let lowered = self.is_lowered(&src.private);
        let guide = src.private.guide_on().or(guide);
        // As for a thread a bot starts: no setup script on what a bot has checked out.
        let (sets_up, project) = (thread.worktree.is_some() && guide.is_none(), thread.project.clone());
        self.store.put_thread_state(&id, &Private { preamble, transfer, bot_turn, lowered, guide, ..Private::default() })?;
        self.put(vec![Entity::Thread(thread)])?;
        drop(src);
        if sets_up {
            self.setup_worktree(&project, &id).await;
        }
        Ok(Reply::Created { id: id.0 })
    }

    /// Where a pending fork's provider conversation would start: the parent's native
    /// conversation at its fork point, read from the parent's stored state (it may have moved on
    /// since the fork was made). `None` when the fork can't start natively.
    pub(crate) fn native_fork(&self, rt: &Rt) -> Res<Option<ForkFrom>> {
        let (Some(Transfer::Pending { provider, upto }), Some(lineage)) = (&rt.private.transfer, &rt.thread.lineage) else {
            return Ok(None);
        };
        if provider != rt.thread.provider.as_str() {
            return Ok(None);
        }
        let Some(parent) = self.store.thread_state::<Private>(&lineage.parent)? else { return Ok(None) };
        Ok(fork_point(&parent, &self.runs_of(&lineage.parent)?, provider, *upto))
    }

    /// The context window of the conversation the thread's provider goes on with: its newest
    /// kept run's report through run `upto`, while the provider still has that conversation (T3
    /// keeps it on the provider thread, so a switch back shows it again).
    fn conversation_context(&self, rt: &Rt, upto: u32) -> anyhow::Result<Option<ContextUsage>> {
        let provider = &rt.thread.provider;
        if !rt.private.native.contains_key(provider.as_str()) {
            return Ok(None);
        }
        Ok(self
            .runs_of(&rt.thread.id)?
            .iter()
            .rev()
            .filter(|r| r.ordinal <= upto && &r.provider == provider && r.status != RunStatus::RolledBack)
            .find_map(|r| r.context))
    }

    /// Records how a fork's first session got its parent's conversation (`fork`, when natively),
    /// and says so in the run that started it.
    pub(crate) fn settle_transfer(&self, rt: &mut Rt, fork: Option<&ForkFrom>) -> anyhow::Result<()> {
        let provider = rt.thread.provider.0.clone();
        let native = fork.is_some();
        let text = if native {
            // The copy holds the parent's runs through the fork point: nothing to hand over.
            rt.private.seen.insert(provider.clone(), 0);
            format!("Forked natively: {provider} goes on from its own conversation in the parent thread")
        } else {
            format!("Forked with a summary: {provider} starts fresh with a summary of the parent thread")
        };
        rt.private.transfer = Some(match fork {
            Some(f) => Transfer::Native {
                provider,
                from: match &f.at {
                    ForkAt::Turn(turn) => Some(NativeRef { thread: f.thread.clone(), turn: turn.clone() }),
                    _ => None,
                },
            },
            None => Transfer::Portable,
        });
        self.save_private(rt)?;
        if !native && rt.thread.context.take().is_some() {
            // A fresh conversation with a summary: the parent's context isn't this one's.
            self.put(vec![Entity::Thread(rt.thread.clone())])?;
        }
        let Some(active) = rt.active.as_mut() else { return Ok(()) };
        let at = now();
        let node = Node {
            id: NodeId::from_suffix(&suffix()),
            thread: rt.thread.id.clone(),
            run: active.run.id.clone(),
            parent: None,
            ordinal: active.take_ordinal(),
            status: NodeStatus::Completed,
            started_at: at,
            completed_at: Some(at),
            body: NodeBody::System { text },
        };
        self.put(vec![Entity::Node(node)])
    }

    pub(crate) async fn thread_archive(&self, thread: &ThreadId, archive: bool) -> Res<Reply> {
        let mut rt = self.lock(thread).await?;
        if archive {
            if rt.active.is_some() {
                return Err(Fail::Conflict("the thread is running: interrupt it before archiving".into()));
            }
            self.close_session(&mut rt).await;
            rt.thread.archived_at.get_or_insert_with(now);
            // T3 closes an archived thread's terminals.
            let closed = self.close_terminals(|x| x.thread.as_ref() == Some(thread))?;
            self.put_thread(&mut rt)?;
            self.put(closed)?;
            return Ok(Reply::Ok);
        }
        rt.thread.archived_at = None;
        self.put_thread(&mut rt)?;
        Ok(Reply::Ok)
    }

    /// Tombstones the thread and everything in it, ends its session and removes its worktree
    /// unless the worktree has uncommitted changes (then the folder stays, as T3 never removes
    /// one without asking); the branch always stays.
    pub(crate) async fn thread_delete(&self, id: &ThreadId) -> Res<()> {
        let mut rt = self.lock(id).await?;
        self.close_session(&mut rt).await;
        rt.active = None;
        let project = self.project(&rt.thread.project).ok();
        if let Some(project) = &project {
            let repo = Path::new(&project.path);
            if let Some(wt) = &rt.thread.worktree {
                let path = Path::new(&wt.path);
                let removed = match tokio::fs::try_exists(path).await {
                    Ok(false) => git::worktree_remove_clean(repo, path).await.or(Ok(())),
                    _ => match git::has_local_files(path, false).await {
                        Ok(false) => git::worktree_remove_clean(repo, path).await,
                        Ok(true) => Err(anyhow::anyhow!("it has uncommitted changes, so {} stays", wt.path)),
                        Err(e) => Err(e),
                    },
                };
                if let Err(e) = removed {
                    tracing::warn!("keeping the worktree of {id}: {e:#}");
                }
            }
            if rt.git
                && let Err(e) = git::delete_refs(repo, &format!("refs/roll/checkpoints/{id}/")).await
            {
                tracing::warn!("deleting the checkpoints of {id}: {e:#}");
            }
        }
        let mut tombstones = self.close_terminals(|t| t.thread.as_ref() == Some(id))?;
        for kind in [EntityKind::Node, EntityKind::Request, EntityKind::Checkpoint, EntityKind::Run] {
            for entity in self.store.of_thread(id, kind)? {
                tombstones.push(Entity::Removed(Removed { entity: kind, id: entity.id().to_string(), thread: Some(id.clone()) }));
            }
        }
        tombstones.push(Entity::Removed(Removed { entity: EntityKind::Thread, id: id.0.clone(), thread: Some(id.clone()) }));
        self.put(tombstones)?;
        self.store.delete_thread_state(id)?;
        rt.gone = true;
        self.threads.lock().unwrap().remove(id);
        self.mcp.revoke(id);
        Ok(())
    }

    pub(crate) async fn checkpoint_rollback(&self, thread: &ThreadId, checkpoint: &CheckpointId) -> Res<Reply> {
        let mut rt = self.lock(thread).await?;
        if rt.active.is_some() {
            return Err(Fail::Conflict("the thread is running: interrupt it before rolling back".into()));
        }
        let target = match self.store.get(EntityKind::Checkpoint, checkpoint.as_str())? {
            Some(Entity::Checkpoint(c)) if &c.thread == thread => c,
            _ => return Err(Fail::NotFound(format!("no checkpoint {checkpoint} in {thread}"))),
        };
        // A cleaned-up worktree comes back first (T3's restore does the same).
        self.ensure_worktree(&mut rt).await?;
        let cwd = Path::new(&rt.thread.cwd).to_path_buf();
        git::restore(&cwd, &target.commit).await?;

        let mut batch = Vec::new();
        let rolled: Vec<Run> = self
            .runs_of(thread)?
            .into_iter()
            .filter(|r| r.ordinal > target.ordinal && r.status != RunStatus::RolledBack)
            .collect();
        for run in &rolled {
            let mut run = run.clone();
            run.status = RunStatus::RolledBack;
            batch.push(Entity::Run(run));
        }
        for later in self.checkpoints_of(thread)?.into_iter().filter(|c| c.ordinal > target.ordinal) {
            git::delete_refs(&cwd, &format!("refs/roll/checkpoints/{thread}/{}", later.ordinal)).await?;
            rt.private.from.remove(later.id.as_str());
            batch.push(Entity::Removed(Removed {
                entity: EntityKind::Checkpoint,
                id: later.id.0,
                thread: Some(thread.clone()),
            }));
        }
        rt.private.head = Some(target.commit.clone());
        rt.private.refs.retain(|ordinal, _| *ordinal <= target.ordinal);
        self.rollback_providers(&mut rt, &rolled, target.ordinal).await?;
        rt.thread.context = self.conversation_context(&rt, target.ordinal)?;
        self.count_whole(&mut rt, &target.commit).await;
        if !rolled.is_empty() {
            rt.thread.plan_ready = false;
        }
        rt.thread.updated_at = now();
        batch.push(Entity::Thread(rt.thread.clone()));
        self.put(batch)?;
        self.save_private(&rt)?;
        Ok(Reply::Ok)
    }

    /// Makes the providers forget rolled-back runs (T3's `CheckpointRollbackService`). The
    /// thread's provider rolls its conversation back natively when it can: it drops the turns
    /// (`Session::rollback`), or the next session resumes at the newest kept run's turn
    /// (`resume_at`), or, for a fork rolled back to before its own runs, copies the parent's
    /// conversation at the fork point again. Otherwise (and for every other provider that saw
    /// them) its conversation is dropped, so the next run starts fresh with a summary of what's
    /// left. Kept runs the conversation no longer holds are handed over at the next run.
    async fn rollback_providers(&self, rt: &mut Rt, rolled: &[Run], to: u32) -> Res<()> {
        let current = rt.thread.provider.clone();
        let p = current.as_str();
        let seen = rt.private.seen.clone();
        for (provider, ordinal) in &seen {
            if *ordinal > to && provider != p {
                drop_conversation(&mut rt.private, provider);
            }
        }
        let Some(&seen_current) = seen.get(p) else { return Ok(()) };
        let turns_of = |private: &Private, r: &Run| private.turns.get(&r.ordinal).copied().unwrap_or(0);
        let turns: u32 = rolled.iter().filter(|r| r.provider == current && r.ordinal <= seen_current).map(|r| turns_of(&rt.private, r)).sum();
        if turns == 0 {
            return Ok(());
        }
        // The runs the conversation keeps of its own, oldest first.
        let kept: Vec<Run> = self
            .runs_of(&rt.thread.id)?
            .into_iter()
            .filter(|r| r.ordinal <= to.min(seen_current) && r.provider == current && r.status != RunStatus::RolledBack)
            .filter(|r| turns_of(&rt.private, r) > 0)
            .collect();
        let provider = self.provider(&current)?;
        let (Some(native), true) = (rt.private.native.get(p).cloned(), provider.capabilities().rollback) else {
            self.close_session(rt).await;
            drop_conversation(&mut rt.private, p);
            return Ok(());
        };
        let copy = match &rt.private.transfer {
            Some(Transfer::Native { provider, from }) if provider == p => Some(from.clone()),
            _ => None,
        };
        match provider.rollback_style() {
            RollbackStyle::DropTurns if !kept.is_empty() || copy.is_some() => {
                let native = async {
                    self.ensure_session(rt).await?;
                    let live = rt.live.as_ref().expect("ensure_session started one");
                    live.session.rollback(turns).await.map_err(|e| Fail::Provider(format!("{e:#}")))
                }
                .await;
                match native {
                    Ok(()) => {
                        rt.private.seen.insert(p.to_string(), kept.last().map_or(0, |r| r.ordinal));
                        return Ok(());
                    }
                    Err(e) => tracing::warn!("native rollback of {}: {e:?}; starting it fresh instead", rt.thread.id),
                }
            }
            RollbackStyle::DropTurns => {}
            RollbackStyle::ResumeAt => {
                // The newest kept run with a turn in this conversation; runs after it are handed over.
                let cut = kept
                    .iter()
                    .rev()
                    .find_map(|r| rt.private.refs.get(&r.ordinal).filter(|x| x.thread == native).map(|x| (r.ordinal, x.clone())));
                if let Some((ordinal, head)) = cut {
                    self.close_session(rt).await;
                    rt.private.heads.insert(p.to_string(), head);
                    rt.private.seen.insert(p.to_string(), ordinal);
                    return Ok(());
                }
                if let Some(Some(_)) = copy {
                    // Back to the fork point: the next session copies the parent's conversation there.
                    self.close_session(rt).await;
                    rt.private.native.remove(p);
                    rt.private.heads.remove(p);
                    rt.private.seen.insert(p.to_string(), 0);
                    return Ok(());
                }
            }
        }
        self.close_session(rt).await;
        drop_conversation(&mut rt.private, p);
        Ok(())
    }

    /// Commits and pushes the thread's branch: to its roll code repo with the relay's grant (the
    /// relay turns the push into a change and lands it), or to `origin` for any other project.
    /// A thread in the project folder of a repository with no commits yet (see `thread_create`)
    /// publishes its first commit there, on the folder's branch: pushed as the branch the relay's
    /// grant names (the roll code repo's default branch, or a change's), or to `origin` as itself.
    pub(crate) async fn thread_publish(&self, thread: &ThreadId, message: &str, land: bool, grant: Option<CodeGrant>) -> Res<Reply> {
        let mut rt = self.lock(thread).await?;
        if rt.active.is_some() {
            return Err(Fail::Conflict("the thread is running: wait for it or interrupt it before publishing".into()));
        }
        let project = self.project(&rt.thread.project)?;
        let folder = Path::new(&project.path);
        let worktree = rt.thread.worktree.clone();
        let first = worktree.is_none() && rt.thread.cwd == project.path && git::root(folder).await.is_some() && git::head(folder).await.map_err(Fail::git)?.is_none();
        if worktree.is_none() && !first {
            return Err(Fail::Invalid("only a thread in its own worktree can be published".into()));
        }
        if worktree.is_some() {
            self.ensure_worktree(&mut rt).await?;
        }
        let message = message.trim();
        if message.is_empty() {
            return Err(Fail::Invalid("the commit message is empty".into()));
        }
        let to = match &project.repo {
            Some(repo) => Some(grant.filter(|g| &g.repo == repo && g.write).ok_or_else(|| {
                Fail::Invalid(format!("publishing to {}/{} needs push access granted by the relay", repo.owner, repo.repo))
            })?),
            None if land => return Err(Fail::Invalid("only a roll code repo can land: this project isn't one".into())),
            None => None,
        };
        let identity = self.git_identity();
        let identity = identity.as_ref().map(|(n, e)| (n.as_str(), e.as_str()));
        let (published, change) = match &worktree {
            Some(w) => match git::publish(Path::new(&w.path), &w.branch, message, to.as_ref(), identity).await {
                Ok(p) => (p, true),
                // roll can't be reached: a connected repo's branch goes to GitHub instead.
                Err(e) if e.downcast_ref::<git::Network>().is_some() && to.as_ref().is_some_and(|g| g.github.is_some()) => {
                    let g = to.as_ref().and_then(|g| g.github.clone()).expect("checked");
                    let (published, queued) = publish_to_github(Path::new(&w.path), &w.branch, &g, message, land, &e).await?;
                    rt.private.github_queued = Some(queued);
                    rt.private.change_open = true;
                    self.save_private(&rt)?;
                    return Ok(Reply::Published(published));
                }
                Err(e) => return Err(Fail::git(e)),
            },
            None => {
                if self.busy_in(&project).map_err(Fail::Internal)? {
                    return Err(Fail::Conflict("another thread is working in the project folder: wait for it before publishing".into()));
                }
                let branch = git::current_branch(folder).await.map_err(Fail::git)?.ok_or_else(|| Fail::Invalid("the project folder isn't on a branch".into()))?;
                let remote = match &to {
                    Some(g) => g.branch.clone().ok_or_else(|| Fail::Invalid(format!("{}/{} has commits already: fork this thread into a worktree to publish it", g.repo.owner, g.repo.repo)))?,
                    None => branch.clone(),
                };
                let published = git::publish_as(folder, &branch, &remote, message, to.as_ref(), identity).await.map_err(Fail::git);
                // The folder has its first commit now, even if the push failed: the canvas shows it.
                self.refresh_git(&project.id).await;
                // Pushed as the folder's own branch, it landed as it was (the default branch).
                (published?, remote != branch)
            }
        };
        if to.is_some() && change && (!rt.private.change_open || rt.private.github_queued.is_some()) {
            rt.private.change_open = true;
            // It reached roll: whatever was queued on GitHub before is roll's now.
            rt.private.github_queued = None;
            self.save_private(&rt)?;
        }
        Ok(Reply::Published(published))
    }
}

/// roll couldn't be reached (`why`): push the thread's branch (committed already) to the
/// connected repo's GitHub side and open a pull request, both with the user's own GitHub
/// credentials (`crate::github`; never sent to roll, never stored). The default branch is never
/// pushed: a thread's branch is always its own. roll ingests the pull request as the branch's
/// change once it's back; publishing again then links it (and lands it, with `land`).
async fn publish_to_github(dir: &Path, branch: &str, g: &GrantGithub, message: &str, land: bool, why: &anyhow::Error) -> Res<(Published, QueuedOnGithub)> {
    if branch == g.default_branch {
        return Err(Fail::Invalid(format!("roll is unreachable, and {branch} is the default branch: only a thread's own branch goes to GitHub")));
    }
    let token = crate::github::token(&crate::github::host(&g.url)).await.map_err(|e| Fail::Invalid(format!("roll is unreachable ({why:#}), and {e:#}")))?;
    let commit = git::head(dir).await.map_err(Fail::git)?.ok_or_else(|| Fail::Invalid("nothing to publish".into()))?;
    git::push_to_github(dir, &format!("{}.git", g.url), branch, &token).await.map_err(Fail::git)?;
    let title = message.lines().next().unwrap_or(message).trim();
    let body = format!(
        "roll was unreachable when this thread was published, so its branch came here. It {} through roll once roll is back.",
        if land { "lands" } else { "becomes a change" }
    );
    let pr = crate::github::PullRequest { web_url: &g.url, owner: &g.owner, repo: &g.repo, head: branch, base: &g.default_branch, title, body: &body };
    let (number, url) = crate::github::open_pull_request(&token, &pr).await.map_err(|e| Fail::Internal(e.context("opening the pull request on GitHub")))?;
    let landing = land.then(|| Landing {
        status: LandingStatus::Queued,
        message: format!("roll is unreachable: queued on GitHub as pull request #{number}; publish again once roll is back and it lands through roll"),
        blockers: Vec::new(),
    });
    let queued = QueuedOnGithub { pr: number, url: url.clone(), branch: branch.to_string(), land, at: now() };
    Ok((Published { branch: branch.to_string(), commit, change: None, url: Some(url), landing }, queued))
}

/// Forgets `provider`'s native conversation of a thread: its next session starts fresh, and the
/// thread (with what it inherited) is handed over to it.
pub(crate) fn drop_conversation(private: &mut Private, provider: &str) {
    private.native.remove(provider);
    private.seen.remove(provider);
    private.heads.remove(provider);
    if matches!(&private.transfer, Some(Transfer::Native { provider: p, .. }) if p == provider) {
        // The copy is gone: the fork has its parent as a summary now, like a portable one.
        private.transfer = Some(Transfer::Portable);
    }
}

/// Where `provider`'s native conversation of a thread (its private state and runs) holds
/// exactly the thread's runs through `upto` (T3's `resolveCodexForkBoundary` /
/// `resolveClaudeForkUpToMessageId`). The run itself must be in that conversation: run by the
/// provider and sent to it. Then the fork starts at the run's own ref when it has one in this
/// conversation; else at the latest state when nothing came after it, or that minus the turns of
/// the later runs, when each of those is known to be in this conversation. Anything less certain
/// is `None`: a portable fork is better than one at the wrong point.
fn fork_point(private: &Private, runs: &[Run], provider: &str, upto: u32) -> Option<ForkFrom> {
    let thread = private.native.get(provider)?;
    let seen = *private.seen.get(provider)?;
    let run = runs.iter().find(|r| r.ordinal == upto)?;
    let sent = private.turns.get(&upto).is_some_and(|t| *t > 0);
    if run.provider.as_str() != provider || run.status == RunStatus::RolledBack || !sent || seen < upto {
        return None;
    }
    let ours = |ordinal: u32| private.refs.get(&ordinal).filter(|r| &r.thread == thread);
    if let Some(r) = private.refs.get(&upto) {
        return (&r.thread == thread).then(|| ForkFrom { thread: thread.clone(), at: ForkAt::Turn(r.turn.clone()) });
    }
    let later: Vec<&Run> = runs
        .iter()
        .filter(|r| r.ordinal > upto && r.ordinal <= seen && r.provider.as_str() == provider)
        .filter(|r| r.status != RunStatus::RolledBack && private.turns.get(&r.ordinal).is_some_and(|t| *t > 0))
        .collect();
    let at = if later.is_empty() {
        ForkAt::Latest
    } else if later.iter().all(|r| ours(r.ordinal).is_some()) {
        ForkAt::DropLast(later.iter().map(|r| private.turns[&r.ordinal]).sum())
    } else {
        return None;
    };
    Some(ForkFrom { thread: thread.clone(), at })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::NativeRef;

    fn run(ordinal: u32, provider: &str, status: RunStatus) -> Run {
        Run {
            id: RunId::from_suffix(&format!("{ordinal:016x}")),
            thread: ThreadId::from_suffix("0000000000000001"),
            ordinal,
            provider: ProviderId(provider.into()),
            model: None,
            status,
            prompt: String::new(),
            attachments: Vec::new(),
            steers: Vec::new(),
            steered_at: Vec::new(),
            idle_compaction: false,
            delivers: Vec::new(),
            requested_at: 0,
            started_at: None,
            completed_at: None,
            checkpoint: None,
            stat: None,
            files: Vec::new(),
            usage: Usage::default(),
            context: None,
            error: None,
            limit: None,
        }
    }

    /// Runs 1 and 3 on codex (conversation `c`), run 2 on claude; each sent once.
    fn thread() -> (Private, Vec<Run>) {
        let mut p = Private::default();
        p.native.insert("codex".into(), "c".into());
        p.seen.insert("codex".into(), 3);
        p.turns.extend([(1, 1), (2, 1), (3, 2)]);
        let runs = vec![run(1, "codex", RunStatus::Completed), run(2, "claude", RunStatus::Completed), run(3, "codex", RunStatus::Completed)];
        (p, runs)
    }

    fn reference(thread: &str, turn: &str) -> NativeRef {
        NativeRef { thread: thread.into(), turn: turn.into() }
    }

    fn at(p: &Private, runs: &[Run], upto: u32) -> Option<ForkAt> {
        fork_point(p, runs, "codex", upto).map(|f| {
            assert_eq!(f.thread, "c");
            f.at
        })
    }

    #[test]
    fn a_run_with_a_ref_forks_at_its_turn() {
        let (mut p, runs) = thread();
        p.refs.insert(1, reference("c", "t1"));
        assert_eq!(at(&p, &runs, 1), Some(ForkAt::Turn("t1".into())));
        // A ref from a conversation the provider no longer has is no use.
        p.refs.insert(1, reference("old", "t1"));
        assert_eq!(at(&p, &runs, 1), None);
    }

    #[test]
    fn without_a_ref_the_latest_state_or_minus_the_later_turns() {
        let (mut p, runs) = thread();
        assert_eq!(at(&p, &runs, 3), Some(ForkAt::Latest));
        // Run 3 is in this conversation (its ref says so): drop its two turns.
        p.refs.insert(3, reference("c", "t3"));
        assert_eq!(at(&p, &runs, 1), Some(ForkAt::DropLast(2)));
        // Unknown membership of a later run: not native.
        p.refs.clear();
        assert_eq!(at(&p, &runs, 1), None);
    }

    #[test]
    fn runs_the_conversation_does_not_hold_are_not_native() {
        let (mut p, mut runs) = thread();
        assert_eq!(at(&p, &runs, 2), None, "another provider's run");
        assert_eq!(fork_point(&p, &runs, "claude", 2), None, "a provider with no conversation");
        assert_eq!(at(&p, &runs, 4), None, "no such run");
        runs[0].status = RunStatus::RolledBack;
        assert_eq!(at(&p, &runs, 1), None, "rolled back");
        runs[0].status = RunStatus::Failed;
        p.turns.remove(&1);
        assert_eq!(at(&p, &runs, 1), None, "never reached the provider");
        p.seen.insert("codex".into(), 0);
        assert_eq!(at(&p, &runs, 3), None, "newer than the conversation");
    }
}
