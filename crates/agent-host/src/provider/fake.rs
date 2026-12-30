//! A scriptable fake [`Provider`] for tests: this crate's and the relay lane's end-to-end tests.
//!
//! [`Script::Echo`] answers every turn on its own (a message item streamed as deltas, usage, a
//! `TurnRef`, `TurnEnded(Completed)`); [`Script::Manual`] only records what it was sent and lets
//! the test emit events through the [`FakeSession`] handle; [`Script::Demo`] plays a whole turn
//! across processes (`ROLL_AGENT_FAKE=1 roll agent up`, for `pnpm test:agents`): streamed text, a
//! command that asks for approval, an edit to a file in the workspace, and a context report.
//! [`Script::Orchestrate`] is an orchestrator model (`ROLL_AGENT_FAKE=1 roll agent up` offers it
//! as `orchestrate`): on an orchestrator thread it plans, calls roll's real orchestrator MCP server
//! over HTTP the way Codex or Claude would (`orchestrator_capabilities`, then an async
//! `delegate_task` per part), ends its turn, and sums up once every part's result has woken it;
//! anywhere else (its subagents) it does the task itself. All answer `interrupt` with
//! `TurnEnded(Interrupted)` when a turn is running, like the real providers. A session started
//! with `fork` is a new conversation; the test reads what it was forked from (or the turn it
//! resumed at) in its `config`. Turn refs are numbered per conversation, across its sessions.
//!
//! A roll bot's turn ([`BOT_REPORT`] in its prompt, on Echo or Demo) answers through roll's
//! `report` tool. Words in what the person asked script it, so a bot can be seen working (tests
//! and the local preview only: these providers exist only under `ROLL_AGENT_FAKE=1`):
//! - [`LONG`] `<steps> <ms>` (`roll:long 12 500`; 12 and 500 when left out): a plan, then that
//!   many steps that far apart (reading, searching, editing, running the tests, a thought and a
//!   line of text streamed word by word),
//!   each `running` then done. Between steps it checks it's still the live turn, so a stop ends
//!   it there with what it did kept, and says each steer that came meanwhile (`Steered: …`).
//! - [`ASK`] (`roll:ask`): halfway (at once without [`LONG`]) it asks a question with two choices
//!   on its thread and waits for the answer; `Stop here` reports at once.
//! - [`LIMIT`] `<seconds>` (`roll:limit 30`; 60 when left out): after its steps the turn fails on
//!   the plan's limit (`PlanLimit`, resetting that far ahead), without a report.
//!
//! And what a bot does beyond its own work (docs/code/bots.md §4.4, §11, "Agents a bot starts"),
//! each through its MCP server as a real model would, its outcome a line of the report (a word's
//! text runs to the next `roll:` word):
//! - [`AGENTS`] `<n>` (`roll:agents 2`): starts n agents with `delegate_task` on its `agents`
//!   server and waits for each with `task_wait`.
//! - [`MESSAGE`] `<handle> <text>` (`roll:message docs what changed?`): `message_teammate`, mode
//!   `ask`; the answer comes in its next turn.
//! - [`MAKE_BOT`] `<handle> <role>` (`roll:make-bot docs Writes the docs`): `make_bot`.
//! - [`COLOUR`] `<colour>` (`roll:colour teal`): `change_bot` on itself, its avatar's colour.
//! - [`ROUTINE`] `<text>` (`roll:routine Look at the open changes`): `make_routine`, Mondays at
//!   9 (UTC), only when there are open changes.
//! - [`DELETE_BOT`] `<handle>` (`roll:delete-bot docwriter`): `delete_bot`, which asks the person.
//! - [`ACCESS`] `<handle> <owner/repo> <level>` (`roll:access docwriter acme/web write`):
//!   `set_bot_access` to that one repo at that level, which asks the person.
//! - [`MAKE_LEAD`] `<handle>` (`roll:make-lead docwriter`): `change_bot` with `can_lead`, which
//!   asks the person.
//! - [`JOURNEY`] `<workflow> <steps>` (`roll:journey ship_from_github [{"tool": …}]`): a playbook
//!   read from its `platform` server, then each step called there.

use super::{Item, McpServer, Provider, ProviderConfig, ProviderEvent, RollbackStyle, Session, SessionConfig, TurnEnd, TurnInput};
use agent_proto::{
    Approval, ApprovalAction, AuthStatus, Capabilities, ChangeKind, ContextUsage, Decision, FileChange, InteractionMode, ModelInfo, ModelOption, NodeBody,
    NodeStatus, OptionChoice, OptionRole, ProviderId, ProviderInfo, Question, QuestionOption, RequestBody, Response, RuntimeMode, Todo, TodoStatus, ToolCall,
    ToolKind, Usage,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    /// Every turn answers `echo: <input>` and completes.
    Echo,
    /// Turns run until the test emits `TurnEnded`.
    Manual,
    /// Each turn streams a short answer in steps, asks to run a command, and once it's accepted
    /// writes `ROLL_DEMO.md` (the prompt) in the session's directory, then completes; declined,
    /// it says so and completes.
    Demo,
    /// On an orchestrator thread with roll's MCP server, a goal turn says its plan, calls
    /// `orchestrator_capabilities`, delegates `Part 1 of 2: <goal>` and `Part 2 of 2: <goal>`
    /// (async, titled `Part 1`/`Part 2`, to its own provider unless
    /// [`FakeProvider::delegate_to`] names another; a goal with [`FAIL`] in it gives part 2
    /// [`FAIL`] too), reports refusals, and completes. A wake turn (`Delegated task …`) notes each
    /// result, and once every part it delegated has reported, ends with `All 2 parts done.` or
    /// `<k> of 2 failed.`. Any other session (a subagent, a plain thread) answers
    /// `Done: <task>` after a beat, or fails its turn when the task has [`FAIL`] in it.
    Orchestrate,
}

/// What a [`Script::Demo`] (or Echo) turn answers on its own when sent exactly this: the endpoint
/// variables its process gets (docs/code/agents.md, "Endpoints"), base URLs as they are and keys
/// only as a SHA-256, for the end-to-end test that a sealed key reaches the provider.
pub const ENV_PROBE: &str = "roll:endpoint-env";

/// What a [`Script::Demo`] (or Echo) turn answers on its own when sent exactly this: it sends one
/// Anthropic Messages request the way Claude Code does through an endpoint (`POST
/// $ANTHROPIC_BASE_URL/v1/messages` with `$ANTHROPIC_AUTH_TOKEN` as a bearer token and the headers
/// in `ANTHROPIC_CUSTOM_HEADERS`) and says what came back ([`gateway_probe`]), for the end-to-end
/// test of roll's model gateway.
pub const GATEWAY_PROBE: &str = "roll:gateway-probe";

/// In a roll bot's prompt (docs/code/bots.md §7.1): an Echo or Demo session with a `roll` MCP
/// server answers the turn through its `report` tool ([`FakeSession::bot_turn`]).
pub const BOT_REPORT: &str = "Call the `report` tool of the `roll` MCP server exactly once";

/// In what a person asked a bot ([`BOT_REPORT`]): `roll:long <steps> <ms>`, a long turn.
pub const LONG: &str = "roll:long";
/// In what a person asked a bot: a question with two choices, halfway through.
pub const ASK: &str = "roll:ask";
/// In what a person asked a bot: `roll:limit <seconds>`, the turn ends on its plan's limit.
pub const LIMIT: &str = "roll:limit";
/// In what a person asked a bot: `roll:agents <n>`, start that many agents and wait for them.
pub const AGENTS: &str = "roll:agents";
/// In what a person asked a bot: `roll:message <handle> <text>`, ask another bot.
pub const MESSAGE: &str = "roll:message";
/// In what a person asked a bot: `roll:make-bot <handle> <role>`, make a bot.
pub const MAKE_BOT: &str = "roll:make-bot";
/// In what a person asked a bot: `roll:colour <colour>`, change its own colour.
pub const COLOUR: &str = "roll:colour";
/// In what a person asked a bot: `roll:routine <text>`, make a weekly routine.
pub const ROUTINE: &str = "roll:routine";
/// In what a person asked a bot: `roll:take <owner/repo#N>`, a lead takes that issue as a goal.
pub const TAKE: &str = "roll:take";
/// In what a person asked a bot: `roll:delete-bot <handle>`, ask to delete a bot.
pub const DELETE_BOT: &str = "roll:delete-bot";
/// In what a person asked a bot: `roll:access <handle> <owner/repo> <level>`, ask to set a bot's access.
pub const ACCESS: &str = "roll:access";
/// In what a person asked a bot: `roll:make-lead <handle>`, ask for a bot to lead goals.
pub const MAKE_LEAD: &str = "roll:make-lead";
/// In what a person asked a bot: `roll:journey <workflow> <steps>`, a playbook followed
/// (docs/code/bots.md §7.8, "Playbooks"): its steps read from the `platform` server
/// (`roll_find_tools` with `{"workflow": …}`), then `<steps>`, a JSON array of `{"tool", "args",
/// "as"?}` called there in order. A string argument `$<as>.<field>` is that field of an earlier
/// step's answer. A tool the playbook doesn't name isn't called. One line for each.
pub const JOURNEY: &str = "roll:journey";
/// The choices [`ASK`] offers; the second reports at once.
pub const ASK_CHOICES: [&str; 2] = ["Keep going", "Stop here"];
/// The most steps and the longest pause a [`LONG`] turn takes.
const LONG_MAX: (u32, u64) = (500, 60_000);

/// [`GATEWAY_PROBE`]'s request from a process environment: `gateway: <status> <text>`, the
/// response's first text block (or, on an error, its body, cut to 300 bytes).
pub async fn gateway_probe(env: &[(String, String)]) -> String {
    let var = |k: &str| env.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let Some(base) = var("ANTHROPIC_BASE_URL") else { return "gateway: no ANTHROPIC_BASE_URL".into() };
    let http = match reqwest::Client::builder().timeout(Duration::from_secs(30)).build() {
        Ok(h) => h,
        Err(e) => return format!("gateway: {e}"),
    };
    let body = json!({ "model": "claude-haiku-4-5", "max_tokens": 16, "messages": [{ "role": "user", "content": "Say ok." }] });
    let mut req = http.post(format!("{base}/v1/messages")).header("anthropic-version", "2023-06-01").json(&body);
    if let Some(token) = var("ANTHROPIC_AUTH_TOKEN") {
        req = req.bearer_auth(token);
    }
    for line in var("ANTHROPIC_CUSTOM_HEADERS").unwrap_or_default().lines() {
        if let Some((k, v)) = line.split_once(':') {
            req = req.header(k.trim(), v.trim());
        }
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => return format!("gateway: unreachable: {e}"),
    };
    let status = resp.status().as_u16();
    let bytes = resp.bytes().await.unwrap_or_default();
    let text = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v["content"].as_array()?.iter().find_map(|b| b["text"].as_str().map(str::to_string)))
        .unwrap_or_else(|| String::from_utf8_lossy(&bytes[..bytes.len().min(300)]).into_owned());
    format!("gateway: {status} {text}")
}

/// [`ENV_PROBE`]'s answer for a process environment.
pub fn env_report(env: &[(String, String)]) -> String {
    use roll_crypto::sha2::Digest;
    let mut lines: Vec<String> = env
        .iter()
        .filter_map(|(k, v)| {
            if k.ends_with("_BASE_URL") {
                Some(format!("{k}={v}"))
            } else if k.ends_with("_KEY") || k.ends_with("_TOKEN") {
                Some(format!("{k}=sha256:{}", hex::encode(roll_crypto::sha2::Sha256::digest(v.as_bytes()))))
            } else {
                None
            }
        })
        .collect();
    lines.sort();
    if lines.is_empty() { "no endpoint variables".into() } else { lines.join("\n") }
}

/// A task with this in it makes a [`Script::Orchestrate`] subagent fail its turn.
pub const FAIL: &str = "[fail]";
/// What a failing [`Script::Orchestrate`] subagent's run ends with (its task's result).
pub const FAILED: &str = "the task asked to fail";
/// How many parts a [`Script::Orchestrate`] goal is split into.
const PARTS: usize = 2;
/// The heading of an orchestrator thread's instructions (`orchestrator/instructions.rs`): how a
/// session knows it leads, as a real model does.
const LEADS: &str = "## You are the orchestrator";
/// How a wake's results start (`orchestrator/tasks.rs`, `wake_text`).
const WAKE: &str = "Delegated task ";
/// How long a [`Script::Orchestrate`] subagent works, so its parent's async `delegate_task`
/// returns before the result and the result wakes it.
const WORK: Duration = Duration::from_millis(100);
/// The most of an MCP reply a [`Script::Orchestrate`] session reads.
const MCP_REPLY_MAX: usize = 1 << 20;

/// The file a [`Script::Demo`] turn writes.
pub const DEMO_FILE: &str = "ROLL_DEMO.md";
/// The context a [`Script::Demo`] conversation reports after its first turn; it grows per turn.
const DEMO_CONTEXT: u64 = 12_400;
/// Pause between a [`Script::Demo`] turn's steps, so its records have distinct times.
const DEMO_STEP: Duration = Duration::from_millis(40);

fn demo_command() -> String {
    format!("tee {DEMO_FILE}")
}

/// What the orchestrator asked a session to do, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    Send(String),
    Steer(String),
    Compact,
    Interrupt,
    Respond { request: String, response: Response },
    SetModes(RuntimeMode, InteractionMode),
    Rollback(u32),
    Close,
}

pub struct FakeProvider {
    id: ProviderId,
    capabilities: Capabilities,
    script: Script,
    sessions: Mutex<Vec<FakeSession>>,
    fail_start: Mutex<Option<String>>,
    rollback_style: Mutex<RollbackStyle>,
    /// Turns per native conversation, so a resumed one goes on numbering them.
    turns: Mutex<HashMap<String, Arc<AtomicU32>>>,
    /// What the orchestrator configured it with last (the machine's settings over the config).
    configured: Mutex<Option<ProviderConfig>>,
    changed: Arc<Notify>,
    /// While true, `info` doesn't answer (a slow probe).
    held: tokio::sync::watch::Sender<bool>,
    /// What `info` says about the login.
    auth: Mutex<AuthStatus>,
    /// `info` lists no models (an ACP agent, which says them only in a session).
    unlisted: std::sync::atomic::AtomicBool,
    /// `info` says it isn't installed (a known agent whose binary isn't on this machine).
    missing: std::sync::atomic::AtomicBool,
    /// The provider [`Script::Orchestrate`] sessions started from now on delegate to.
    delegate_to: Mutex<Option<String>>,
    /// Sessions started from now on take a mode change in the running turn
    /// ([`Session::modes_reach_running_turn`]), as Claude's do.
    live_modes: AtomicBool,
    /// How many [`Session::stop`]s fail from now on (the provider couldn't say its turn ended).
    failing_stops: Arc<AtomicU32>,
    /// What each native conversation of [`Script::Orchestrate`] delegated and heard back.
    orchestrations: Mutex<HashMap<String, Arc<Mutex<Orchestration>>>>,
}

/// One [`Script::Orchestrate`] conversation's tasks, kept across its sessions.
#[derive(Default)]
struct Orchestration {
    /// Task ids, in the order it delegated them.
    tasks: Vec<String>,
    /// Task id → the status its result came with.
    done: HashMap<String, String>,
}

impl Orchestration {
    /// The closing line, once every task it delegated has reported.
    fn summary(&self) -> Option<String> {
        if self.tasks.is_empty() || !self.tasks.iter().all(|t| self.done.contains_key(t)) {
            return None;
        }
        let failed = self.tasks.iter().filter(|t| self.done[*t] != "completed").count();
        let n = self.tasks.len();
        Some(if failed == 0 { format!("All {n} parts done.") } else { format!("{failed} of {n} failed.") })
    }
}

impl FakeProvider {
    /// An echoing provider with no optional capabilities.
    pub fn new(id: &str) -> Arc<FakeProvider> {
        FakeProvider::with(id, Capabilities::default(), Script::Echo)
    }

    pub fn with(id: &str, capabilities: Capabilities, script: Script) -> Arc<FakeProvider> {
        Arc::new(FakeProvider {
            id: ProviderId(id.into()),
            capabilities,
            script,
            sessions: Mutex::new(Vec::new()),
            fail_start: Mutex::new(None),
            rollback_style: Mutex::new(RollbackStyle::DropTurns),
            turns: Mutex::new(HashMap::new()),
            configured: Mutex::new(None),
            changed: Arc::new(Notify::new()),
            held: tokio::sync::watch::Sender::new(false),
            auth: Mutex::new(AuthStatus::Ready),
            unlisted: std::sync::atomic::AtomicBool::new(false),
            missing: std::sync::atomic::AtomicBool::new(false),
            delegate_to: Mutex::new(None),
            orchestrations: Mutex::new(HashMap::new()),
            live_modes: AtomicBool::new(false),
            failing_stops: Arc::new(AtomicU32::new(0)),
        })
    }

    /// The next `n` [`Session::stop`]s of its sessions fail.
    pub fn fail_stops(&self, n: u32) {
        self.failing_stops.store(n, Ordering::SeqCst);
    }

    /// Sessions started from now on take a mode change in the running turn, as Claude's do.
    pub fn modes_reach_running_turn(&self, on: bool) {
        self.live_modes.store(on, Ordering::SeqCst);
    }

    /// [`Script::Orchestrate`] sessions started from now on name this provider in
    /// `delegate_task` (they leave it out, inheriting their own, by default).
    pub fn delegate_to(&self, provider: &str) {
        *self.delegate_to.lock().unwrap() = Some(provider.into());
    }

    /// From now on `info` lists no models, as an ACP agent's probe can't.
    pub fn unlist_models(&self) {
        self.unlisted.store(true, Ordering::SeqCst);
    }

    /// From now on `info` says it isn't installed.
    pub fn set_missing(&self) {
        self.missing.store(true, Ordering::SeqCst);
    }

    /// What the next probe says about the login (logged out with `Missing`).
    pub fn set_auth(&self, auth: AuthStatus) {
        *self.auth.lock().unwrap() = auth;
    }

    /// `info` waits from now until [`FakeProvider::release_probes`], like a provider whose probe
    /// takes a while.
    pub fn hold_probes(&self) {
        self.held.send_replace(true);
    }

    pub fn release_probes(&self) {
        self.held.send_replace(false);
    }

    /// How it says it rolls back (`DropTurns` unless set).
    pub fn set_rollback_style(&self, style: RollbackStyle) {
        *self.rollback_style.lock().unwrap() = style;
    }

    /// Every session started so far, oldest first.
    pub fn sessions(&self) -> Vec<FakeSession> {
        self.sessions.lock().unwrap().clone()
    }

    /// The `n`th session (0-based), waiting up to 5 s for it to start.
    pub async fn session(&self, n: usize) -> FakeSession {
        wait(&self.changed, || self.sessions.lock().unwrap().get(n).cloned(), &format!("session {n} of {}", self.id.0)).await
    }

    /// What [`Provider::configure`] gave it last.
    pub fn configured(&self) -> Option<ProviderConfig> {
        self.configured.lock().unwrap().clone()
    }

    /// The next `start` fails with this message.
    pub fn fail_next_start(&self, message: &str) {
        *self.fail_start.lock().unwrap() = Some(message.into());
    }
}

async fn wait<T>(changed: &Notify, mut ready: impl FnMut() -> Option<T>, what: &str) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let notified = changed.notified();
        if let Some(v) = ready() {
            return v;
        }
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            panic!("timed out waiting for {what}");
        }
    }
}

#[async_trait]
impl Provider for FakeProvider {
    fn id(&self) -> ProviderId {
        self.id.clone()
    }

    /// As a stop: the next of [`FakeProvider::fail_stops`] fails it.
    async fn confirm_stopped(&self, _owed: &[String]) -> anyhow::Result<()> {
        if self.failing_stops.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            anyhow::bail!("the fake provider can't say its turn stopped");
        }
        Ok(())
    }

    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    fn rollback_style(&self) -> RollbackStyle {
        *self.rollback_style.lock().unwrap()
    }

    fn name(&self) -> String {
        format!("Fake {}", self.id.0)
    }

    fn configure(&self, cfg: ProviderConfig) {
        *self.configured.lock().unwrap() = Some(cfg);
    }

    async fn info(&self) -> ProviderInfo {
        let _ = self.held.subscribe().wait_for(|held| !*held).await;
        let unlisted = self.unlisted.load(Ordering::SeqCst);
        let mut info = ProviderInfo {
            id: self.id.clone(),
            name: format!("Fake {}", self.id.0),
            installed: !self.missing.load(Ordering::SeqCst),
            version: Some("0.0.0".into()),
            auth: *self.auth.lock().unwrap(),
            detail: None,
            models: vec![
                ModelInfo {
                    default: true,
                    options: vec![
                        ModelOption::reasoning(vec![OptionChoice::new("low", "Low"), OptionChoice::new("high", "High")], Some("low")),
                        ModelOption::Boolean { id: "fastMode".into(), label: "Fast Mode".into(), description: None, default: false, role: Some(OptionRole::Speed) },
                    ],
                    ..ModelInfo::new("fake-1", "Fake 1")
                },
                ModelInfo::new("fake-2", "Fake 2"),
            ],
            update_required: Vec::new(),
            capabilities: self.capabilities,
            checking: false,
            usage_limits: None,
        };
        if unlisted {
            info.models.clear();
        }
        info
    }

    async fn start(&self, cfg: SessionConfig) -> anyhow::Result<(Box<dyn Session>, mpsc::Receiver<ProviderEvent>)> {
        if let Some(message) = self.fail_start.lock().unwrap().take() {
            anyhow::bail!("{message}");
        }
        let (tx, rx) = mpsc::channel(4096);
        let mut sessions = self.sessions.lock().unwrap();
        let native = cfg.resume.clone().unwrap_or_else(|| format!("{}-native-{}", self.id.0, sessions.len()));
        let turns = self.turns.lock().unwrap().entry(native.clone()).or_default().clone();
        let orchestration = self.orchestrations.lock().unwrap().entry(native.clone()).or_default().clone();
        let session = FakeSession {
            index: sessions.len(),
            config: cfg,
            inner: Arc::new(Inner {
                script: self.script,
                native,
                tx,
                calls: Mutex::new(Vec::new()),
                running: AtomicBool::new(false),
                announced: AtomicBool::new(false),
                demo: Mutex::new(None),
                items: Mutex::new(0),
                turns,
                generation: AtomicU32::new(0),
                orchestration,
                delegate_to: self.delegate_to.lock().unwrap().clone(),
                changed: self.changed.clone(),
                live_modes: self.live_modes.load(Ordering::SeqCst),
                failing_stops: self.failing_stops.clone(),
            }),
        };
        sessions.push(session.clone());
        drop(sessions);
        self.changed.notify_waiters();
        Ok((Box::new(session), rx))
    }
}

/// A started fake session: what the orchestrator sent it, and a way to emit events.
#[derive(Clone)]
pub struct FakeSession {
    pub index: usize,
    pub config: SessionConfig,
    inner: Arc<Inner>,
}

struct Inner {
    script: Script,
    native: String,
    /// The prompt of the demo turn waiting for its approval.
    demo: Mutex<Option<String>>,
    tx: mpsc::Sender<ProviderEvent>,
    calls: Mutex<Vec<Call>>,
    running: AtomicBool,
    announced: AtomicBool,
    items: Mutex<u32>,
    turns: Arc<AtomicU32>,
    /// Bumped by every `send`: a [`Script::Orchestrate`] turn still going after an interrupt
    /// stops instead of running into the next turn.
    generation: AtomicU32,
    orchestration: Arc<Mutex<Orchestration>>,
    delegate_to: Option<String>,
    changed: Arc<Notify>,
    /// [`FakeProvider::modes_reach_running_turn`] when it started.
    live_modes: bool,
    /// [`FakeProvider::fail_stops`].
    failing_stops: Arc<AtomicU32>,
}

impl FakeSession {
    pub fn calls(&self) -> Vec<Call> {
        self.inner.calls.lock().unwrap().clone()
    }

    /// The native conversation id this session reports.
    pub fn native(&self) -> &str {
        &self.inner.native
    }

    /// Waits up to 5 s until the calls so far satisfy `pred`.
    pub async fn wait_calls(&self, pred: impl Fn(&[Call]) -> bool) -> Vec<Call> {
        wait(
            &self.inner.changed,
            || {
                let calls = self.calls();
                pred(&calls).then_some(calls)
            },
            "session calls",
        )
        .await
    }

    /// Sends an event as the provider would.
    pub fn emit(&self, event: ProviderEvent) {
        if matches!(event, ProviderEvent::TurnEnded(_)) {
            self.inner.running.store(false, Ordering::SeqCst);
        }
        // The orchestrator may have dropped the session already; that's fine for a fake.
        let _ = self.inner.tx.try_send(event);
    }

    /// A fresh provider item id (`item-1`, `item-2`, …).
    pub fn next_item(&self) -> String {
        let mut n = self.inner.items.lock().unwrap();
        *n += 1;
        format!("item-{n}")
    }

    fn record(&self, call: Call) {
        self.inner.calls.lock().unwrap().push(call);
        self.inner.changed.notify_waiters();
    }

    fn echo(&self, text: &str) {
        let id = self.next_item();
        let answer = format!("echo: {text}");
        let item = |text: &str, status| {
            ProviderEvent::Item(Item { id: id.clone(), parent: None, status, body: NodeBody::Message { text: text.into() } })
        };
        self.emit(item("", NodeStatus::Running));
        self.emit(ProviderEvent::TextDelta { item: id.clone(), text: "echo: ".into() });
        self.emit(ProviderEvent::TextDelta { item: id.clone(), text: text.into() });
        self.emit(item(&answer, NodeStatus::Completed));
        self.emit(ProviderEvent::Usage(Usage {
            input_tokens: text.len() as u64,
            output_tokens: answer.len() as u64,
            cached_tokens: 0,
            cost_usd: None,
        }));
        // Every echoed turn is named, so it can be forked at (`<native>:turn-<n>`).
        let turn = format!("{}:turn-{}", self.inner.native, self.inner.turns.fetch_add(1, Ordering::SeqCst) + 1);
        self.emit(ProviderEvent::TurnRef { id: turn });
        self.emit(ProviderEvent::TurnEnded(TurnEnd::Completed));
    }
}

impl FakeSession {
    /// A whole turn that answers `answer`.
    fn say(&self, answer: &str) {
        let id = self.next_item();
        self.emit(self.message(&id, "", NodeStatus::Running));
        self.emit(ProviderEvent::TextDelta { item: id.clone(), text: answer.into() });
        self.emit(self.message(&id, answer, NodeStatus::Completed));
        let turn = format!("{}:turn-{}", self.inner.native, self.inner.turns.fetch_add(1, Ordering::SeqCst) + 1);
        self.emit(ProviderEvent::TurnRef { id: turn });
        self.emit(ProviderEvent::TurnEnded(TurnEnd::Completed));
    }

    fn message(&self, id: &str, text: &str, status: NodeStatus) -> ProviderEvent {
        ProviderEvent::Item(Item { id: id.into(), parent: None, status, body: NodeBody::Message { text: text.into() } })
    }

    /// A [`Script::Demo`] turn up to its approval request.
    async fn demo_start(self, said: String) {
        let id = self.next_item();
        self.emit(self.message(&id, "", NodeStatus::Running));
        let words = ["Reading ", "the ", "project, ", "then ", "writing ", DEMO_FILE, "."];
        let mut text = String::new();
        for w in words {
            tokio::time::sleep(DEMO_STEP).await;
            text.push_str(w);
            self.emit(ProviderEvent::TextDelta { item: id.clone(), text: w.into() });
        }
        self.emit(self.message(&id, &text, NodeStatus::Completed));
        tokio::time::sleep(DEMO_STEP).await;
        let tool = self.next_item();
        let command = demo_command();
        self.emit(ProviderEvent::Item(Item {
            id: tool.clone(),
            parent: None,
            status: NodeStatus::Waiting,
            body: NodeBody::Tool(ToolCall { name: "Bash".into(), kind: ToolKind::Command, title: command.clone(), input: serde_json::json!({ "command": command }), output: None, exit_code: None, files: Vec::new() }),
        }));
        *self.inner.demo.lock().unwrap() = Some(said);
        self.emit(ProviderEvent::Request {
            id: format!("{tool}-approval"),
            item: Some(tool),
            body: RequestBody::Approval(Approval {
                action: ApprovalAction::Command,
                title: format!("Run `{command}`"),
                command: Some(command),
                cwd: Some(self.config.cwd.display().to_string()),
                files: Vec::new(),
                reason: Some("to write the file".into()),
                tool: None,
                input: serde_json::Value::Null,
                decisions: vec![Decision::Accept, Decision::Decline],
            }),
        });
    }

    /// The rest of a [`Script::Demo`] turn, once its request is answered.
    async fn demo_finish(self, request: String, accepted: bool) {
        let Some(said) = self.inner.demo.lock().unwrap().take() else { return };
        let tool = request.trim_end_matches("-approval").to_string();
        let command = demo_command();
        let tool_item = |status, output: Option<String>, exit_code| {
            ProviderEvent::Item(Item {
                id: tool.clone(),
                parent: None,
                status,
                body: NodeBody::Tool(ToolCall { name: "Bash".into(), kind: ToolKind::Command, title: command.clone(), input: serde_json::json!({ "command": command }), output, exit_code, files: Vec::new() }),
            })
        };
        let answer = if accepted {
            self.emit(tool_item(NodeStatus::Running, None, None));
            let path = self.config.cwd.join(DEMO_FILE);
            let wrote = std::fs::write(&path, format!("{said}\n"));
            tokio::time::sleep(DEMO_STEP).await;
            self.emit(ProviderEvent::OutputDelta { item: tool.clone(), text: format!("wrote {DEMO_FILE}\n") });
            match wrote {
                Ok(()) => {
                    self.emit(tool_item(NodeStatus::Completed, Some(format!("wrote {DEMO_FILE}\n")), Some(0)));
                    let edit = self.next_item();
                    let diff = format!("--- /dev/null\n+++ b/{DEMO_FILE}\n@@ -0,0 +1 @@\n+{said}\n");
                    self.emit(ProviderEvent::Item(Item {
                        id: edit,
                        parent: None,
                        status: NodeStatus::Completed,
                        body: NodeBody::Tool(ToolCall {
                            name: "Write".into(),
                            kind: ToolKind::Edit,
                            title: DEMO_FILE.into(),
                            input: serde_json::json!({ "file_path": DEMO_FILE }),
                            output: None,
                            exit_code: None,
                            files: vec![FileChange { path: DEMO_FILE.into(), change: ChangeKind::Add, diff: Some(diff) }],
                        }),
                    }));
                    format!("Wrote {DEMO_FILE}.")
                }
                Err(e) => {
                    self.emit(tool_item(NodeStatus::Failed, Some(e.to_string()), Some(1)));
                    format!("Couldn't write {DEMO_FILE}: {e}")
                }
            }
        } else {
            self.emit(tool_item(NodeStatus::Failed, None, None));
            "Declined: nothing was written.".to_string()
        };
        tokio::time::sleep(DEMO_STEP).await;
        let id = self.next_item();
        self.emit(self.message(&id, &answer, NodeStatus::Completed));
        self.emit(ProviderEvent::Usage(Usage { input_tokens: said.len() as u64, output_tokens: answer.len() as u64, cached_tokens: 0, cost_usd: None }));
        let used = DEMO_CONTEXT + 1_000 * self.inner.turns.fetch_add(1, Ordering::SeqCst) as u64;
        self.emit(ProviderEvent::Context(ContextUsage { used_tokens: used, max_tokens: Some(200_000), total_processed_tokens: None, ..Default::default() }));
        self.emit(ProviderEvent::TurnEnded(TurnEnd::Completed));
    }

    /// The turn `generation` is still the running one (not interrupted, no newer turn).
    fn live(&self, generation: u32) -> bool {
        self.inner.running.load(Ordering::SeqCst) && self.inner.generation.load(Ordering::SeqCst) == generation
    }

    /// Ends turn `generation` with `text` as its answer, unless it was interrupted meanwhile.
    fn conclude(&self, generation: u32, text: &str, end: TurnEnd) {
        if !self.live(generation) {
            return;
        }
        let id = self.next_item();
        self.emit(self.message(&id, "", NodeStatus::Running));
        self.emit(ProviderEvent::TextDelta { item: id.clone(), text: text.into() });
        self.emit(self.message(&id, text, NodeStatus::Completed));
        self.emit(ProviderEvent::TurnEnded(end));
    }

    /// A [`Script::Orchestrate`] turn.
    async fn orchestrate(self, said: String, generation: u32) {
        let leads = self.config.instructions.as_deref().is_some_and(|i| i.contains(LEADS));
        let server = self.config.mcp.iter().find(|s| s.name == "roll").cloned();
        if said.starts_with(WAKE) {
            return self.woken(&said, generation);
        }
        let (true, Some(server)) = (leads, server) else {
            // A subagent does the work itself.
            tokio::time::sleep(WORK).await;
            if said.contains(FAIL) {
                return self.conclude(generation, "Couldn't finish: the task asked me to fail.", TurnEnd::Failed(FAILED.into()));
            }
            return self.conclude(generation, &format!("Done: {said}"), TurnEnd::Completed);
        };
        tokio::time::sleep(DEMO_STEP).await;
        let id = self.next_item();
        let plan = format!("Plan: {PARTS} parts, each delegated to a subagent.");
        self.emit(self.message(&id, &plan, NodeStatus::Completed));
        let mcp = match Mcp::connect(&server).await {
            Ok(mcp) => mcp,
            Err(e) => return self.conclude(generation, &format!("roll's MCP server didn't answer: {e:#}"), TurnEnd::Failed(format!("{e:#}"))),
        };
        let caps = match self.tool(&mcp, "orchestrator_capabilities", json!({})).await {
            Ok((caps, false)) => caps,
            Ok((v, true)) => return self.conclude(generation, &format!("No capabilities: {v}"), TurnEnd::Completed),
            Err(e) => return self.conclude(generation, &format!("No capabilities: {e:#}"), TurnEnd::Completed),
        };
        if caps["can_delegate"] != true {
            return self.conclude(generation, "I can't delegate from here, so nothing was started.", TurnEnd::Completed);
        }
        let failing = said.contains(FAIL);
        let goal = said.replace(FAIL, "");
        let goal = goal.trim();
        let mut lines = Vec::new();
        for n in 1..=PARTS {
            if !self.live(generation) {
                return;
            }
            let fail = if failing && n == PARTS { format!(" {FAIL}") } else { String::new() };
            let mut args = json!({ "task": format!("Part {n} of {PARTS}: {goal}{fail}"), "title": format!("Part {n}") });
            if let Some(provider) = &self.inner.delegate_to {
                args["provider"] = json!(provider);
            }
            match self.tool(&mcp, "delegate_task", args).await {
                Ok((v, false)) => {
                    let task = v["task_id"].as_str().unwrap_or_default().to_string();
                    let status = v["status"].as_str().unwrap_or_default();
                    let mut o = self.inner.orchestration.lock().unwrap();
                    o.tasks.push(task.clone());
                    // Finished already: the result came back here rather than as a wake.
                    if v["result"].is_string() && !matches!(status, "queued" | "running" | "waiting") {
                        o.done.insert(task.clone(), status.to_string());
                    }
                    lines.push(format!("Part {n} is task {task} [{status}]."));
                }
                Ok((v, true)) => lines.push(format!("Part {n} wasn't delegated: {}: {}", v["error"]["code"].as_str().unwrap_or("?"), v["error"]["message"].as_str().unwrap_or(""))),
                Err(e) => lines.push(format!("Part {n} wasn't delegated: {e:#}")),
            }
        }
        let o = self.inner.orchestration.lock().unwrap();
        let next = match o.summary() {
            Some(summary) => summary,
            None if o.tasks.is_empty() => "No part could be delegated.".into(),
            None => "Their results will wake me.".into(),
        };
        drop(o);
        lines.push(next);
        self.conclude(generation, &lines.join("\n"), TurnEnd::Completed);
    }

    /// A roll bot's turn ([`BOT_REPORT`] in its prompt): answers `echo: <what was asked>` through
    /// roll code's `report` tool, as the prompt says, then ends the turn. [`LONG`], [`ASK`] and
    /// [`LIMIT`] in what was asked script it (the module's doc).
    async fn bot_turn(self, said: String, generation: u32) {
        let quoted = |key: &str| said.split(&format!("{key} \"")).nth(1).and_then(|r| r.split('"').next()).unwrap_or_default().to_string();
        let asked = said.split("(they may summon you)\n\n").nth(1).or_else(|| said.split("```").nth(1)).unwrap_or_default();
        let asked = asked.split("\n\n## ").next().unwrap_or_default().trim().to_string();
        let server = self.config.mcp.iter().find(|s| s.name == "roll").cloned().expect("checked in send");
        let script = BotScript::of(&asked);
        tokio::time::sleep(DEMO_STEP).await;
        // A teammate's message or reply is fenced data: echoed, never acted on (`asked` stays empty).
        let fenced: Vec<String> = said
            .split("<untrusted from=\"")
            .skip(1)
            .filter_map(|r| {
                let (from, rest) = r.split_once("\" kind=\"")?;
                let (kind, rest) = rest.split_once("\">\n")?;
                let body = rest.split("\n</untrusted>").next()?;
                matches!(kind, "bot_message" | "teammate_reply").then(|| format!("{from} said: {body}"))
            })
            .collect();
        let mut summary = if asked.is_empty() && !fenced.is_empty() { format!("echo: {}", fenced.join(" / ")) } else { format!("echo: {asked}") };
        if script.scripted() {
            match self.scripted(&script, generation).await {
                Some(Worked::Done(n)) => summary = format!("Did {n} steps for: {asked}"),
                Some(Worked::Stopped(n)) => summary = format!("Stopped here, as asked, after {n} steps, for: {asked}"),
                Some(Worked::Limited) | None => return,
            }
        }
        let mcp = match Mcp::connect(&server).await {
            Ok(mcp) => mcp,
            Err(e) => return self.conclude(generation, &format!("roll's MCP server didn't answer: {e:#}"), TurnEnd::Failed(format!("{e:#}"))),
        };
        let (owner, me) = (quoted("owner"), quoted("bot"));
        let done = self.act(&mcp, &asked, &owner, &me, generation).await;
        if !self.live(generation) {
            return;
        }
        if !done.is_empty() {
            summary = format!("{summary}\n\n{}", done.join("\n"));
        }
        let args = json!({ "owner": owner, "bot": me, "session": quoted("session"), "status": "done", "summary": summary, "changed": null, "left": [] });
        let text = match self.tool(&mcp, "report", args).await {
            Ok((_, false)) => "Reported.".to_string(),
            Ok((v, true)) => format!("The report was refused: {v}"),
            Err(e) => format!("The report failed: {e:#}"),
        };
        self.conclude(generation, &text, TurnEnd::Completed);
    }

    /// What a bot's words ask it to do beyond its own work ([`AGENTS`], [`MESSAGE`], [`MAKE_BOT`],
    /// [`COLOUR`], [`ROUTINE`], [`TAKE`], [`DELETE_BOT`], [`ACCESS`], [`MAKE_LEAD`], [`JOURNEY`]),
    /// through its MCP servers: one line for each.
    async fn act(&self, roll: &Mcp, asked: &str, owner: &str, me: &str, generation: u32) -> Vec<String> {
        let text = |key: &str| -> Option<String> {
            let rest = asked.split(key).nth(1)?;
            Some(rest.split(" roll:").next().unwrap_or_default().trim().to_string())
        };
        let outcome = |what: &str, r: anyhow::Result<(Value, bool)>| match r {
            Ok((v, false)) if v["approval"].is_object() => format!("{what}: asked you first ({})", v["approval"]["id"].as_str().unwrap_or("?")),
            Ok((v, false)) => format!("{what}: done ({})", v["id"].as_str().or(v["handle"].as_str()).or(v["state"].as_str()).unwrap_or("ok")),
            Ok((v, true)) => format!("{what}: refused ({})", v["code"].as_str().or(v["error"]["code"].as_str()).unwrap_or("?")),
            Err(e) => format!("{what}: failed ({e:#})"),
        };
        let mut lines = Vec::new();
        if let Some(n) = text(AGENTS).and_then(|t| t.split_whitespace().next().and_then(|n| n.parse::<u32>().ok())) {
            lines.extend(self.agents(n.min(8), asked, generation).await);
        }
        if let Some(t) = text(MESSAGE).filter(|t| !t.is_empty()) {
            let (to, message) = t.split_once(' ').unwrap_or((t.as_str(), "what are you working on?"));
            let r = self.tool(roll, "message_teammate", json!({ "owner": owner, "bot": me, "to": to.trim_start_matches('@'), "mode": "ask", "message": message })).await;
            lines.push(outcome(&format!("Asked @{}", to.trim_start_matches('@')), r));
        }
        if let Some(t) = text(MAKE_BOT).filter(|t| !t.is_empty()) {
            let (handle, role) = t.split_once(' ').unwrap_or((t.as_str(), "Helps out"));
            let r = self.tool(roll, "make_bot", json!({ "owner": owner, "handle": handle, "role": role })).await;
            lines.push(outcome(&format!("Made @{handle}"), r));
        }
        if let Some(c) = text(COLOUR).and_then(|t| t.split_whitespace().next().map(str::to_string)) {
            let r = self.tool(roll, "change_bot", json!({ "owner": owner, "bot": me, "avatar": { "kind": "generated", "seed": me, "color": c } })).await;
            lines.push(outcome(&format!("Turned {c}"), r));
        }
        if let Some(t) = text(ROUTINE).filter(|t| !t.is_empty()) {
            let r = self.tool(roll, "make_routine", json!({ "owner": owner, "bot": me, "message": t, "cron": "0 9 * * 1", "timezone": "UTC", "only_if": "open_changes" })).await;
            lines.push(outcome("Made a routine", r));
        }
        if let Some(w) = text(TAKE).and_then(|t| t.split_whitespace().next().map(str::to_string)) {
            let r = self.tool(roll, "delegate_work", json!({ "work": w, "bot": me })).await;
            lines.push(outcome(&format!("Took {w} as a goal"), r));
        }
        if let Some(h) = text(DELETE_BOT).and_then(|t| t.split_whitespace().next().map(|h| h.trim_start_matches('@').to_string())) {
            let r = self.tool(roll, "delete_bot", json!({ "owner": owner, "bot": h })).await;
            lines.push(outcome(&format!("Deleting @{h}"), r));
        }
        if let Some(t) = text(ACCESS) {
            let w: Vec<&str> = t.split_whitespace().collect();
            if let [h, repo, level, ..] = w[..] {
                let h = h.trim_start_matches('@');
                let r = self.tool(roll, "set_bot_access", json!({ "owner": owner, "bot": h, "access": [{ "repo": repo, "level": level }] })).await;
                lines.push(outcome(&format!("{level} on {repo} for @{h}"), r));
            }
        }
        if let Some(h) = text(MAKE_LEAD).and_then(|t| t.split_whitespace().next().map(|h| h.trim_start_matches('@').to_string())) {
            let r = self.tool(roll, "change_bot", json!({ "owner": owner, "bot": h, "can_lead": true })).await;
            lines.push(outcome(&format!("@{h} to lead"), r));
        }
        if let Some(t) = text(JOURNEY).filter(|t| !t.is_empty()) {
            lines.extend(self.journey(&t).await);
        }
        lines
    }

    /// [`JOURNEY`]: a playbook read from the `platform` server, then the steps called there.
    async fn journey(&self, t: &str) -> Vec<String> {
        let (name, steps) = t.split_once(' ').unwrap_or((t, "[]"));
        let Ok(Value::Array(steps)) = serde_json::from_str::<Value>(steps) else {
            return vec![format!("Journey {name}: its steps aren't a JSON array")];
        };
        let Some(server) = self.config.mcp.iter().find(|s| s.name == "platform").cloned() else {
            return vec![format!("Journey {name}: this turn has no platform server")];
        };
        let mcp = match Mcp::connect(&server).await {
            Ok(mcp) => mcp,
            Err(e) => return vec![format!("Journey {name}: the platform server didn't answer: {e:#}")],
        };
        let playbook = match self.tool(&mcp, "roll_find_tools", json!({ "workflow": name })).await {
            Ok((v, false)) => v["text"].as_str().unwrap_or_default().to_string(),
            Ok((v, true)) => return vec![format!("Journey {name}: no playbook ({v})")],
            Err(e) => return vec![format!("Journey {name}: no playbook ({e:#})")],
        };
        let mut lines = vec![format!("Journey {name}: read its playbook")];
        let mut kept = serde_json::Map::new();
        for step in steps {
            let tool = step["tool"].as_str().unwrap_or_default();
            if !playbook.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|w| w == tool) {
                lines.push(format!("{tool}: not in the playbook, not called"));
                continue;
            }
            let args = fill(&step["args"], &kept);
            let line = match self.tool(&mcp, tool, args).await {
                Ok((v, false)) if v["approval"].is_object() || v["status"] == "approval_pending" => format!("{tool}: waiting on you ({})", v["approval"]["id"].as_str().or(v["approval"].as_str()).unwrap_or("?")),
                Ok((v, false)) => {
                    let id = v["id"].as_str().map(str::to_string);
                    if let Some(k) = step["as"].as_str() {
                        kept.insert(k.into(), v);
                    }
                    format!("{tool}: done ({})", id.as_deref().unwrap_or("ok"))
                }
                Ok((v, true)) => format!("{tool}: refused ({})", v["code"].as_str().or(v["error"].as_str()).unwrap_or("?")),
                Err(e) => format!("{tool}: failed ({e:#})"),
            };
            lines.push(line);
        }
        lines
    }

    /// [`AGENTS`]: `n` agents on the `agents` server, each waited for: what each came back with.
    async fn agents(&self, n: u32, asked: &str, generation: u32) -> Vec<String> {
        let Some(server) = self.config.mcp.iter().find(|s| s.name == "agents").cloned() else {
            return vec!["No agents: my owner lets my turns start none.".into()];
        };
        let mcp = match Mcp::connect(&server).await {
            Ok(mcp) => mcp,
            Err(e) => return vec![format!("No agents: the agents server didn't answer: {e:#}")],
        };
        let goal = asked.split(" roll:").next().unwrap_or(asked).trim();
        let mut tasks = Vec::new();
        let mut lines = Vec::new();
        for k in 1..=n {
            let args = json!({ "task": format!("Part {k} of {n}: {goal}"), "title": format!("Part {k}") });
            match self.tool(&mcp, "delegate_task", args).await {
                Ok((v, false)) => tasks.push((k, v["task_id"].as_str().unwrap_or_default().to_string())),
                Ok((v, true)) => lines.push(format!("Part {k} wasn't started: {}", v["error"]["code"].as_str().unwrap_or("?"))),
                Err(e) => lines.push(format!("Part {k} wasn't started: {e:#}")),
            }
        }
        for (k, task) in tasks {
            if !self.live(generation) {
                break;
            }
            match self.tool(&mcp, "task_wait", json!({ "task_id": task, "timeout_ms": 120_000 })).await {
                Ok((v, false)) => lines.push(format!("Part {k} {}: {}", v["status"].as_str().unwrap_or("?"), v["result"].as_str().unwrap_or("").lines().next().unwrap_or(""))),
                Ok((v, _)) => lines.push(format!("Part {k}: {}", v["error"]["code"].as_str().unwrap_or("?"))),
                Err(e) => lines.push(format!("Part {k}: {e:#}")),
            }
        }
        lines
    }

    /// A scripted bot turn's work, up to its report: `None` once it's no longer the live turn
    /// (stopped: what it did stays), [`Worked::Limited`] when it ended on the plan's limit.
    async fn scripted(&self, script: &BotScript, generation: u32) -> Option<Worked> {
        // Steers before this turn are an earlier turn's.
        let mut steered = self.calls().iter().filter(|c| matches!(c, Call::Steer(_))).count();
        let plan = self.next_item();
        let todos = ["Read the code", "Find the callers", "Make the change", "Run the tests"];
        let emit_plan = |done: usize| {
            let items = todos
                .iter()
                .enumerate()
                .map(|(i, t)| Todo {
                    text: (*t).into(),
                    status: match i.cmp(&done) {
                        std::cmp::Ordering::Less => TodoStatus::Completed,
                        std::cmp::Ordering::Equal => TodoStatus::InProgress,
                        std::cmp::Ordering::Greater => TodoStatus::Pending,
                    },
                })
                .collect();
            ProviderEvent::Item(Item { id: plan.clone(), parent: None, status: NodeStatus::Running, body: NodeBody::Todos { items } })
        };
        if script.steps > 0 {
            self.emit(emit_plan(0));
        }
        let ask_at = script.ask.then_some(script.steps / 2);
        for n in 0..=script.steps {
            if !self.live(generation) {
                return None;
            }
            for c in self.calls().iter().filter(|c| matches!(c, Call::Steer(_))).skip(steered) {
                let Call::Steer(text) = c else { continue };
                steered += 1;
                let line = text.rsplit_once("</roll-context>\n\n").map_or(text.as_str(), |(_, t)| t).trim();
                let id = self.next_item();
                self.emit(self.message(&id, &format!("Steered: {}", line.lines().next().unwrap_or_default()), NodeStatus::Completed));
            }
            if ask_at == Some(n) {
                match self.ask(generation).await? {
                    true => {}
                    false => return Some(Worked::Stopped(n)),
                }
            }
            if n == script.steps {
                break;
            }
            self.emit(emit_plan(n as usize * todos.len() / script.steps as usize));
            self.step(n, script.every, generation).await;
        }
        if !self.live(generation) {
            return None;
        }
        if script.steps > 0 {
            self.emit(emit_plan(todos.len()));
        }
        if let Some(after) = script.limit {
            let resets_at = now_ms() + after.as_millis() as u64;
            self.emit(ProviderEvent::PlanLimit { resets_at: Some(resets_at) });
            self.emit(ProviderEvent::TurnEnded(TurnEnd::Failed("You've hit your usage limit.".into())));
            return Some(Worked::Limited);
        }
        Some(Worked::Done(script.steps))
    }

    /// Step `n` of a [`LONG`] turn: a tool call running for `every` then done, or a line of text.
    async fn step(&self, n: u32, every: Duration, generation: u32) {
        let file = ["src/lib.rs", "src/parse.rs", "src/main.rs", "README.md"][n as usize / 5 % 4];
        let tool = |name: &str, kind, title: String, input: Value| ToolCall { name: name.into(), kind, title, input, output: None, exit_code: None, files: Vec::new() };
        let (call, done) = match n % 5 {
            0 => (tool("Read", ToolKind::Read, format!("Read {file}"), json!({ "file_path": file })), None),
            1 => (tool("Grep", ToolKind::Search, "Search \"parse(\"".into(), json!({ "pattern": "parse(" })), Some("3 matches".to_string())),
            2 => {
                let mut t = tool("Edit", ToolKind::Edit, file.into(), json!({ "file_path": file }));
                let diff = format!("--- a/{file}\n+++ b/{file}\n@@ -1,2 +1,3 @@\n-let x = 1;\n+let x = 2;\n+let y = x + 1;\n");
                t.files = vec![FileChange { path: file.into(), change: ChangeKind::Modify, diff: Some(diff) }];
                (t, None)
            }
            3 => (tool("Bash", ToolKind::Command, "cargo test".into(), json!({ "command": "cargo test" })), Some("test result: ok. 12 passed; 0 failed".to_string())),
            // A thought, then a line of text streamed word by word as a model writes it.
            _ => {
                let think = self.next_item();
                let thought = format!("**Checking step {}**\n\nWhether that part reads right.", n + 1);
                self.emit(ProviderEvent::Item(Item { id: think, parent: None, status: NodeStatus::Completed, body: NodeBody::Reasoning { text: thought } }));
                let id = self.next_item();
                let text = format!("Step {}: that part reads right; on to the next.", n + 1);
                self.emit(self.message(&id, "", NodeStatus::Running));
                let words: Vec<&str> = text.split_inclusive(' ').collect();
                for w in &words {
                    self.emit(ProviderEvent::TextDelta { item: id.clone(), text: (*w).into() });
                    tokio::time::sleep(every / words.len() as u32).await;
                }
                self.emit(self.message(&id, &text, NodeStatus::Completed));
                return;
            }
        };
        let id = self.next_item();
        let item = |status, call: ToolCall| ProviderEvent::Item(Item { id: id.clone(), parent: None, status, body: NodeBody::Tool(call) });
        self.emit(item(NodeStatus::Running, call.clone()));
        tokio::time::sleep(every).await;
        if !self.live(generation) {
            return;
        }
        let exit_code = (call.kind == ToolKind::Command).then_some(0);
        self.emit(item(NodeStatus::Completed, ToolCall { output: done, exit_code, ..call }));
    }

    /// [`ASK`]'s question on the thread: whether to keep going, once answered; `None` once it's
    /// no longer the live turn.
    async fn ask(&self, generation: u32) -> Option<bool> {
        let id = format!("{}-ask", self.next_item());
        let options = ASK_CHOICES.iter().map(|l| QuestionOption { label: (*l).into(), description: None }).collect();
        let question = Question { id: "next".into(), header: "Next".into(), question: "Keep going with the rest?".into(), options, multi: false };
        self.emit(ProviderEvent::Request { id: id.clone(), item: None, body: RequestBody::Questions { questions: vec![question] } });
        loop {
            let notified = self.inner.changed.notified();
            let answer = self.calls().into_iter().find_map(|c| match c {
                Call::Respond { request, response: Response::Answers { answers } } if request == id => Some(answers.get("next").cloned().unwrap_or_default()),
                Call::Respond { request, .. } if request == id => Some(String::new()),
                _ => None,
            });
            if let Some(a) = answer {
                let line = self.next_item();
                self.emit(self.message(&line, &format!("Answered: {}", if a.is_empty() { "(nothing)" } else { a.as_str() }), NodeStatus::Completed));
                return Some(a != ASK_CHOICES[1]);
            }
            if !self.live(generation) {
                return None;
            }
            let _ = tokio::time::timeout(Duration::from_millis(250), notified).await;
        }
    }

    /// A [`Script::Orchestrate`] wake: notes each result it carries.
    fn woken(&self, said: &str, generation: u32) {
        let mut lines = Vec::new();
        let mut o = self.inner.orchestration.lock().unwrap();
        for (task, title, status) in said.lines().filter_map(wake_result) {
            o.done.insert(task.into(), status.into());
            lines.push(format!("{title} {status}."));
        }
        lines.extend(o.summary());
        drop(o);
        self.conclude(generation, &lines.join("\n"), TurnEnd::Completed);
    }

    /// Calls an MCP tool as an item of the turn: running, then completed (failed when refused).
    async fn tool(&self, mcp: &Mcp, name: &str, arguments: Value) -> anyhow::Result<(Value, bool)> {
        let id = self.next_item();
        let item = |status, output: Option<String>| {
            let body = NodeBody::Tool(ToolCall {
                name: format!("mcp__roll__{name}"),
                kind: ToolKind::Mcp,
                title: name.into(),
                input: arguments.clone(),
                output,
                exit_code: None,
                files: Vec::new(),
            });
            ProviderEvent::Item(Item { id: id.clone(), parent: None, status, body })
        };
        self.emit(item(NodeStatus::Running, None));
        let called = mcp.call(name, arguments.clone()).await;
        match &called {
            Ok((v, refused)) => self.emit(item(if *refused { NodeStatus::Failed } else { NodeStatus::Completed }, Some(v.to_string()))),
            Err(e) => self.emit(item(NodeStatus::Failed, Some(format!("{e:#}")))),
        }
        called
    }
}

/// A [`JOURNEY`] step's arguments with each `$<as>.<field>` string replaced by that field of the
/// answer kept as `<as>` (left as it is when there's none).
fn fill(args: &Value, kept: &serde_json::Map<String, Value>) -> Value {
    match args {
        Value::String(s) => s
            .strip_prefix('$')
            .and_then(|r| r.split_once('.'))
            .and_then(|(k, path)| path.split('.').try_fold(kept.get(k)?, |v, f| v.get(f)))
            .cloned()
            .unwrap_or_else(|| args.clone()),
        Value::Array(a) => Value::Array(a.iter().map(|v| fill(v, kept)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), fill(v, kept))).collect()),
        other => other.clone(),
    }
}

/// One result line of a wake: `Delegated task <id> (<title>) [<status>]…` → (id, title, status).
fn wake_result(line: &str) -> Option<(&str, &str, &str)> {
    let (task, rest) = line.strip_prefix(WAKE)?.split_once(' ')?;
    let close = rest.rfind(") [")?;
    let title = rest.get(..close)?.strip_prefix('(')?;
    let status = rest.get(close + 3..)?.split(']').next()?;
    Some((task, title, status))
}

/// What a bot's words ask a scripted turn to do ([`LONG`], [`ASK`], [`LIMIT`]).
#[derive(Debug, PartialEq)]
struct BotScript {
    steps: u32,
    every: Duration,
    ask: bool,
    limit: Option<Duration>,
}

impl BotScript {
    fn of(asked: &str) -> BotScript {
        let words: Vec<&str> = asked.split_whitespace().collect();
        let after = |key: &str| words.iter().position(|w| *w == key).map(|i| words[i + 1..].iter().map_while(|w| w.parse::<u64>().ok()).collect::<Vec<u64>>());
        let long = after(LONG);
        let steps = long.as_ref().map_or(0, |n| n.first().copied().unwrap_or(12).min(LONG_MAX.0 as u64) as u32);
        let every = Duration::from_millis(long.as_ref().and_then(|n| n.get(1).copied()).unwrap_or(500).min(LONG_MAX.1));
        let limit = after(LIMIT).map(|n| Duration::from_secs(n.first().copied().unwrap_or(60)));
        BotScript { steps, every, ask: words.contains(&ASK), limit }
    }

    fn scripted(&self) -> bool {
        self.steps > 0 || self.ask || self.limit.is_some()
    }
}

/// How a scripted bot turn's work went.
enum Worked {
    /// Every step done.
    Done(u32),
    /// The person answered [`ASK`] with "Stop here" after this many steps.
    Stopped(u32),
    /// It ended on the plan's limit (no report).
    Limited,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The little Streamable HTTP MCP client an agent has: JSON replies, read up to
/// [`MCP_REPLY_MAX`].
struct Mcp {
    http: reqwest::Client,
    server: McpServer,
    ids: AtomicU64,
    /// The server's `Mcp-Session-Id` from `initialize`, sent on every request after it.
    session: Mutex<Option<String>>,
}

impl Mcp {
    async fn connect(server: &McpServer) -> anyhow::Result<Mcp> {
        let http = reqwest::Client::builder().timeout(Duration::from_secs(60)).build()?;
        let mcp = Mcp { http, server: server.clone(), ids: AtomicU64::new(0), session: Mutex::new(None) };
        let init = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "roll-fake", "version": "0" } });
        mcp.rpc("initialize", init).await?;
        mcp.post(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await?;
        Ok(mcp)
    }

    async fn post(&self, body: Value) -> anyhow::Result<Vec<u8>> {
        let mut request = self.http.post(&self.server.url).header("Accept", "application/json, text/event-stream").json(&body);
        for (k, v) in &self.server.headers {
            request = request.header(k, v);
        }
        let session = self.session.lock().unwrap().clone();
        if let Some(id) = session {
            request = request.header("Mcp-Session-Id", id);
        }
        let mut response = request.send().await?;
        anyhow::ensure!(response.status().is_success(), "HTTP {}", response.status());
        if let Some(id) = response.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            *self.session.lock().unwrap() = Some(id.to_string());
        }
        let mut read = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            anyhow::ensure!(read.len() + chunk.len() <= MCP_REPLY_MAX, "a reply over {MCP_REPLY_MAX} bytes");
            read.extend_from_slice(&chunk);
        }
        Ok(read)
    }

    async fn rpc(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.ids.fetch_add(1, Ordering::SeqCst);
        let read = self.post(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await?;
        let mut reply: Value = serde_json::from_slice(&read)?;
        if let Some(e) = reply.get("error") {
            anyhow::bail!("{method}: {e}");
        }
        Ok(reply["result"].take())
    }

    /// `tools/call`: the structured result, and whether the tool refused.
    async fn call(&self, tool: &str, arguments: Value) -> anyhow::Result<(Value, bool)> {
        let mut result = self.rpc("tools/call", json!({ "name": tool, "arguments": arguments })).await?;
        Ok((result["structuredContent"].take(), result["isError"].as_bool().unwrap_or(false)))
    }
}

#[async_trait]
impl Session for FakeSession {
    async fn send(&self, input: TurnInput) -> anyhow::Result<()> {
        self.record(Call::Send(input.text.clone()));
        if !self.inner.announced.swap(true, Ordering::SeqCst) {
            self.emit(ProviderEvent::NativeThread { id: self.inner.native.clone() });
        }
        self.inner.running.store(true, Ordering::SeqCst);
        let generation = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        // What the user said, not the context roll handed over in front of it.
        let said = input.text.rsplit_once("</roll-context>\n\n").map_or(input.text.as_str(), |(_, said)| said);
        match self.inner.script {
            Script::Echo | Script::Demo if said.trim() == ENV_PROBE => self.say(&env_report(&self.config.env)),
            Script::Echo | Script::Demo if said.trim() == GATEWAY_PROBE => {
                let me = self.clone();
                tokio::spawn(async move { me.say(&gateway_probe(&me.config.env).await) });
            }
            Script::Echo | Script::Demo if said.contains(BOT_REPORT) && self.config.mcp.iter().any(|s| s.name == "roll") => {
                tokio::spawn(self.clone().bot_turn(said.to_string(), generation));
            }
            Script::Echo => self.echo(said),
            Script::Demo => {
                tokio::spawn(self.clone().demo_start(said.to_string()));
            }
            Script::Orchestrate => {
                tokio::spawn(self.clone().orchestrate(said.to_string(), generation));
            }
            Script::Manual => {}
        }
        Ok(())
    }

    async fn steer(&self, input: TurnInput) -> anyhow::Result<()> {
        self.record(Call::Steer(input.text));
        Ok(())
    }

    /// Echo and Demo compact at once: a running then completed compaction that halves the
    /// context. Manual only records it.
    async fn compact(&self) -> anyhow::Result<()> {
        self.record(Call::Compact);
        self.inner.running.store(true, Ordering::SeqCst);
        if self.inner.script != Script::Manual {
            let id = self.next_item();
            let item = |status, after| {
                let body = NodeBody::Compaction { before_tokens: Some(DEMO_CONTEXT), after_tokens: after, error: None };
                ProviderEvent::Item(Item { id: id.clone(), parent: None, status, body })
            };
            self.emit(item(NodeStatus::Running, None));
            self.emit(item(NodeStatus::Completed, Some(DEMO_CONTEXT / 2)));
            self.emit(ProviderEvent::Context(ContextUsage { used_tokens: DEMO_CONTEXT / 2, max_tokens: Some(200_000), total_processed_tokens: None, ..Default::default() }));
            self.emit(ProviderEvent::TurnEnded(TurnEnd::Completed));
        }
        Ok(())
    }

    async fn interrupt(&self) -> anyhow::Result<()> {
        self.record(Call::Interrupt);
        if self.inner.running.load(Ordering::SeqCst) {
            self.emit(ProviderEvent::TurnEnded(TurnEnd::Interrupted));
        }
        Ok(())
    }

    async fn respond(&self, request: &str, response: &Response) -> anyhow::Result<()> {
        self.record(Call::Respond { request: request.into(), response: response.clone() });
        if self.inner.script == Script::Demo {
            let accepted = matches!(response, Response::Decision { decision: Decision::Accept | Decision::AcceptForSession, .. });
            tokio::spawn(self.clone().demo_finish(request.to_string(), accepted));
        }
        Ok(())
    }

    async fn set_modes(&self, runtime: RuntimeMode, interaction: InteractionMode) -> anyhow::Result<()> {
        self.record(Call::SetModes(runtime, interaction));
        Ok(())
    }

    fn modes_reach_running_turn(&self) -> bool {
        self.inner.live_modes
    }

    async fn stop(&self) -> anyhow::Result<()> {
        if self.inner.failing_stops.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            anyhow::bail!("the fake couldn't say its turn ended");
        }
        self.close().await;
        Ok(())
    }

    async fn rollback(&self, turns: u32) -> anyhow::Result<()> {
        self.record(Call::Rollback(turns));
        Ok(())
    }

    async fn close(&self) {
        self.record(Call::Close);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn until(rx: &mut mpsc::Receiver<ProviderEvent>, mut done: impl FnMut(&ProviderEvent) -> bool) -> Vec<ProviderEvent> {
        let mut got = Vec::new();
        loop {
            let e = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("an event within 5 s").expect("session open");
            let stop = done(&e);
            got.push(e);
            if stop {
                return got;
            }
        }
    }

    fn config(cwd: &std::path::Path) -> SessionConfig {
        SessionConfig {
            cwd: cwd.into(),
            model: None,
            effort: None,
            options: Default::default(),
            runtime_mode: RuntimeMode::Ask,
            interaction_mode: InteractionMode::Default,
            resume: None,
            resume_at: None,
            fork: None,
            env: Vec::new(),
            mcp: Vec::new(),
            instructions: None,
            isolated: false,
            provider: None,
            no_web: false,
            no_memory: false,
            sealed: false,
            unattended: false,
        }
    }

    /// A bot's prompt asking `asked`, with a `roll` MCP server that isn't there (a scripted turn
    /// only reaches it to report).
    fn bot(cwd: &std::path::Path, asked: &str) -> (SessionConfig, TurnInput) {
        let mut cfg = config(cwd);
        cfg.mcp = vec![McpServer { name: "roll".into(), url: "http://127.0.0.1:9/v1/code/mcp".into(), headers: Default::default() }];
        let text = format!("{BOT_REPORT}.\n\n@ana asked (they may summon you)\n\n{asked}");
        (cfg, TurnInput { text, attachments: Vec::new() })
    }

    fn says(events: &[ProviderEvent], prefix: &str) -> bool {
        events.iter().any(|e| matches!(e, ProviderEvent::Item(Item { body: NodeBody::Message { text }, .. }) if text.starts_with(prefix)))
    }

    /// `roll:long` works in steps (a plan, then tools each running then done), says a steer at its
    /// next step and stops where it is when interrupted; `roll:ask` asks with two choices and waits;
    /// `roll:limit` ends the turn on the plan's limit, resetting that far ahead.
    #[tokio::test]
    async fn a_scripted_bot_turn_works_in_steps_takes_steers_asks_and_hits_its_limit() {
        let dir = tempfile::tempdir().unwrap();
        let p = FakeProvider::with("fake", Capabilities { steer: true, ..Capabilities::default() }, Script::Demo);
        let (cfg, input) = bot(dir.path(), "roll:long 40 30 fix the parser");
        let (s, mut rx) = p.start(cfg).await.unwrap();
        s.send(input).await.unwrap();
        let mut seen = until(&mut rx, |e| matches!(e, ProviderEvent::Item(Item { status: NodeStatus::Completed, body: NodeBody::Tool(t), .. }) if t.kind == ToolKind::Search)).await;
        assert!(seen.iter().any(|e| matches!(e, ProviderEvent::Item(Item { body: NodeBody::Todos { items }, .. }) if items.len() == 4)), "a plan first: {seen:?}");
        assert!(seen.iter().any(|e| matches!(e, ProviderEvent::Item(Item { status: NodeStatus::Running, body: NodeBody::Tool(t), .. }) if t.kind == ToolKind::Read)), "{seen:?}");
        s.steer(TurnInput { text: "use the new API".into(), attachments: Vec::new() }).await.unwrap();
        seen.extend(until(&mut rx, |e| matches!(e, ProviderEvent::Item(Item { body: NodeBody::Message { text }, .. }) if text.starts_with("Steered:"))).await);
        assert!(says(&seen, "Steered: use the new API"), "{seen:?}");
        s.interrupt().await.unwrap();
        until(&mut rx, |e| matches!(e, ProviderEvent::TurnEnded(TurnEnd::Interrupted))).await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        let mut after = Vec::new();
        while let Ok(e) = rx.try_recv() {
            after.push(e);
        }
        assert!(!after.iter().any(|e| matches!(e, ProviderEvent::Item(Item { status: NodeStatus::Running, .. }) | ProviderEvent::TurnEnded(_))), "nothing after the stop: {after:?}");

        // Asked halfway, it waits; the answer goes on; at the end the plan's limit.
        let (cfg, input) = bot(dir.path(), "roll:long 2 10 roll:ask roll:limit 30 tidy up");
        let (s, mut rx) = p.start(cfg).await.unwrap();
        s.send(input).await.unwrap();
        let asked = until(&mut rx, |e| matches!(e, ProviderEvent::Request { .. })).await;
        let Some(ProviderEvent::Request { id, body: RequestBody::Questions { questions }, .. }) = asked.last() else { panic!("{asked:?}") };
        let labels: Vec<&str> = questions[0].options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ASK_CHOICES);
        let answers = [("next".to_string(), ASK_CHOICES[0].to_string())].into();
        s.respond(id, &Response::Answers { answers }).await.unwrap();
        let before = now_ms();
        let ended = until(&mut rx, |e| matches!(e, ProviderEvent::TurnEnded(_))).await;
        assert!(says(&ended, "Answered: Keep going"), "{ended:?}");
        let at = ended.iter().find_map(|e| match e {
            ProviderEvent::PlanLimit { resets_at } => *resets_at,
            _ => None,
        });
        assert!(at.is_some_and(|at| at >= before + 29_000 && at <= now_ms() + 30_000), "{ended:?}");
        assert!(matches!(ended.last(), Some(ProviderEvent::TurnEnded(TurnEnd::Failed(_)))), "{ended:?}");
    }

    /// `roll:journey`: the playbook is read from the `platform` server, each step it names is
    /// called there with an earlier answer's id filled in, a step it doesn't name is never called,
    /// and the report on the `roll` server says each.
    #[tokio::test]
    async fn a_journey_follows_its_playbook_on_the_platform_server() {
        use axum::{Json, Router, extract::State, routing::post};
        type Seen = Arc<Mutex<Vec<(String, Value)>>>;
        async fn rpc(State(seen): State<Seen>, Json(m): Json<Value>) -> axum::response::Response {
            use axum::response::IntoResponse;
            let Some(id) = m.get("id").cloned() else { return axum::http::StatusCode::ACCEPTED.into_response() };
            let (name, args) = (m["params"]["name"].as_str().unwrap_or_default().to_string(), m["params"]["arguments"].clone());
            let content = match (m["method"].as_str(), name.as_str()) {
                (Some("tools/call"), "roll_find_tools") => json!({ "text": "1. workspace_create_project. 2. redis_create_database with workspace_project." }),
                (Some("tools/call"), "workspace_create_project") => json!({ "id": "prj_1" }),
                (Some("tools/call"), "redis_create_database") => json!({ "id": "rdb_1" }),
                (Some("tools/call"), _) => json!({}),
                _ => return Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} })).into_response(),
            };
            seen.lock().unwrap().push((name, args));
            Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "structuredContent": content, "isError": false } })).into_response()
        }
        let seen: Seen = Arc::default();
        let app = Router::new().route("/v1/mcp", post(rpc)).route("/v1/code/mcp", post(rpc)).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let p = FakeProvider::with("fake", Capabilities::default(), Script::Echo);
        let steps = r#"[{"tool":"workspace_create_project","args":{"name":"shop"},"as":"p"},{"tool":"redis_create_database","args":{"name":"shop","workspace_project":"$p.id"}},{"tool":"postgres_delete_project","args":{"project":"$p.id"}}]"#;
        let (mut cfg, input) = bot(dir.path(), &format!("{JOURNEY} ship_from_github {steps}"));
        cfg.mcp = ["roll", "platform"].map(|n| McpServer { name: n.into(), url: format!("http://{addr}/v1/{}mcp", if n == "roll" { "code/" } else { "" }), headers: Default::default() }).into();
        let (s, mut rx) = p.start(cfg).await.unwrap();
        s.send(input).await.unwrap();
        until(&mut rx, |e| matches!(e, ProviderEvent::TurnEnded(_))).await;
        let seen = seen.lock().unwrap().clone();
        let called: Vec<&str> = seen.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(called, ["roll_find_tools", "workspace_create_project", "redis_create_database", "report"], "{seen:?}");
        assert_eq!(seen[2].1["workspace_project"], "prj_1", "the earlier answer's id, filled in");
        let summary = seen[3].1["summary"].as_str().unwrap_or_default();
        for line in ["Journey ship_from_github: read its playbook", "workspace_create_project: done (prj_1)", "redis_create_database: done (rdb_1)", "postgres_delete_project: not in the playbook, not called"] {
            assert!(summary.contains(line), "{line:?} in {summary}");
        }
    }

    #[tokio::test]
    async fn demo_turns_stream_ask_and_write_the_file_once_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let p = FakeProvider::with("fake", Capabilities::default(), Script::Demo);
        let (s, mut rx) = p.start(config(dir.path())).await.unwrap();
        s.send(TurnInput { text: "hello demo".into(), attachments: Vec::new() }).await.unwrap();
        let before = until(&mut rx, |e| matches!(e, ProviderEvent::Request { .. })).await;
        assert!(before.iter().filter(|e| matches!(e, ProviderEvent::TextDelta { .. })).count() > 3, "streamed in steps");
        let Some(ProviderEvent::Request { id, item, body: RequestBody::Approval(a) }) = before.last() else { panic!("{before:?}") };
        assert_eq!((a.action, item.is_some(), a.decisions.as_slice()), (ApprovalAction::Command, true, &[Decision::Accept, Decision::Decline][..]));
        assert!(!dir.path().join(DEMO_FILE).exists(), "nothing written before the approval");
        s.respond(id, &Response::Decision { decision: Decision::Accept, message: None }).await.unwrap();
        let after = until(&mut rx, |e| matches!(e, ProviderEvent::TurnEnded(_))).await;
        assert_eq!(std::fs::read_to_string(dir.path().join(DEMO_FILE)).unwrap(), "hello demo\n");
        assert!(after.iter().any(|e| matches!(e, ProviderEvent::Item(Item { body: NodeBody::Tool(t), .. }) if t.files.len() == 1)), "{after:?}");
        assert!(matches!(after.last(), Some(ProviderEvent::TurnEnded(TurnEnd::Completed))));

        // Declined: nothing is written.
        let other = tempfile::tempdir().unwrap();
        let (s, mut rx) = p.start(config(other.path())).await.unwrap();
        s.send(TurnInput { text: "no".into(), attachments: Vec::new() }).await.unwrap();
        let Some(ProviderEvent::Request { id, .. }) = until(&mut rx, |e| matches!(e, ProviderEvent::Request { .. })).await.pop() else { panic!() };
        s.respond(&id, &Response::Decision { decision: Decision::Decline, message: None }).await.unwrap();
        until(&mut rx, |e| matches!(e, ProviderEvent::TurnEnded(TurnEnd::Completed))).await;
        assert!(!other.path().join(DEMO_FILE).exists());
    }
}
