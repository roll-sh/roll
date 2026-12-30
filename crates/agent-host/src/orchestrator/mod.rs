//! The orchestrator: a [`Host`] makes this machine behave like a T3 Code server
//! (docs/code/agents.md). It owns every record, runs the provider sessions, and turns their
//! events into entities.
//!
//! Ported from T3 Code's `apps/server/src/orchestration-v2/` (`Orchestrator.ts`,
//! `ThreadMessageIntake.ts`, `RunExecutionService.ts`, `ProviderEventIngestor.ts`,
//! `RunFinalizationService.ts`, `CommandReceiptStore.ts`), trimmed to agent-proto's model.
//!
//! - Every record lives in the [`Store`]; a change is written (with its `seq`) before it is
//!   broadcast, so a subscriber never sees an upsert that a restart would lose.
//! - Each thread has one runtime ([`Rt`]) behind an async lock: commands and the thread's provider
//!   events take it in turn, so a thread's records change one step at a time. Provider events are
//!   drained into an unbounded queue as they arrive, so a provider waiting on its event channel
//!   can never deadlock a command that is waiting on the provider.
//! - Command ids are idempotency keys per sender (T3's command receipts): a command is recorded
//!   as started before it runs and its reply is stored after, so the same sender and id get that
//!   reply again (also after a restart), and a command a crash cut short never runs twice.

mod attachments;
mod cleanup;
mod disk;
mod endpoints;
mod forwards;
mod gateway;
mod handoff;
mod idle;
mod lower;
mod pool;
mod instructions;
mod probes;
mod projects;
mod queries;
mod registry;
mod runs;
mod settings;
mod settle;
mod tasks;
mod terminals;
mod threads;
mod whole_diff;

pub(crate) use tasks::{Delegation, TaskError};

use crate::Outbound;
use crate::config::Config;
use crate::provider::{Provider, Session};
use crate::store::{Receipt, Store};
use agent_proto::*;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex as AsyncMutex, broadcast};

/// Command receipts are kept this long (a client retries within seconds; a week is generous).
const RECEIPT_DAYS: u64 = 7;

pub struct Host {
    me: Weak<Host>,
    config: Config,
    store: Store,
    /// The providers on offer; agents installed from the ACP registry come and go while it runs
    /// (`registry.rs`). Read it through [`Host::provider`] and [`Host::providers`].
    providers: std::sync::RwLock<BTreeMap<ProviderId, Arc<dyn Provider>>>,
    /// The ACP registry: its index, and the agents installed from it (`crate::registry`).
    registry: crate::registry::Registry,
    out: broadcast::Sender<Outbound>,
    /// What `hello` says now; commands that need a provider's probe wait on it (`probes.rs`).
    info: tokio::sync::watch::Sender<MachineInfo>,
    probes: probes::Probes,
    /// Held while folders are cleared (`disk.clear`): one at a time.
    #[cfg(target_os = "linux")]
    clearing: Arc<tokio::sync::Mutex<()>>,
    /// One `publish_info` at a time.
    publishing: AsyncMutex<()>,
    threads: std::sync::Mutex<HashMap<ThreadId, Arc<AsyncMutex<Rt>>>>,
    /// Commands in flight by sender and id, so a retry that races the first call waits for its
    /// receipt.
    inflight: std::sync::Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    /// Serializes changes to project records (path uniqueness, cascading deletes, settings and
    /// pull results).
    projects: AsyncMutex<()>,
    /// One pull at a time (`projects.rs`).
    pulling: AsyncMutex<()>,
    terminals: std::sync::Mutex<HashMap<TerminalId, Arc<terminals::LiveTerminal>>>,
    /// One turn's `bot.lower` lowers every bot turn here (`lower.rs`): agents run as a user of
    /// their own, the same for every turn (a bot's own sandbox).
    sandbox_wide: std::sync::atomic::AtomicBool,
    /// roll's orchestrator MCP server, given to every provider session.
    pub(crate) mcp: crate::mcp::Server,
    /// Delegated tasks in flight (`tasks.rs`).
    tasks: tasks::Tasks,
    /// The machine's settings, laid over `config` (`settings.rs`).
    settings: std::sync::Mutex<MachineSettings>,
    /// One `machine.configure` at a time.
    configuring: AsyncMutex<()>,
    /// Woken when the settings change (auto-pull's pace).
    settings_changed: Arc<tokio::sync::Notify>,
    /// Finds projects' logos (`projects.rs`, `logo.rs`).
    logos: Arc<crate::logo::Logos>,
    /// The key pair endpoint keys are sealed to (`crate::endpoints`).
    seal: crate::endpoints::SealKey,
    /// The endpoints set from roll, with their keys (`endpoints.rs`).
    endpoints: std::sync::Mutex<Vec<crate::endpoints::Live>>,
    /// roll's model gateway, when this machine hosts it (`gateway.rs`).
    gateway: gateway::Hosting,
    /// An org's pool, when this machine hosts it (`pool.rs`).
    pool: pool::Pooling,
    /// Ports forwarded over the relay link (`forwards.rs`, `crate::tunnel`).
    forwards: Arc<crate::tunnel::Forwards>,
    /// Commands run on this sandbox from outside (`crate::runs`).
    runs: Arc<crate::runs::Runs>,
    /// One `forward.*` at a time.
    forwarding: AsyncMutex<()>,
    /// Whether the gateways this machine's endpoints use answer (their fallback).
    gateway_health: crate::gateway::Health,
    /// Each thread's idle compaction timer (`idle.rs`).
    idle_timers: std::sync::Mutex<HashMap<ThreadId, tokio::task::AbortHandle>>,
    /// Threads whose files changed outside a run, waiting to be counted (`whole_diff.rs`).
    whole_diff: whole_diff::Pending,
}

/// Why a command failed; becomes `Reply::Error`.
#[derive(Debug)]
pub(crate) enum Fail {
    NotFound(String),
    Invalid(String),
    Conflict(String),
    Provider(String),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for Fail {
    fn from(e: anyhow::Error) -> Self {
        Fail::Internal(e)
    }
}

pub(crate) type Res<T> = Result<T, Fail>;

impl Fail {
    /// A clone's or publish's failure: a refusal is `invalid`; a network failure
    /// ([`crate::git::Network`]) is `internal` and [`Fail::is_transient`].
    pub(crate) fn git(e: anyhow::Error) -> Fail {
        if e.downcast_ref::<crate::git::Network>().is_some() { Fail::Internal(e) } else { Fail::Invalid(format!("{e:#}")) }
    }

    /// Nothing was kept and trying again may work: no receipt is stored, so a retry with the same
    /// command id runs again (a clone or push that failed on the network).
    fn is_transient(&self) -> bool {
        matches!(self, Fail::Internal(e) if e.downcast_ref::<crate::git::Network>().is_some())
    }

    fn into_reply(self) -> Reply {
        let (code, message) = match self {
            Fail::NotFound(m) => (ErrorCode::NotFound, m),
            Fail::Invalid(m) => (ErrorCode::Invalid, m),
            Fail::Conflict(m) => (ErrorCode::Conflict, m),
            Fail::Provider(m) => (ErrorCode::Provider, m),
            Fail::Internal(e) => {
                tracing::warn!("agent command failed: {e:#}");
                (ErrorCode::Internal, format!("{e:#}"))
            }
        };
        Reply::Error(ReplyError { code, message })
    }
}

/// The orchestrator's private per-thread state, kept in `thread_state` (never mirrored).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Private {
    /// The provider's own conversation id, per provider id.
    #[serde(default)]
    native: BTreeMap<String, String>,
    /// Queued messages an agent sent or edited (`agent:<name>`): whenever one runs (drained or
    /// promoted) the thread is held to `auto_edit` first (agent_proto `feature::AGENT_CEILING`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub(crate) agent_queued: std::collections::BTreeSet<String>,
    /// The newest run ordinal each provider's native conversation contains. A provider missing
    /// here starts fresh and gets the whole thread (and `preamble`) handed over.
    #[serde(default)]
    seen: BTreeMap<String, u32>,
    /// How many native turns each run (by ordinal) took: one, plus one per steering restart.
    #[serde(default)]
    turns: BTreeMap<u32, u32>,
    /// Where each run (by ordinal) ended in its provider's native conversation (`TurnRef`): a
    /// fork at that run starts there.
    #[serde(default)]
    refs: BTreeMap<u32, NativeRef>,
    /// Per provider whose rollbacks resume at a turn ([`RollbackStyle::ResumeAt`]): the turn of
    /// its native conversation that the thread goes on from after a rollback (T3's
    /// `nativeConversationHeadRef`). Every session resumes there until a turn goes past it.
    ///
    /// [`RollbackStyle::ResumeAt`]: crate::provider::RollbackStyle::ResumeAt
    #[serde(default)]
    heads: BTreeMap<String, NativeRef>,
    /// How a fork gets its parent's conversation; its first session settles it.
    #[serde(default)]
    transfer: Option<Transfer>,
    /// Context inherited from a parent thread (a fork's summary of its parent).
    #[serde(default)]
    preamble: Option<String>,
    /// The title is a placeholder: the first message names the thread.
    #[serde(default)]
    auto_title: bool,
    /// The commit of the newest live checkpoint: the base of the next run's diff.
    #[serde(default)]
    head: Option<String>,
    /// It was published to a roll code repo and that change hasn't landed or closed yet
    /// (`thread.change_ended`): `AutoSettle::keep_changes` keeps it from settling for inactivity.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    change_open: bool,
    /// Each checkpoint's base commit (the checkpoint it is diffed against).
    #[serde(default)]
    from: BTreeMap<String, String>,
    /// Its last publish couldn't reach roll and went to GitHub as a pull request instead; the
    /// next publish that reaches roll replaces it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) github_queued: Option<QueuedOnGithub>,
    /// A roll bot's thread (`bot.start`): roll code's MCP server for its current turn, and
    /// whether its provider starts without the checkout's own config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) bot: Option<BotPrivate>,
    /// An agent a bot's turn started (docs/code/bots.md, "Agents a bot starts"): it runs as the
    /// bot does (its isolation and pool), with no MCP server at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) bot_child: Option<BotChild>,
    /// The roll bot's turn this thread is (`bot.start`'s `turn`, `thread.create`'s and
    /// `thread.fork`'s `bot_turn`; its agents and forks inherit it): `bot.lower` lowers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) bot_turn: Option<String>,
    /// A roll bot made it (`thread.create`'s `guide`), or it's an agent or a fork of a bot's
    /// thread, whoever asked ([`Private::guide_on`]): the project's own instructions as roll read
    /// them, in place of the checkout's own config; empty when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) guide: Option<String>,
    /// It was a lowered turn's (`bot.lower`): it runs in `auto_edit` at most for good, whichever
    /// turn goes on in it, and its agents and forks too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) lowered: bool,
    /// Its session was to stop for certain (`bot.lower`) and its provider hasn't said its turn
    /// (and every agent of it) stopped: kept until it does ([`Host::lower_running`] asks again),
    /// and `bot.lower` never answers Ok while a thread of the turn has it.
    /// What it still owes ([`crate::provider::Session::owed`]), asked of the provider that ran it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) unresolved_stop: Option<Owed>,
}

impl Private {
    /// A roll bot's: its turns, the threads they start, and those threads' agents and forks.
    pub(crate) fn of_bot(&self) -> bool {
        self.bot.is_some() || self.bot_child.is_some() || self.bot_turn.is_some() || self.guide.is_some()
    }

    /// `bot.start` asked for sealed commands ([`crate::seal`]), for this thread or the bot's that
    /// started it.
    pub(crate) fn sealed(&self) -> bool {
        self.bot.as_ref().map(|b| b.sealed).or(self.bot_child.as_ref().map(|c| c.sealed)).unwrap_or(false)
    }

    /// And no one is there to answer.
    pub(crate) fn unattended(&self) -> bool {
        self.bot.as_ref().map(|b| b.unattended).or(self.bot_child.as_ref().map(|c| c.unattended)).unwrap_or(false)
    }

    /// What its agents and forks keep of [`Private::guide`]: a mark for every bot's thread, its
    /// turn's own too (that one was told in its prompt).
    pub(crate) fn guide_on(&self) -> Option<String> {
        self.guide.clone().or_else(|| self.of_bot().then(String::new))
    }
}

/// What a stop that failed owes: the provider that ran the session, and its ids of what may run on.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Owed {
    pub provider: agent_proto::ProviderId,
    pub ids: Vec<String>,
}

/// What an agent a bot started keeps from the bot: how its provider runs, never a token.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BotChild {
    pub isolated: bool,
    /// [`BotPrivate::sealed`] and [`BotPrivate::unattended`], the bot's.
    #[serde(default)]
    pub sealed: bool,
    #[serde(default)]
    pub unattended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<agent_proto::BotPool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<agent_proto::BotGateway>,
}

/// What a bot's thread keeps for its provider sessions (docs/code/bots.md §7.3: the turn's token
/// lives in the provider's MCP config, in `agent.db` until then).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BotPrivate {
    pub mcp: BotMcp,
    /// The turn's other MCP servers (`bot.start`'s `more_mcp`: roll's platform MCP with the turn's
    /// grant, docs/code/bots.md §5.14), each with its own credential, kept here as `mcp` is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more_mcp: Vec<BotMcp>,
    pub isolated: bool,
    /// The org's pool for this turn (§6.3): its client key stays sealed to this daemon here and
    /// is opened only as the provider's session starts. `Debug` never prints the box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<agent_proto::BotPool>,
    /// The owner's model gateway for this turn (docs/code/bots.md §6.1): the bot's client key on
    /// this home, its box always filled in here (`bot_start` takes it from the ones kept when the
    /// relay names the client alone). `Debug` never prints the box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<agent_proto::BotGateway>,
    /// How many agents the turn may run at once: with any, its session also gets this daemon's
    /// orchestrator MCP as server `agents`.
    #[serde(default)]
    pub agents: u8,
    /// `bot.start`'s `sealed`: its commands run sealed and unasked, where this machine can.
    #[serde(default)]
    pub sealed: bool,
    /// `bot.start`'s `unattended`: no one is there to answer what it asks.
    #[serde(default)]
    pub unattended: bool,
}

/// A publish queued on GitHub while roll was unreachable (docs/code/agents.md, "When roll is down").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct QueuedOnGithub {
    pub pr: u64,
    pub url: String,
    pub branch: String,
    pub land: bool,
    pub at: u64,
}

/// A turn in a provider's native conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NativeRef {
    /// The conversation (`NativeThread`).
    thread: String,
    /// The turn's ref (`TurnRef`).
    turn: String,
}

/// A fork's context transfer from its parent (T3's `ContextTransfer` of type `fork`): pending
/// until the fork's first session, then resolved natively or portably.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub(crate) enum Transfer {
    /// Fork the parent's native conversation with `provider` at the end of its run `upto`, if
    /// the fork's first session is on that provider and the point is reachable.
    Pending { provider: String, upto: u32 },
    /// The fork's conversation with `provider` is a native copy of the parent's
    /// (`resolved_native`), made at turn `from` of the parent's conversation when the fork point
    /// was one (T3 keeps the copy's head message id). Rolling the fork back to before its own
    /// first run copies the parent's conversation there again.
    Native {
        #[serde(default)]
        provider: String,
        #[serde(default)]
        from: Option<NativeRef>,
    },
    /// The fork's provider starts fresh with the summary in `preamble` (`resolved_portable`).
    Portable,
}

/// A thread's live state.
pub(crate) struct Rt {
    thread: Thread,
    private: Private,
    /// The checkout is a git work tree (checkpoints and diffs work).
    git: bool,
    live: Option<Live>,
    active: Option<runs::Active>,
    /// Bumped for every session, so events from a replaced session are ignored.
    generation: u64,
    /// The thread was deleted; whoever still holds this runtime must stop.
    gone: bool,
    /// When its last run ended: a live session idle for [`cleanup::IDLE_SESSION`] closes.
    idle_since: Option<Millis>,
}

/// A running provider session and what it was started with.
pub(crate) struct Live {
    provider: ProviderId,
    session: Arc<dyn Session>,
    generation: u64,
    capabilities: Capabilities,
    model: Option<String>,
    effort: Option<String>,
    options: ModelOptions,
    runtime: RuntimeMode,
    interaction: InteractionMode,
    /// Its asks are answered at once, by no one ([`crate::provider::SessionConfig::unattended`]).
    alone: bool,
}

pub(crate) fn now() -> Millis {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// A random id suffix: 16 lowercase hex digits.
pub(crate) fn suffix() -> String {
    format!("{:016x}", rand::random::<u64>())
}

impl Host {
    /// Opens the store in `config.home`, recovers from a previous process (runs waiting on their
    /// user stay waiting, other running runs become `interrupted` and their requests `cancelled`,
    /// terminals `exited`) and gathers machine info.
    pub async fn open(config: Config, providers: Vec<Arc<dyn Provider>>) -> anyhow::Result<Arc<Host>> {
        std::fs::create_dir_all(&config.home)?;
        if crate::user::agent().is_some() {
            // Agents run as their own user: the daemon's data is its alone, and what they work in
            // is theirs (docs/code/agents.md, "Two users").
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&config.home, std::fs::Permissions::from_mode(0o700))?;
            let work = config.work_dir();
            crate::user::as_agent(|| std::fs::create_dir_all(&work))?;
        }
        let store = Store::open(&config.db_path())?;
        crate::copied::settle(&config, &store)?;
        threads::mark_bots_threads(&store)?;
        store.prune_receipts(now().saturating_sub(RECEIPT_DAYS * 86_400_000))?;
        let providers: BTreeMap<_, _> = providers.into_iter().map(|p| (p.id(), p)).collect();
        let registry = crate::registry::Registry::new(&config);
        let settings = Host::stored_settings(&store);
        let seal = crate::endpoints::SealKey::load_or_create(&store, config.seal_p256)?;
        let endpoints = Host::stored_endpoints(&store);
        let probes = probes::Probes::load(&store);
        let (out, _) = broadcast::channel(8192);
        let (mcp, listener) = crate::mcp::Server::bind().await?;
        let (tasks, task_work) = tasks::Tasks::new();
        let host = Arc::new_cyclic(|me| Host {
            me: me.clone(),
            config,
            store,
            providers: std::sync::RwLock::new(providers),
            registry,
            out,
            info: tokio::sync::watch::Sender::new(MachineInfo {
                hostname: hostname(),
                os: std::env::consts::OS.into(),
                arch: std::env::consts::ARCH.into(),
                version: agent_proto::VERSION.into(),
                home: String::new(),
                file_attachments: true,
                providers: Vec::new(),
                settings: None,
                seal_key: None,
                pool: None,
                features: crate::user::features(),
            }),
            probes,
            #[cfg(target_os = "linux")]
            clearing: Arc::default(),
            publishing: AsyncMutex::new(()),
            threads: std::sync::Mutex::new(HashMap::new()),
            inflight: std::sync::Mutex::new(HashMap::new()),
            projects: AsyncMutex::new(()),
            pulling: AsyncMutex::new(()),
            terminals: std::sync::Mutex::new(HashMap::new()),
            sandbox_wide: std::sync::atomic::AtomicBool::new(crate::user::agent().is_some()),
            mcp,
            tasks,
            settings: std::sync::Mutex::new(settings),
            configuring: AsyncMutex::new(()),
            settings_changed: Arc::new(tokio::sync::Notify::new()),
            logos: Arc::default(),
            seal,
            endpoints: std::sync::Mutex::new(endpoints),
            gateway: gateway::Hosting::default(),
            pool: pool::Pooling::default(),
            forwards: crate::tunnel::Forwards::new(),
            runs: Arc::default(),
            forwarding: AsyncMutex::new(()),
            gateway_health: crate::gateway::Health::default(),
            idle_timers: std::sync::Mutex::new(HashMap::new()),
            whole_diff: whole_diff::Pending::default(),
        });
        host.configure_providers();
        // Hello goes out with what's known; each provider's status follows as its probe answers.
        host.probe_providers();
        host.publish_info().await;
        host.spawn_endpoints_start();
        host.spawn_gateway_start();
        host.spawn_pool_start();
        host.spawn_forwards_start();
        host.recover()?;
        host.mcp.start(Arc::downgrade(&host), listener);
        tasks::spawn_worker(Arc::downgrade(&host), task_work);
        projects::spawn_puller(Arc::downgrade(&host));
        settle::spawn_sweeper(Arc::downgrade(&host));
        whole_diff::spawn_counting(Arc::downgrade(&host));
        disk::spawn_keeper(Arc::downgrade(&host));
        Ok(host)
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Where roll's orchestrator MCP server listens (`http://<loopback>:<port>/mcp`).
    pub fn mcp_url(&self) -> String {
        self.mcp.url()
    }

    /// After a previous process: a run that was only waiting on its user stays waiting (parked:
    /// its pending requests are answered by a new turn on the resumed conversation, `runs.rs`),
    /// every other unfinished run is interrupted with its requests cancelled, and terminals have
    /// exited.
    fn recover(&self) -> anyhow::Result<()> {
        let at = now();
        let mut changed = Vec::new();
        for entity in self.store.list(EntityKind::Project)? {
            if let Entity::Project(mut p) = entity && matches!(p.clone_status, Some(CloneStatus::Cloning { .. })) {
                p.clone_status = Some(CloneStatus::Failed);
                p.updated_at = at;
                changed.push(Entity::Project(p));
            }
        }
        let requests: Vec<Request> =
            self.store.list(EntityKind::Request)?.into_iter().filter_map(|e| if let Entity::Request(r) = e { Some(r) } else { None }).collect();
        let pending = |run: &RunId| requests.iter().filter(|r| &r.run == run && r.status == RequestStatus::Pending).count() as u32;
        let mut parked = std::collections::HashSet::new();
        let mut newest: HashMap<ThreadId, (u32, RunId)> = HashMap::new();
        for entity in self.store.list(EntityKind::Run)? {
            let Entity::Run(mut run) = entity else { continue };
            if newest.get(&run.thread).is_none_or(|(ordinal, _)| *ordinal < run.ordinal) {
                newest.insert(run.thread.clone(), (run.ordinal, run.id.clone()));
            }
            if !run.status.is_terminal() {
                if run.status == RunStatus::Waiting && pending(&run.id) > 0 {
                    parked.insert(run.id.clone());
                    continue;
                }
                run.status = RunStatus::Interrupted;
                run.completed_at = Some(at);
                run.error.get_or_insert_with(|| "the daemon restarted".into());
                changed.push(Entity::Run(run));
            }
        }
        for entity in self.store.list(EntityKind::Node)? {
            if let Entity::Node(mut node) = entity
                && matches!(node.status, NodeStatus::Running | NodeStatus::Waiting)
            {
                // A parked run's requests still wait; anything else of it stopped with its turn.
                let waits = parked.contains(&node.run)
                    && matches!(&node.body, NodeBody::Request { request } if requests.iter().any(|r| &r.id == request && r.status == RequestStatus::Pending));
                if waits {
                    continue;
                }
                node.status = NodeStatus::Interrupted;
                node.completed_at = Some(at);
                changed.push(Entity::Node(node));
            }
        }
        for mut request in requests.iter().cloned() {
            if request.status == RequestStatus::Pending && !parked.contains(&request.run) {
                request.status = RequestStatus::Cancelled;
                request.resolved_at = Some(at);
                changed.push(Entity::Request(request));
            }
        }
        for entity in self.store.list(EntityKind::Thread)? {
            let Entity::Thread(mut thread) = entity else { continue };
            // Opening a sub-agent that ended before this start doesn't wake its parent with the old
            // result. One that waits on its user still does once it ends.
            if thread.lineage.as_ref().is_some_and(|l| l.relation == Relation::Subagent)
                && let Some((_, run)) = newest.remove(&thread.id).filter(|(_, run)| !parked.contains(run))
            {
                self.tasks.ended_before(&thread.id, run);
            }
            if let Some(run) = thread.active_run.clone().filter(|r| parked.contains(r)) {
                let waiting = pending(&run);
                if (thread.status, thread.pending_requests) != (ThreadStatus::Waiting, waiting) {
                    thread.status = ThreadStatus::Waiting;
                    thread.pending_requests = waiting;
                    thread.updated_at = at;
                    changed.push(Entity::Thread(thread));
                }
            } else if thread.status.is_busy() || thread.active_run.is_some() || thread.pending_requests > 0 {
                thread.status = ThreadStatus::Idle;
                thread.active_run = None;
                thread.pending_requests = 0;
                thread.activity = None;
                thread.updated_at = at;
                changed.push(Entity::Thread(thread));
            }
        }
        for entity in self.store.list(EntityKind::Terminal)? {
            if let Entity::Terminal(mut terminal) = entity
                && terminal.status == TerminalStatus::Running
            {
                terminal.status = TerminalStatus::Exited;
                changed.push(Entity::Terminal(terminal));
            }
        }
        self.store.put(changed, |_| {})?;
        Ok(())
    }

    /// Stops cleanly (SIGTERM: a sandbox going to sleep, `docker stop`, Ctrl-C). A run that only
    /// waits on its user is parked as it is (its requests are answered after the next start, see
    /// [`recover`](Host::recover)); any other run is interrupted; every provider session is
    /// closed, so providers write their conversations out; terminals are hung up. Every record
    /// it writes is in the store when this returns: the link sends them before the process ends
    /// ([`crate::relay::run`]).
    pub async fn shutdown(&self) {
        let threads: Vec<_> = self.threads.lock().unwrap().values().cloned().collect();
        for rt in threads {
            let mut rt = rt.lock_owned().await;
            if rt.gone {
                continue;
            }
            if let Err(e) = self.stop_thread(&mut rt).await {
                tracing::warn!("stopping {}: {e:#}", rt.thread.id);
            }
        }
        let live: Vec<TerminalId> = self.terminals.lock().unwrap().keys().cloned().collect();
        let mut exited = Vec::new();
        for id in live {
            self.hang_up(&id);
            if let Some(Entity::Terminal(mut t)) = self.store.get(EntityKind::Terminal, id.as_str()).ok().flatten()
                && t.status == TerminalStatus::Running
            {
                t.status = TerminalStatus::Exited;
                exited.push(Entity::Terminal(t));
            }
        }
        if let Err(e) = self.put(exited) {
            tracing::warn!("recording terminals as exited: {e:#}");
        }
        self.stop_gateway().await;
    }

    /// Writes records and broadcasts them once they are durable.
    pub(crate) fn put(&self, entities: Vec<Entity>) -> anyhow::Result<()> {
        self.store.put(entities, |stamped| {
            for s in stamped {
                let _ = self.out.send(Outbound::Entity(Box::new(s.clone())));
            }
            self.tasks.observe(stamped);
        })?;
        Ok(())
    }

    pub(crate) fn delta(&self, delta: Delta) {
        let _ = self.out.send(Outbound::Delta(delta));
    }

    pub(crate) fn provider(&self, id: &ProviderId) -> Res<Arc<dyn Provider>> {
        self.providers.read().unwrap().get(id).cloned().ok_or_else(|| Fail::Invalid(format!("no provider {} on this machine", id.0)))
    }

    /// The providers on offer now.
    pub(crate) fn providers(&self) -> Vec<(ProviderId, Arc<dyn Provider>)> {
        self.providers.read().unwrap().iter().map(|(id, p)| (id.clone(), p.clone())).collect()
    }

    pub(crate) fn has_provider(&self, id: &ProviderId) -> bool {
        self.providers.read().unwrap().contains_key(id)
    }

    pub(crate) fn project(&self, id: &ProjectId) -> Res<Project> {
        let p = self.project_record(id)?;
        match p.clone_status {
            Some(CloneStatus::Cloning { .. }) => Err(Fail::Conflict("the project is still cloning".into())),
            Some(CloneStatus::Failed) => Err(Fail::Conflict("the clone failed. Add the project again to retry".into())),
            None => Ok(p),
        }
    }

    fn project_record(&self, id: &ProjectId) -> Res<Project> {
        match self.store.get(EntityKind::Project, id.as_str())? {
            Some(Entity::Project(p)) => Ok(p),
            _ => Err(Fail::NotFound(format!("no project {id}"))),
        }
    }

    pub(crate) fn stored_thread(&self, id: &ThreadId) -> Res<Thread> {
        match self.store.get(EntityKind::Thread, id.as_str())? {
            Some(Entity::Thread(t)) => Ok(t),
            _ => Err(Fail::NotFound(format!("no thread {id}"))),
        }
    }

    pub(crate) fn runs_of(&self, thread: &ThreadId) -> anyhow::Result<Vec<Run>> {
        let mut runs: Vec<Run> = self
            .store
            .of_thread(thread, EntityKind::Run)?
            .into_iter()
            .filter_map(|e| if let Entity::Run(r) = e { Some(r) } else { None })
            .collect();
        runs.sort_by_key(|r| r.ordinal);
        Ok(runs)
    }

    pub(crate) fn nodes_of(&self, thread: &ThreadId) -> anyhow::Result<Vec<Node>> {
        Ok(self
            .store
            .of_thread(thread, EntityKind::Node)?
            .into_iter()
            .filter_map(|e| if let Entity::Node(n) = e { Some(n) } else { None })
            .collect())
    }

    pub(crate) fn checkpoints_of(&self, thread: &ThreadId) -> anyhow::Result<Vec<Checkpoint>> {
        let mut checkpoints: Vec<Checkpoint> = self
            .store
            .of_thread(thread, EntityKind::Checkpoint)?
            .into_iter()
            .filter_map(|e| if let Entity::Checkpoint(c) = e { Some(c) } else { None })
            .collect();
        checkpoints.sort_by_key(|c| c.ordinal);
        Ok(checkpoints)
    }

    /// The thread's runtime, loaded on first use. Lock it and check `gone`.
    pub(crate) async fn rt(&self, id: &ThreadId) -> Res<Arc<AsyncMutex<Rt>>> {
        if let Some(rt) = self.threads.lock().unwrap().get(id) {
            return Ok(rt.clone());
        }
        let thread = self.stored_thread(id)?;
        let private: Private = self.store.thread_state(id)?.unwrap_or_default();
        let git = crate::git::root(&self.git_dir(&thread)).await.is_some();
        let active = self.parked_run(&thread)?;
        let rt = Rt { thread, private, git, live: None, active, generation: 0, gone: false, idle_since: None };
        let mut threads = self.threads.lock().unwrap();
        Ok(threads.entry(id.clone()).or_insert_with(|| Arc::new(AsyncMutex::new(rt))).clone())
    }

    /// The run a thread waits in with no provider turn behind it ([`recover`](Host::recover) kept
    /// it waiting), if it has one.
    fn parked_run(&self, thread: &Thread) -> anyhow::Result<Option<runs::Active>> {
        let Some(run_id) = &thread.active_run else { return Ok(None) };
        let Some(Entity::Run(run)) = self.store.get(EntityKind::Run, run_id.as_str())? else { return Ok(None) };
        if run.status != RunStatus::Waiting {
            return Ok(None);
        }
        let nodes = self.nodes_of(&thread.id)?.into_iter().filter(|n| n.run == run.id).collect();
        let requests = self
            .store
            .of_thread(&thread.id, EntityKind::Request)?
            .into_iter()
            .filter_map(|e| if let Entity::Request(r) = e { Some(r) } else { None })
            .filter(|r| r.run == run.id)
            .collect();
        Ok(Some(runs::Active::parked(run, nodes, requests, thread.usage)))
    }

    /// Locks a thread's runtime, refusing a deleted thread.
    pub(crate) async fn lock(&self, id: &ThreadId) -> Res<tokio::sync::OwnedMutexGuard<Rt>> {
        let rt = self.rt(id).await?.lock_owned().await;
        if rt.gone {
            return Err(Fail::NotFound(format!("no thread {id}")));
        }
        Ok(rt)
    }

    pub(crate) fn save_private(&self, rt: &Rt) -> anyhow::Result<()> {
        self.store.put_thread_state(&rt.thread.id, &rt.private)
    }

    async fn execute(&self, by: &str, command: Command, grant: Option<CodeGrant>, ceiling: Option<RuntimeMode>) -> Res<Reply> {
        match &command {
            Command::ThreadCreate { attachments, .. }
            | Command::MessageSend { attachments, .. }
            | Command::MessageEdit { attachments: Some(attachments), .. } => attachments::check(attachments)?,
            _ => {}
        }
        // An agent's command (`agent:<name>`) never runs a turn above `auto_edit`, whoever's
        // thread it reaches (agent_proto::feature::AGENT_CEILING): a fork of a `full_access`
        // thread gets `auto_edit`, and a message or an edit lowers the thread first, under its
        // lock (`message_send`, `message_edit`). The one exception is the relay's `ceiling`:
        // [`agent_capped`] says when it lifts that.
        let capped = |bot_turn: Option<&str>| agent_capped(by, ceiling, bot_turn, crate::user::agent().is_some());
        // A thread an agent makes or sets runs at `auto_edit` at most, unless the ceiling lifts it
        // (the relay sends the same command again after a reconnect, maybe to another daemon).
        let held = |mode: RuntimeMode, bot_turn: Option<&str>| match mode {
            RuntimeMode::FullAccess if capped(bot_turn) => RuntimeMode::AutoEdit,
            mode => mode,
        };
        match command {
            Command::ProjectAdd { background: true, path, name, clone: Some(repo) } => self.start_clone(path, name, repo, grant).await,
            Command::ProjectAdd { path, name, clone, .. } => self.project_add(path, name, clone, grant).await,
            Command::ProjectRemove { project } => self.project_remove(&project).await,
            Command::ProjectUpdate { project, name, settings } => self.project_update(&project, name, settings, grant).await,
            Command::ProjectPull { project } => self.project_pull(&project, grant).await,
            Command::ProjectCleanup { project } => self.project_cleanup(&project).await,
            Command::ThreadCreate {
                project,
                provider,
                model,
                effort,
                options,
                runtime_mode,
                interaction_mode,
                worktree,
                title,
                prompt,
                attachments,
                orchestrator,
                bot_turn,
                guide,
            } => {
                let spec = threads::NewThread {
                    runtime_mode: held(runtime_mode, bot_turn.as_deref()),
                    project,
                    provider,
                    model,
                    effort,
                    options,
                    interaction_mode,
                    worktree,
                    title,
                    orchestrator,
                    bot_turn,
                    guide: guide.or_else(|| by_bot(by)),
                };
                self.thread_create(spec, prompt, attachments, grant).await
            }
            Command::BotStart { project, provider, model, effort, title, prompt, thread, branch, mcp, more_mcp, isolated, pool, gateway, lead, agents, private_to, runtime_mode, turn, sealed, unattended } => {
                let spec = threads::NewThread {
                    // A turn with no checkout (`lead`) runs in a directory of its own (`bot_start`); a worker's needs its repo's.
                    project: project.unwrap_or_else(|| ProjectId(String::new())),
                    provider,
                    model,
                    effort,
                    options: ModelOptions::new(),
                    // The relay's to decide (`full_access` on the bot's own sandbox); its agents
                    // inherit it. Never `full_access` where agents run as this daemon's own user.
                    runtime_mode: match runtime_mode.unwrap_or(RuntimeMode::AutoEdit) {
                        RuntimeMode::FullAccess if crate::user::agent().is_none() => RuntimeMode::AutoEdit,
                        mode => mode,
                    },
                    interaction_mode: InteractionMode::Default,
                    worktree: true,
                    title: Some(title),
                    orchestrator: false,
                    bot_turn: turn,
                    guide: None,
                };
                self.bot_start(spec, prompt, thread, branch, BotPrivate { mcp: *mcp, more_mcp, isolated, pool, gateway: gateway.map(|g| *g), agents, sealed, unattended }, lead, private_to, grant).await
            }
            Command::ThreadConfigure { thread, title, provider, model, effort, options, runtime_mode, interaction_mode, bot_turn } => {
                let runtime_mode = runtime_mode.map(|m| held(m, bot_turn.as_deref()));
                self.thread_configure(&thread, title, provider, model, effort, options, runtime_mode, interaction_mode, bot_turn.as_deref()).await
            }
            Command::ThreadFork { thread, at, worktree, runtime_mode, bot_turn } => {
                let agent_sender = capped(bot_turn.as_deref());
                self.thread_fork(&thread, at, worktree, runtime_mode, bot_turn, agent_sender, by_bot(by)).await
            }
            Command::BotLower { turn } => self.bot_lower(&turn).await,
            Command::ThreadArchive { thread } => self.thread_archive(&thread, true).await,
            Command::ThreadUnarchive { thread } => self.thread_archive(&thread, false).await,
            Command::ThreadDelete { thread } => {
                self.stop_tasks(&thread).await;
                self.thread_delete(&thread).await.map(|()| Reply::Ok)
            }
            Command::ThreadSettle { thread } => self.thread_settle(&thread).await,
            Command::ThreadUnsettle { thread, restore } => self.thread_unsettle(&thread, restore).await,
            Command::ThreadSnooze { thread, until } => self.thread_snooze(&thread, until).await,
            Command::ThreadUnsnooze { thread } => self.thread_unsnooze(&thread).await,
            Command::ThreadVisit { thread } => self.thread_visit(&thread).await,
            Command::ThreadAutoSettle { thread, enabled } => self.thread_auto_settle(&thread, enabled).await,
            Command::ThreadChangeEnded { thread, landed } => self.thread_change_ended(&thread, landed).await,
            Command::MessageSend { thread, text, attachments, mode, bot_turn } => {
                self.message_send(&thread, text, attachments, mode, bot_turn.as_deref(), capped(bot_turn.as_deref())).await
            }
            Command::MessageUnqueue { thread, message } => self.message_unqueue(&thread, &message).await,
            Command::MessageEdit { thread, message, text, attachments, bot_turn } => {
                self.message_edit(&thread, &message, text, attachments, bot_turn.as_deref(), capped(bot_turn.as_deref())).await
            }
            Command::MessageReorder { thread, message, before, bot_turn } => {
                self.message_reorder(&thread, &message, before.as_deref(), bot_turn.as_deref()).await
            }
            Command::MessagePromote { thread, message, bot_turn } => {
                self.message_promote(&thread, &message, bot_turn.as_deref()).await
            }
            Command::RunInterrupt { thread, run } => {
                // A person's Stop still tries to stop every child even if the parent is gone.
                // Cleanup for a particular run needs a match before it can touch the children.
                let result = self.run_interrupt(&thread, run.as_ref()).await;
                if run.is_none() || matches!(result, Ok(true)) {
                    self.stop_tasks(&thread).await;
                }
                result.map(|_| Reply::Ok)
            }
            Command::RequestRespond { request, response, outside } => self.request_respond(by, &request, response, outside).await,
            Command::CheckpointRollback { thread, checkpoint } => self.checkpoint_rollback(&thread, &checkpoint).await,
            Command::ThreadPublish { thread, message, land } => self.thread_publish(&thread, &message, land, grant).await,
            Command::TerminalOpen { project, thread, command, script, cols, rows } => {
                self.terminal_open(project, thread, command, script, cols, rows).await
            }
            Command::TerminalInput { terminal, data } => self.terminal_input(&terminal, &data).await,
            Command::TerminalResize { terminal, cols, rows } => self.terminal_resize(&terminal, cols, rows).await,
            Command::TerminalClose { terminal } => self.terminal_close(&terminal).await,
            Command::TerminalScrollback { terminal } => self.terminal_scrollback(&terminal).await,
            Command::ProviderRefresh {} => {
                // Checking again: `hello` says so at once, and the reply comes once every probe
                // has answered (or stopped waiting).
                self.probe_providers();
                self.publish_info().await;
                self.probed(None).await;
                Ok(Reply::Ok)
            }
            Command::DiskLook {} => self.disk_look().await,
            Command::DiskClear { paths } => self.disk_clear(paths).await,
            Command::MachineConfigure { settings } => self.machine_configure(*settings).await,
            Command::EndpointSet { endpoint, key } => self.endpoint_set(endpoint, key).await,
            Command::EndpointRemove { endpoint } => self.endpoint_remove(&endpoint).await,
            Command::EndpointCheck { endpoint } => self.endpoint_check(&endpoint).await,
            Command::EndpointKey { endpoint, key } => self.endpoint_key(&endpoint, key).await,
            Command::GatewayConfigure { settings } => self.gateway_configure(*settings).await,
            Command::GatewayKey { upstream, key } => self.gateway_key(&upstream, key).await,
            Command::GatewayUpstreamKey { upstream, key } => self.gateway_upstream_key(&upstream, key).await,
            Command::GatewayClientIssue { name, machine, seal_key, public, limits, by } => {
                let new = model_gateway::store::NewClient { name, machine, public, limits, created_by: by };
                self.gateway_client_issue(new, &seal_key).await
            }
            Command::GatewayClientLimits { client, name, limits } => self.gateway_client_limits(&client, name.as_deref(), limits).await,
            Command::GatewayClientRevoke { client } => self.gateway_client_revoke(&client).await,
            Command::GatewayTest { upstream } => self.gateway_test(upstream.as_deref()).await,
            Command::GatewayRemove {} => self.gateway_remove().await,
            Command::GatewayStatus {} => self.gateway_status().await,
            Command::GatewayUsage { from, to, by, bucket, clients } => self.gateway_usage(from, to, by, bucket, &clients).await,
            Command::GatewayLog { after, before, limit, errors } => self.gateway_log(after, before, limit, errors).await,
            Command::GatewayLogBody { seq } => self.gateway_log_body(seq).await,
            Command::GatewaySigninStart { provider, flow, added_by } => self.gateway_signin_start(provider, flow, added_by).await,
            Command::GatewaySigninFinish { id, sealed } => self.gateway_signin_finish(&id, &sealed).await,
            Command::GatewaySigninStatus { id } => self.gateway_signin_status(&id).await,
            Command::GatewaySigninCancel { id } => self.gateway_signin_cancel(&id).await,
            Command::GatewayAccountRemove { account } => self.gateway_account_remove(&account).await,
            Command::GatewayAccountPause { account, paused } => self.gateway_account_pause(&account, paused).await,
            Command::GatewayRestart {} => self.gateway_restart().await,
            Command::GatewayExport { move_id, seal_key } => self.gateway_export(&move_id, &seal_key).await,
            Command::GatewayImport { move_id, settings, sealed } => self.gateway_import(&move_id, *settings, &sealed).await,
            Command::PoolSetup { settings } => self.pool_setup(settings).await,
            Command::PoolSettings { settings } => self.pool_settings(settings).await,
            Command::PoolStatus {} => self.pool_status().await,
            Command::PoolSigninStart { provider } => self.pool_signin_start(&provider).await,
            Command::PoolSigninFinish { signin, state, sealed } => self.pool_signin_finish(&signin, &state, &sealed).await,
            Command::PoolSigninStatus { state } => self.pool_signin_status(&state).await,
            Command::PoolSigninCancel { state } => self.pool_signin_cancel(&state).await,
            Command::PoolAccountSet { account, settings } => self.pool_account_set(&account, settings).await,
            Command::PoolAccountRemove { account } => self.pool_account_remove(&account).await,
            Command::PoolClient { client, seal_key, endpoint } => self.pool_client(&client, &seal_key, endpoint.as_deref()).await,
            Command::ForwardListen { forward, target, endpoint } => self.forward_listen(&forward, target, endpoint).await,
            Command::ForwardClose { forward } => self.forward_close(&forward).await,
            Command::PoolClientRevoke { client } => self.pool_client_revoke(&client).await,
            Command::PoolCooldownReset {} => self.pool_cooldown_reset().await,
            Command::PoolRemove {} => self.pool_remove().await,
            Command::RegistryList {} => self.registry_list().await,
            Command::RegistryInstall { agent } => self.registry_install(&agent).await,
            Command::RegistryRemove { agent } => self.registry_remove(&agent).await,
            Command::DiffGet { thread, run } => self.diff_get(&thread, run.as_ref()).await,
            Command::FsList { project, path } => self.fs_list(project.as_ref(), &path).await,
            Command::FsRead { project, path } => self.fs_read(&project, &path).await,
            Command::FsWrite { thread, path, text } => self.fs_write(&thread, &path, &text).await,
            Command::GitStatus { thread } => self.git_status(&thread).await,
        }
    }

    /// Adds a directory as a project; with `clone`, clones the roll code repo into it first
    /// (with the relay's `grant`), and the project records which repo it is.
    async fn project_add(&self, path: String, name: Option<String>, clone: Option<RepoRef>, grant: Option<CodeGrant>) -> Res<Reply> {
        let path = match &clone {
            Some(repo) => self.clone_target(&path, repo)?,
            None => crate::config::expand_tilde(path.trim()),
        };
        if !path.is_absolute() {
            return Err(Fail::Invalid("the path must be absolute".into()));
        }
        // A synchronous caller (a bot or automation) needs the checkout before its next command.
        let _guard = self.projects.lock().await;
        if let Some(repo) = &clone {
            let grant = grant
                .filter(|g| &g.repo == repo)
                .ok_or_else(|| Fail::Invalid(format!("cloning {}/{} needs access granted by the relay", repo.owner, repo.repo)))?;
            if self.store.list(EntityKind::Project)?.iter().any(|e| matches!(e, Entity::Project(p)
                if Path::new(&p.path) == path && matches!(p.clone_status, Some(CloneStatus::Cloning { .. })))) {
                return Err(Fail::Conflict("the project is still cloning".into()));
            }
            crate::git::clone_checkout(&grant, &path, crate::git::NETWORK_IDLE, None, self.config.code_api.as_deref())
                .await.map_err(Fail::git)?;
        }
        let path = tokio::fs::canonicalize(&path)
            .await
            .map_err(|e| Fail::Invalid(format!("{}: {e}", path.display())))?;
        if !tokio::fs::metadata(&path).await.map(|m| m.is_dir()).unwrap_or(false) {
            return Err(Fail::Invalid(format!("{} is not a directory", path.display())));
        }
        let path_str = path.to_str().ok_or_else(|| Fail::Invalid("the path is not UTF-8".into()))?.to_string();
        for entity in self.store.list(EntityKind::Project)? {
            if let Entity::Project(mut p) = entity
                && p.path == path_str
            {
                // Cloned again where a plain project already was: it is that repo now.
                if clone.is_some() && (p.repo != clone || p.clone_status.is_some()) {
                    p.clone_status = None;
                    p.repo = clone;
                    p.git = crate::git::info(&path).await;
                    p.logo = self.find_logo(&p.path, &p.settings.icon).await;
                    p.updated_at = now();
                    let id = p.id.0.clone();
                    self.put(vec![Entity::Project(p)])?;
                    return Ok(Reply::Created { id });
                }
                return Ok(Reply::Created { id: p.id.0 });
            }
        }
        let at = now();
        let name = name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| path_str.clone());
        let logo = self.find_logo(&path_str, &ProjectIcon::Auto).await;
        let project = Project {
            clone_status: None,
            id: ProjectId::from_suffix(&suffix()),
            name,
            path: path_str,
            repo: clone,
            git: crate::git::info(&path).await,
            settings: ProjectSettings::default(),
            pull: None,
            logo,
            created_at: at,
            updated_at: at,
        };
        let id = project.id.0.clone();
        self.put(vec![Entity::Project(project)])?;
        Ok(Reply::Created { id })
    }

    /// Where a roll code repo is cloned: an absolute `path` as given; otherwise under the clone
    /// directory, at `<owner>/<repo>` (an empty `path`) or the relative `path`.
    fn clone_target(&self, path: &str, repo: &RepoRef) -> Res<PathBuf> {
        let given = crate::config::expand_tilde(path.trim());
        if given.is_absolute() {
            return Ok(given);
        }
        let one_part = |s: &str| {
            let mut parts = Path::new(s).components();
            matches!((parts.next(), parts.next()), (Some(std::path::Component::Normal(_)), None))
        };
        if !one_part(&repo.owner) || !one_part(&repo.repo) {
            return Err(Fail::Invalid(format!("{}/{} isn't a repository name", repo.owner, repo.repo)));
        }
        if given.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
            return Err(Fail::Invalid("a relative path stays inside the clone directory".into()));
        }
        let root = self.clone_dir().ok_or_else(|| Fail::Invalid("no home directory to clone into: give an absolute path".into()))?;
        Ok(if path.trim().is_empty() { root.join(&repo.owner).join(&repo.repo) } else { root.join(given) })
    }

    async fn project_remove(&self, id: &ProjectId) -> Res<Reply> {
        let _guard = self.projects.lock().await;
        let project = self.project_record(id)?;
        if matches!(project.clone_status, Some(CloneStatus::Cloning { .. })) {
            return Err(Fail::Conflict("the project is still cloning".into()));
        }
        for entity in self.store.list(EntityKind::Thread)? {
            if let Entity::Thread(t) = entity
                && t.project == project.id
            {
                self.thread_delete(&t.id).await?;
            }
        }
        // Its worktrees' folder, where the settings put them now and where they went before.
        for dir in [self.worktree_dir(), self.config.worktrees()] {
            let _ = std::fs::remove_dir(dir.join(project.id.as_str()));
        }
        let mut tombstones = self.close_terminals(|t| t.project.as_ref() == Some(&project.id))?;
        tombstones.push(Entity::Removed(Removed { entity: EntityKind::Project, id: project.id.0, thread: None }));
        self.put(tombstones)?;
        Ok(Reply::Ok)
    }

    fn gate(&self, id: &str) -> Arc<AsyncMutex<()>> {
        self.inflight.lock().unwrap().entry(id.to_string()).or_default().clone()
    }

    fn ungate(&self, id: &str, gate: &Arc<AsyncMutex<()>>) {
        let mut inflight = self.inflight.lock().unwrap();
        // Only the last holder (the map plus this one) removes it.
        if Arc::strong_count(gate) <= 2 {
            inflight.remove(id);
        }
    }
}

#[async_trait]
impl crate::Daemon for Host {
    async fn info(&self) -> MachineInfo {
        self.info.borrow().clone()
    }

    async fn since(&self, after: u64, limit: usize) -> anyhow::Result<Vec<Stamped>> {
        self.store.since(after, limit)
    }

    fn subscribe(&self) -> broadcast::Receiver<Outbound> {
        self.out.subscribe()
    }

    async fn last_seq(&self) -> anyhow::Result<u64> {
        self.store.last_seq()
    }

    async fn run(&self, id: String, by: String, command: Command) -> Reply {
        self.run_granted(id, by, command, None).await
    }

    fn forwards(&self) -> Option<Arc<crate::tunnel::Forwards>> {
        Some(self.forwards.clone())
    }

    async fn tunnel_target(&self, target: TunnelTarget) -> Result<u16, String> {
        self.tunnel_port(target).await
    }

    /// A command runs at most once per (sender, id): its receipt is recorded as started before it
    /// runs and gets its reply after, so a retry gets the reply, and one after a crash mid-way
    /// gets `conflict` instead of a second run. A network failure that kept nothing forgets the
    /// receipt, so the same id can run again.
    async fn run_granted(&self, id: String, by: String, command: Command, grant: Option<CodeGrant>) -> Reply {
        self.run_framed(id, by, command, grant, None).await
    }

    async fn run_framed(&self, id: String, by: String, command: Command, grant: Option<CodeGrant>, ceiling: Option<RuntimeMode>) -> Reply {
        if command.is_query() {
            return self.execute(&by, command, grant, ceiling).await.unwrap_or_else(Fail::into_reply);
        }
        let key = format!("{by}\n{id}");
        let gate = self.gate(&key);
        let reply = {
            let _held = gate.lock().await;
            match self.store.begin_command(&by, &id, now()) {
                Ok(Receipt::Done(reply)) => *reply,
                Ok(Receipt::Interrupted) => {
                    let reply = Fail::Conflict(format!(
                        "command {id} was running when this machine's daemon stopped, so it may have partly run: look at the state, and send it again with a new id if it's still needed"
                    ))
                    .into_reply();
                    if let Err(e) = self.store.finish_command(&by, &id, &reply) {
                        tracing::warn!("storing the receipt of command {id}: {e:#}");
                    }
                    reply
                }
                Ok(Receipt::New) => match self.execute(&by, command, grant, ceiling).await {
                    Err(fail) if fail.is_transient() => {
                        if let Err(e) = self.store.forget_command(&by, &id) {
                            tracing::warn!("forgetting command {id}: {e:#}");
                        }
                        fail.into_reply()
                    }
                    done => {
                        let reply = done.unwrap_or_else(Fail::into_reply);
                        if let Err(e) = self.store.finish_command(&by, &id, &reply) {
                            tracing::warn!("storing the receipt of command {id}: {e:#}");
                        }
                        reply
                    }
                },
                Err(e) => Fail::Internal(e).into_reply(),
            }
        };
        self.ungate(&key, &gate);
        reply
    }
}

/// Whether `by`'s command is held to `auto_edit` (agent_proto `feature::AGENT_CEILING`): every
/// agent sender's (`agent:<name>`) is, unless the relay's `ceiling` for it is `full_access`, this
/// daemon runs agents as a user of their own (`isolated`), and the command is a bot turn's in its
/// own threads (`bot_turn`, which each command checks against the thread's). The relay sends that
/// ceiling only for a bot's trusted turn on its own sandbox with full access on
/// (`agents::policy::full_access`), checked again against this link's hello as the frame goes
/// out; a daemon whose agents run as itself never takes it. A person's command isn't held.
pub(crate) fn agent_capped(by: &str, ceiling: Option<RuntimeMode>, bot_turn: Option<&str>, isolated: bool) -> bool {
    by.starts_with("agent:") && !(ceiling == Some(RuntimeMode::FullAccess) && isolated && bot_turn.is_some())
}

/// The `guide` of a thread a roll bot (`agent:<handle>`) makes where the relay sent none: an empty
/// one, so it starts without the checkout's own config all the same.
fn by_bot(by: &str) -> Option<String> {
    by.starts_with("agent:").then(String::new)
}

pub(crate) fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for its length; gethostname NUL-terminates within it or
    // truncates, and we stop at the first NUL either way.
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    if ok && end > 0 { String::from_utf8_lossy(&buf[..end]).into_owned() } else { "localhost".into() }
}

/// A thread title from a prompt (T3's `deriveThreadTitleSeed`: whitespace collapsed, 50
/// characters then `...`).
pub(crate) fn title_from(text: &str, attachments: &[Attachment]) -> String {
    let text = if text.trim().is_empty() {
        match attachments {
            [file] if !file.mime.starts_with("image/") => file.name.as_str().into(),
            _ => "".into(),
        }
    } else {
        attachments::with_names(text, attachments)
    };
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if !collapsed.is_empty() {
        let chars: Vec<char> = collapsed.chars().collect();
        return if chars.len() <= 50 { collapsed } else { format!("{}...", chars[..50].iter().collect::<String>()) };
    }
    match attachments.len() {
        0 => "New thread".into(),
        1 if attachments[0].mime.starts_with("image/") => "Attached image".into(),
        1 => "Attached file".into(),
        _ if attachments.iter().all(|a| a.mime.starts_with("image/")) => "Attached images".into(),
        _ => "Attached files".into(),
    }
}

/// How long a streaming node may go without a durable upsert.
pub(crate) const FLUSH_EVERY: Duration = Duration::from_millis(500);
