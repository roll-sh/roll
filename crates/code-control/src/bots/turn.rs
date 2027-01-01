//! A bot's turn on the automations engine (docs/code/bots.md §5.2, §5.9, §7.6, §12). Each turn is
//! one run of its bot's hidden automation (`inbox::dispatch_on` records the event), with two
//! steps:
//!
//! - `bot.prepare` re-checks the bot's rights within its turn's principal (§4.1), decides the
//!   credential ([`decide_credential`], §3.4), finds the home (§6.2; a sandbox is made the first
//!   time), clones the repo there when it isn't, builds the prompt (`prompt`), mints the turn's
//!   token and sends `bot.start` to the home: a thread in its own worktree on the session's
//!   branch, with roll's MCP server and the untrusted-config flags (§7.1). A later turn of the
//!   same session on the same home goes on in the session's thread.
//! - `bot.report` follows the run through the mirror (the thread's records wake the run): it
//!   keeps `running`/`waiting` and the session's live step (`Session.live`) current, rewrites the
//!   tracking comment at most every 5 s, sends steers and a stop's interrupt, and ends the turn
//!   with its report: the answer, or the error when the run ends without one (§7.6).
//!
//! Neither step is offered to people's automations (their `check` refuses them, and the
//! registry's catalog leaves them out).

use super::comments::{Kept, edit_tracking, emit_comments, insert_answer};
use super::{BOT_SOURCE, BotCaller, BotRow, TURN_TOKEN_GRACE_S, bot_by_id, parse_json};
use crate::agents::automations::registry::{OwnerRef, StepKind, StepOutcome, TriggerSource};
use crate::agents::automations::steps::{last_message, projects, runs_of};
use crate::agents::automations::StepContext;
use crate::agents::store::MachineRow;
use crate::db::now;
use crate::model::RepoRow;
use crate::webhooks::Promises;
use crate::{Caller, Code, Error, Result, new_id};
use agent_proto::automation::{Retry, RunState, StepInfo, TriggerInfo};
use agent_proto::{
    BotMcp, Command, Entity, ErrorCode, MachineId, Node, NodeBody, NodeStatus, ProjectId, ProviderId, RepoRef, Reply, SendMode, ThreadId, ThreadStatus, ToolCall, ToolKind,
};
use axum::http::Method;
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

pub const PREPARE: &str = "bot.prepare";
pub const REPORT: &str = "bot.report";
/// The tracking comment is rewritten at most this often while a turn runs.
const TRACK_EVERY_MS: i64 = 5_000;
/// While a turn runs, its session is pushed again at most this often for what it writes and
/// does (a new running step, a plan or an agent goes at once): its chat streams its words and
/// grows its work log, coalesced.
const PUSH_EVERY_MS: i64 = 1_000;
/// A stop that hasn't reached an offline home is given up on after this long (§5.9).
const ABANDON_MS: i64 = 10 * 60 * 1000;
/// The origin of the turn that carries on after a plan's limit (§5.8, 2): it runs on the ended
/// turn's asker, rights and plan.
pub(crate) const CARRY_ON_ORIGIN: &str = "carry_on";
/// What a continuation after a plan's limit says to the agent (§5.8, 2).
const CARRY_ON: &str = "Carry on with the work above: your last turn stopped when the plan's limit was reached, and it has reset.";

/// Failed turns in a row that close a session (§2.2).
const FAILS_CLOSE: usize = 3;
/// The longest a turn runs before roll ends it.
const TURN_MAX: Duration = Duration::from_secs(6 * 3600);
/// The ended turn states.
pub(crate) const ENDED: [&str; 4] = ["done", "failed", "stopped", "refused"];
/// A turn ends at its report (§7.6); the provider's run gets this long to end on its own after
/// it (a closing line), then it's interrupted so the thread is free for the next turn.
const REPORT_GRACE_MS: i64 = 10_000;
/// The next turn waits for a reported turn's run to wind down at most this long.
const SETTLE_MAX_S: i64 = 60;

type Step<T> = std::result::Result<T, StepOutcome>;

pub(crate) fn register(code: &Arc<Code>) {
    let r = &code.automations.registry;
    r.register_trigger(Arc::new(Turns));
    r.register_step(Arc::new(Prepare));
    r.register_step(Arc::new(Report));
    r.register_step(Arc::new(super::schedules::Ask));
}

fn retry(e: impl std::fmt::Display) -> StepOutcome {
    StepOutcome::Retry(e.to_string())
}

pub(crate) const ROLLS_OWN: &str = "bots' turns are roll's own: an automation can't use them";

// ── the trigger ──

struct Turns;

impl TriggerSource for Turns {
    fn info(&self) -> TriggerInfo {
        TriggerInfo {
            source: BOT_SOURCE.into(),
            title: "A bot's turn".into(),
            description: "roll's own: each turn of a bot runs as one run of its hidden automation".into(),
            events: vec![],
            config: Value::Null,
            needs_setup: false,
        }
    }

    fn check(&self, _owner: &OwnerRef, _events: &[String], _config: &Value) -> std::result::Result<(), String> {
        Err(ROLLS_OWN.into())
    }
}

pub(crate) fn step_info(kind: &str, title: &str, description: &str, output: &[&str]) -> StepInfo {
    StepInfo {
        kind: kind.into(),
        title: title.into(),
        description: description.into(),
        config: json!({ "type": "object" }),
        output: output.iter().map(|s| s.to_string()).collect(),
        integration: Some(BOT_SOURCE.into()),
        needs_setup: false,
    }
}

// ── the turn's records ──

/// A turn's row, as the steps read it.
#[derive(Clone)]
pub(crate) struct TurnRow {
    pub id: String,
    pub session: String,
    pub asked_by: Option<String>,
    pub principal: String,
    pub attended: bool,
    pub message: String,
    pub model: Option<String>,
    pub state: String,
    pub report: Option<String>,
    pub steers: Option<String>,
    pub stopped_by: Option<String>,
    pub automation_run: Option<String>,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    /// `mention`, `chat`, `delegate`, `review`, `check`…
    pub origin: String,
    /// A person's answer that picked the credential (§3.4, step 2): `{mode, request, …}`.
    pub choice: Option<String>,
    /// The credential it was decided to run on (§3.4's JSON).
    pub credential: Option<String>,
    /// The request that started this turn, if it was queued as an answer.
    answer_to: Option<String>,
    /// A carry-on a person's yes to a parked card queued (`resume:<card>`, §5.14 "Parked steps").
    pub resumes: bool,
    /// Paid as an attended turn: a parked turn's follow-up, which no one waits on (§5.14).
    pub pays_attended: bool,
}

impl TurnRow {
    /// Whether it's paid, capped and paced as a person's live ask (§3.4, §6.6, §7.5): an attended
    /// turn, or the follow-up of one.
    pub(crate) fn paid_as_attended(&self) -> bool {
        self.attended || self.pays_attended
    }
}

/// A session's row, as the steps read it.
pub(crate) struct SessionRow {
    pub id: String,
    pub subject_kind: String,
    pub subject_id: String,
    pub repo_id: Option<String>,
    pub open: bool,
    pub tracking: Option<String>,
    pub branch: Option<String>,
    pub machine_id: Option<String>,
    pub thread_id: Option<String>,
}

const TURN_COLS: &str = "t.id, t.session_id, t.asked_by, t.principal, t.attended, t.message, t.model, t.state, t.report, t.steers, t.stopped_by, t.automation_run, t.thread_id, t.run_id, t.created_at, t.started_at, t.origin, t.choice, t.credential, t.key, t.pays_attended";

/// In a chat, an earlier turn's open questions that `turn` came after: behind the conversation now
/// (the person said something since, or answered a card), so they no longer wait on them.
/// Withdrawn, with their events.
fn withdraw_questions_behind(c: &code_sql::Conn<'_>, promised: &mut Promises, turn: &str) -> code_sql::Result<Vec<Kept>> {
    let stale: Vec<String> = c.query(
        "SELECT q.id FROM bot_requests q JOIN bot_turns e ON e.id = q.turn_id JOIN bot_turns t ON t.id = ? \
         WHERE q.session_id = t.session_id AND q.kind = 'question' AND q.state = 'open' AND q.key LIKE 'question:%' AND e.seq < t.seq",
        [turn],
        |r| r.get(0),
    )?;
    let kept = super::events::requests(c, promised, &stale, "withdrawn")?;
    for id in &stale {
        c.execute("UPDATE bot_requests SET state = 'withdrawn' WHERE id = ? AND state = 'open'", [id.as_str()])?;
    }
    Ok(kept)
}

fn turn_row(r: &code_sql::Row<'_>) -> code_sql::Result<TurnRow> {
    Ok(TurnRow {
        id: r.get(0)?,
        session: r.get(1)?,
        asked_by: r.get(2)?,
        principal: r.get(3)?,
        attended: r.get::<_, i64>(4)? != 0,
        message: r.get(5)?,
        model: r.get(6)?,
        state: r.get(7)?,
        report: r.get(8)?,
        steers: r.get(9)?,
        stopped_by: r.get(10)?,
        automation_run: r.get(11)?,
        thread_id: r.get(12)?,
        run_id: r.get(13)?,
        created_at: r.get(14)?,
        started_at: r.get(15)?,
        origin: r.get(16)?,
        choice: r.get(17)?,
        credential: r.get(18)?,
        answer_to: r.get::<_, String>(19)?.strip_prefix("answer:").map(str::to_owned),
        resumes: r.get::<_, String>(19)?.starts_with("resume:"),
        pays_attended: r.get::<_, i64>(20)? != 0,
    })
}

pub(crate) fn turn_by_id(db: &code_sql::Db, id: &str) -> code_sql::Result<Option<TurnRow>> {
    db.read(|c| turn_on(c, id))
}

pub(crate) fn turn_on(c: &Conn<'_>, id: &str) -> code_sql::Result<Option<TurnRow>> {
    c.query_row(&format!("SELECT {TURN_COLS} FROM bot_turns t WHERE t.id = ?"), [id], turn_row).optional()
}

pub(crate) fn session_by_id(db: &code_sql::Db, id: &str) -> code_sql::Result<Option<SessionRow>> {
    db.query_row(
        "SELECT id, subject_kind, subject_id, repo_id, open, tracking, branch, machine_id, thread_id FROM bot_sessions WHERE id = ?",
        [id],
        |r| {
            Ok(SessionRow {
                id: r.get(0)?,
                subject_kind: r.get(1)?,
                subject_id: r.get(2)?,
                repo_id: r.get(3)?,
                open: r.get::<_, i64>(4)? != 0,
                tracking: r.get(5)?,
                branch: r.get(6)?,
                machine_id: r.get(7)?,
                thread_id: r.get(8)?,
            })
        },
    )
    .optional()
}

/// The turn, its session and its bot.
fn load(code: &Code, turn: &str) -> code_sql::Result<Option<(TurnRow, SessionRow, BotRow)>> {
    let sql = code.db.sql();
    let Some(t) = turn_by_id(sql, turn)? else { return Ok(None) };
    let Some(s) = session_by_id(sql, &t.session)? else { return Ok(None) };
    let bot_id: String = sql.query_row("SELECT bot_id FROM bot_sessions WHERE id = ?", [s.id.as_str()], |r| r.get(0))?;
    let Some(b) = bot_by_id(sql, &bot_id)? else { return Ok(None) };
    Ok(Some((t, s, b)))
}

fn turn_of(ctx: &StepContext) -> String {
    ctx.context()["event"]["data"]["turn"].as_str().unwrap_or_default().to_string()
}

// ── live state ──

/// A run's top-level nodes as mirrored, oldest first.
fn nodes_of(code: &Code, machine: &str, thread: &str, run: &str) -> Vec<agent_proto::Node> {
    let rows: Vec<String> = code
        .db
        .sql()
        .query(
            "SELECT json FROM agent_entities WHERE machine_id = ? AND kind = 'node' AND thread = ? AND json LIKE ?",
            [machine, thread, &format!("%\"run\":\"{run}\"%")],
            |r| r.get(0),
        )
        .unwrap_or_default();
    let mut nodes: Vec<agent_proto::Node> = rows
        .iter()
        .filter_map(|j| match serde_json::from_str::<Entity>(j) {
            Ok(Entity::Node(n)) if n.run.as_str() == run && n.parent.is_none() => Some(n),
            _ => None,
        })
        .collect();
    nodes.sort_by_key(|n| n.ordinal);
    nodes
}

pub(crate) fn first_line(s: &str, max: usize) -> String {
    let line = s.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if line.chars().count() <= max { line.to_string() } else { format!("{}…", line.chars().take(max - 1).collect::<String>()) }
}

/// What a work log keeps of a step's output: its tail, at most this many bytes.
const OUTPUT_TAIL: usize = 16 * 1024;
/// The steps a work log keeps (its notes too): the latest.
const LOG_STEPS: usize = 80;
/// The most of a streaming answer a turn's `reply` carries.
const REPLY_MAX: usize = 64 * 1024;

/// The end of `text`, at most `max` bytes (bounded by what's there, cut on a character).
fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut at = text.len() - max;
    while !text.is_char_boundary(at) {
        at += 1;
    }
    &text[at..]
}

/// The start of `text`, at most `max` bytes, cut on a character.
fn head(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut at = max;
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    &text[..at]
}

/// A tool call's `LiveStep.kind` (the dashboard's verbs follow it).
fn step_kind(t: &ToolCall) -> &'static str {
    let line = t.title.to_ascii_lowercase();
    let words: Vec<&str> = line.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    match t.kind {
        ToolKind::Command if line.contains("git push") => "push",
        ToolKind::Command if words.iter().any(|w| matches!(*w, "test" | "tests" | "pytest" | "jest" | "vitest" | "rspec" | "nextest")) => "test",
        ToolKind::Command => "command",
        ToolKind::Edit => "edit",
        ToolKind::Read => "read",
        ToolKind::Search => "search",
        ToolKind::Web => "web",
        ToolKind::Mcp => match t.name.rsplit("__").next().unwrap_or_default() {
            "comment" | "reply" => "comment",
            "review" => "review",
            _ => "other",
        },
        ToolKind::Other => "other",
    }
}

/// The tool of roll's own MCP server a call is (`list_repos`): `mcp__roll__…` by name, or
/// `roll: …` as a provider titles it.
fn roll_tool(t: &ToolCall) -> Option<&str> {
    if t.kind != ToolKind::Mcp {
        return None;
    }
    t.name.strip_prefix("mcp__roll__").or_else(|| t.title.strip_prefix("roll: ")).map(str::trim).filter(|s| !s.is_empty() && !s.contains(char::is_whitespace))
}

/// What a roll tool's call is about, from its input, for its line: `#12`, `@ivy`, `src/lib.rs`,
/// `"retry"`, `in acme/web`. `bot` is the bot itself on the tools a bot calls about itself.
fn roll_ref(tool: &str, input: &Value) -> Option<String> {
    let s = |k: &str| input.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
    let own = matches!(tool, "remember" | "message_teammate" | "teammate_replies" | "report");
    if let Some(n) = input.get("number").and_then(Value::as_u64) {
        return Some(format!("#{n}"));
    }
    // Whom it asked is on the line for whoever reads the session: not somebody's own bot, by its owner.
    if tool == "message_teammate" && s("to").is_some_and(|h| h.contains('/')) {
        return None;
    }
    if let Some(h) = s("to").or_else(|| s("handle")).or_else(|| s("bot").filter(|_| !own)) {
        return Some(format!("@{}", h.trim_start_matches('@')));
    }
    if let Some(p) = s("path") {
        return Some(p.to_string());
    }
    if let Some(q) = s("query") {
        return Some(format!("\"{q}\""));
    }
    match (s("owner"), s("repo")) {
        (Some(o), Some(r)) => Some(format!("in {o}/{r}")),
        _ => None,
    }
}

/// An edit's `+added −removed`, from its diffs (`None` when it has none).
fn edit_lines(t: &ToolCall) -> Option<Value> {
    let diffs: Vec<&str> = t.files.iter().filter_map(|f| f.diff.as_deref()).collect();
    if diffs.is_empty() {
        return None;
    }
    let (mut added, mut removed) = (0u64, 0u64);
    for line in diffs.iter().flat_map(|d| d.lines()) {
        if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }
    Some(json!({ "added": added, "removed": removed }))
}

/// A mirror node as a `LiveStep` (a tool call, or a subagent's work); `None` for anything else
/// (thinking, writing, a plan). With `members`, a command's output tail ([`OUTPUT_TAIL`]).
fn step_of(n: &Node, members: bool) -> Option<Value> {
    let status = match n.status {
        NodeStatus::Running | NodeStatus::Waiting => "running",
        NodeStatus::Completed => "done",
        NodeStatus::Failed | NodeStatus::Interrupted => "failed",
    };
    let secs = |ms: u64| (ms / 1000) as i64;
    let mut step = json!({
        "id": n.id.as_str(), "kind": "other", "arg": "", "count": null, "result": null, "status": status,
        "started_at": secs(n.started_at), "ended_at": n.completed_at.map(secs), "output": null, "lines": null,
    });
    match &n.body {
        // Plumbing, not work: loading deferred tools, and the report (its content is the answer).
        NodeBody::Tool(t) if t.name == "ToolSearch" || roll_tool(t) == Some("report") => return None,
        // roll's own tools: the tool and what it's about (`get_work #12`); the dashboard words it.
        NodeBody::Tool(t) if roll_tool(t).is_some() => {
            let tool = roll_tool(t).unwrap_or_default();
            step["kind"] = json!("roll");
            step["arg"] = json!(match roll_ref(tool, &t.input) {
                Some(r) => first_line(&format!("{tool} {r}"), 200),
                None => tool.to_string(),
            });
        }
        NodeBody::Tool(t) => {
            let kind = step_kind(t);
            step["kind"] = json!(kind);
            step["arg"] = json!(match (kind, t.files.first()) {
                ("edit", Some(f)) => first_line(&f.path, 200),
                _ => first_line(if t.title.is_empty() { &t.name } else { &t.title }, 200),
            });
            if t.files.len() > 1 {
                step["count"] = json!(t.files.len());
            }
            if let Some(code) = t.exit_code.filter(|c| *c != 0) {
                step["result"] = json!(format!("exit {code}"));
            }
            if kind == "edit" {
                step["lines"] = edit_lines(t).unwrap_or(Value::Null);
            }
            if members && let Some(out) = t.output.as_deref().filter(|o| !o.is_empty()) {
                step["output"] = json!(tail(out, OUTPUT_TAIL));
            }
        }
        NodeBody::Subagent { agent, progress, .. } => step["arg"] = json!(first_line(progress.as_deref().unwrap_or(agent), 200)),
        _ => return None,
    }
    Some(step)
}

/// The plan as the agent last wrote it (`[]` when it wrote none).
fn plan_of(nodes: &[Node]) -> Value {
    nodes
        .iter()
        .rev()
        .find_map(|n| match &n.body {
            NodeBody::Todos { items } => Some(json!(items.iter().map(|t| json!({ "text": t.text, "status": t.status })).collect::<Vec<_>>())),
            _ => None,
        })
        .unwrap_or_else(|| json!([]))
}

/// `Session.live` for a run: the step it's running (null between steps: it's thinking or
/// writing) and its plan, from the mirror.
fn live_of_run(code: &Code, machine: &str, thread: &str, run: &str, members: bool) -> Value {
    live_of_nodes(code, machine, &nodes_of(code, machine, thread, run), members)
}

fn live_of_nodes(code: &Code, machine: &str, nodes: &[Node], members: bool) -> Value {
    let step = nodes.iter().rev().find_map(|n| step_of(n, members)).filter(|s| s["status"] == "running");
    json!({ "step": step, "plan": plan_of(nodes), "agents": agents_of(code, machine, nodes) })
}

/// A work log's line that isn't a tool call (members only, never `live` or a tracking comment):
/// what it thought (`think`, the first line of a reasoning summary) and what it said between
/// steps (`said`, a message that isn't its newest: that one is the turn's `reply`).
fn note_of(n: &Node, newest_message: Option<u32>) -> Option<Value> {
    let (kind, text) = match &n.body {
        NodeBody::Reasoning { text } => ("think", text),
        NodeBody::Message { text } if Some(n.ordinal) != newest_message => ("said", text),
        _ => return None,
    };
    let line = first_line(&text.replace("**", ""), 200);
    if line.is_empty() {
        return None;
    }
    let status = if matches!(n.status, NodeStatus::Running | NodeStatus::Waiting) { "running" } else { "done" };
    let secs = |ms: u64| (ms / 1000) as i64;
    Some(json!({
        "id": n.id.as_str(), "kind": kind, "arg": line, "count": null, "result": null, "status": status,
        "started_at": secs(n.started_at), "ended_at": n.completed_at.map(secs), "output": null, "lines": null,
    }))
}

/// What a running turn has shown so far, as a number that moves whenever its chat would read
/// differently: each top-level node, its status, how much it has said and its thought's line
/// (a command's output alone moves nothing: the chat doesn't show it while it runs). The
/// session is pushed again when it moves, at most every [`PUSH_EVERY_MS`].
fn progress_of(nodes: &[Node]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for n in nodes {
        n.ordinal.hash(&mut h);
        (n.status as u8).hash(&mut h);
        match &n.body {
            NodeBody::Message { text } => text.len().hash(&mut h),
            NodeBody::Reasoning { text } => text.lines().find(|l| !l.trim().is_empty()).map_or(0, str::len).hash(&mut h),
            _ => {}
        }
    }
    h.finish()
}

/// One thing a run said or did, in the order it happened (Slack's agent conversation streams
/// them, docs/code/chatops.md "Rollie"): what it wrote, by message, and each step's title and how
/// it's going.
pub(crate) enum Said {
    Text { node: String, text: String },
    Step { node: String, title: String, status: NodeStatus },
}

/// What the run `run` of `thread` on `machine` has said so far, from the mirror.
pub(crate) fn said(code: &Code, machine: &str, thread: &str, run: &str) -> Vec<Said> {
    nodes_of(code, machine, thread, run)
        .into_iter()
        .filter_map(|n| {
            let node = n.id.as_str().to_string();
            match n.body {
                NodeBody::Message { text } => Some(Said::Text { node, text }),
                NodeBody::Tool(t) => Some(Said::Step { node, title: first_line(&t.title, 120), status: n.status }),
                NodeBody::Subagent { agent, .. } => Some(Said::Step { node, title: first_line(&format!("{agent} (an agent)"), 120), status: n.status }),
                _ => None,
            }
        })
        .collect()
}

/// The most agents a finished turn keeps (`Turn.agents`).
pub const KEPT_AGENTS: usize = 16;

/// `Turn.agents` as a turn ends: the agents its run started as the mirror last had them (one
/// still going ends with the turn: `stopped`), at most [`KEPT_AGENTS`]; None when it started none.
fn kept_agents(code: &Code, s: &SessionRow, t: &TurnRow) -> Option<String> {
    let (Some(m), Some(thread), Some(run)) = (s.machine_id.as_deref(), t.thread_id.as_deref(), t.run_id.as_deref()) else { return None };
    let Value::Array(mut agents) = agents_of(code, m, &nodes_of(code, m, thread, run)) else { return None };
    agents.truncate(KEPT_AGENTS);
    for a in &mut agents {
        if matches!(a["state"].as_str(), Some("running" | "waiting")) {
            a["state"] = json!("stopped");
        }
    }
    (!agents.is_empty()).then(|| Value::Array(agents).to_string())
}

/// The agents a run started (docs/code/bots.md, "Agents a bot starts"): each one's thread on the
/// home, its title and how it's going (`running`, `waiting`, `done`, `failed`, `stopped`).
fn agents_of(code: &Code, machine: &str, nodes: &[Node]) -> Value {
    let agents: Vec<Value> = nodes
        .iter()
        .filter_map(|n| match &n.body {
            NodeBody::Subagent { child: Some(child), prompt, .. } => {
                let title = match crate::agents::store::mirrored(code.db.sql(), machine, agent_proto::EntityKind::Thread, child.as_str()).ok().flatten() {
                    Some(Entity::Thread(t)) => t.title,
                    _ => first_line(prompt, 80),
                };
                let state = match n.status {
                    NodeStatus::Running => "running",
                    NodeStatus::Waiting => "waiting",
                    NodeStatus::Completed => "done",
                    NodeStatus::Failed => "failed",
                    _ => "stopped",
                };
                Some(json!({ "thread": child, "title": title, "state": state }))
            }
            _ => None,
        })
        .collect();
    json!(agents)
}

/// How many agents a run has going now (they count in their plan's pacing, §5.8).
pub(crate) fn agents_running(code: &Code, machine: &str, thread: &str, run: &str) -> usize {
    nodes_of(code, machine, thread, run).iter().filter(|n| matches!(n.body, NodeBody::Subagent { .. }) && matches!(n.status, NodeStatus::Running | NodeStatus::Waiting)).count()
}

/// The run's last step's argument, whatever became of it (a turn that ended without its report
/// says it).
fn last_step(code: &Code, machine: &str, thread: &str, run: &str) -> Option<String> {
    nodes_of(code, machine, thread, run).iter().rev().find_map(|n| step_of(n, false)).and_then(|s| s["arg"].as_str().map(str::to_string)).filter(|a| !a.is_empty())
}

/// `Session.live`: the active turn's step and plan, or null when no turn runs.
pub(crate) fn live_of_session(code: &Code, session: &str, members: bool) -> Value {
    let found: Option<(Option<String>, Option<String>, Option<String>)> = code
        .db
        .sql()
        .query_row(
            "SELECT s.machine_id, t.thread_id, t.run_id FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id \
             WHERE t.session_id = ? AND t.state IN ('running', 'waiting', 'stopping') ORDER BY t.seq LIMIT 1",
            [session],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .ok()
        .flatten();
    match found {
        Some((Some(m), Some(t), Some(r))) => live_of_run(code, &m, &t, &r, members),
        Some(_) => json!({ "step": null, "plan": [], "agents": [] }),
        None => Value::Null,
    }
}

/// The turns a session's `logs` keep, newest first.
const LOG_TURNS: usize = 10;

/// A turn's `WorkLog` from its run's nodes: its plan and its last [`LOG_STEPS`] steps.
fn work_log(turn: &str, nodes: &[Node]) -> Value {
    let newest = nodes.iter().rev().find(|n| matches!(n.body, NodeBody::Message { .. })).map(|n| n.ordinal);
    let steps: Vec<Value> = nodes.iter().filter_map(|n| step_of(n, true).or_else(|| note_of(n, newest))).collect();
    let steps = steps[steps.len().saturating_sub(LOG_STEPS)..].to_vec();
    let activity = nodes.iter().map(|n| n.completed_at.unwrap_or(n.started_at)).max().map(|ms| (ms / 1000) as i64);
    json!({ "turn": turn, "plan": plan_of(nodes), "steps": steps, "activity_at": activity })
}

/// `Session.logs` (members only): each of the latest [`LOG_TURNS`] turns that ran, newest first,
/// with its own plan and steps, kept after it ends (while its home's mirror has them).
pub(crate) fn logs_of_session(code: &Code, session: &str) -> Vec<Value> {
    let turns: Vec<(String, Option<String>, String, String)> = code
        .db
        .sql()
        .query(
            "SELECT id, home, thread_id, run_id FROM bot_turns WHERE session_id = ? AND thread_id IS NOT NULL AND run_id IS NOT NULL ORDER BY seq DESC LIMIT ?",
            params![session, LOG_TURNS as i64],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap_or_default();
    turns
        .into_iter()
        .filter_map(|(turn, home, thread, run)| {
            let machine = parse_json(home.as_deref()?, Value::Null)["id"].as_str()?.to_string();
            Some(work_log(&turn, &nodes_of(code, &machine, &thread, &run)))
        })
        .collect()
}

/// A turn's `reply`: its report's summary once it has one, else (while it runs) what it has
/// written so far, at most [`REPLY_MAX`].
pub(crate) fn reply_of(code: &Code, machine: Option<&str>, turn: &Value) -> Value {
    if let Some(summary) = turn["report"]["summary"].as_str() {
        return json!(summary);
    }
    let (Some(m), Some(thread), Some(run)) = (machine, turn["thread_id"].as_str(), turn["run_id"].as_str()) else { return Value::Null };
    if !matches!(turn["state"].as_str(), Some("running" | "waiting" | "stopping")) {
        return Value::Null;
    }
    last_message(code, m, thread, run).map_or(Value::Null, |m| json!(head(&m, REPLY_MAX)))
}

/// What the tracking comment says while a turn runs.
fn tracking_text(live: &Value, waiting: bool) -> String {
    if waiting {
        return "Waiting for an answer on its thread.".into();
    }
    // A roll tool's line is the dashboard's to word; here it's still thinking.
    let mut out = match live["step"]["arg"].as_str().filter(|a| !a.is_empty() && live["step"]["kind"] != "roll") {
        Some(arg) => format!("Working: {arg}"),
        None => "Thinking…".to_string(),
    };
    if let Some(plan) = live["plan"].as_array().filter(|p| !p.is_empty()) {
        out.push('\n');
        for item in plan.iter().take(20) {
            let mark = match item["status"].as_str() {
                Some("completed") => "x",
                _ => " ",
            };
            out.push_str(&format!("\n- [{mark}] {}", first_line(item["text"].as_str().unwrap_or(""), 200)));
        }
    }
    out
}

fn took(from: i64, to: i64) -> String {
    let s = (to - from).max(0);
    if s < 60 { format!("{s}s") } else { format!("{}m {}s", s / 60, s % 60) }
}

// ── ending a turn ──

/// How a turn ends.
pub(crate) struct End {
    pub state: &'static str,
    pub reason: Option<String>,
    /// The tracking comment's last text.
    pub tracking: String,
    /// The turn's own `reason_text`: the tracking comment's words where they don't point at the
    /// comments around it ("Its answer is below."), none for a plain done.
    pub reason_text: Option<String>,
    /// The answer, posted as the bot's comment on the subject.
    pub answer: Option<String>,
    /// A plan's limit ended it (§5.8, 2): a continuation is queued in the same write, waiting.
    pub carry_on: Option<super::limits::Limited>,
}

impl End {
    /// An end whose words are the same on the tracking comment and the turn.
    fn said(state: &'static str, reason: Option<String>, tracking: String) -> End {
        End { state, reason, reason_text: Some(tracking.clone()), tracking, answer: None, carry_on: None }
    }
}

impl Code {
    /// The bot's open session on a subject.
    pub(crate) fn open_session(&self, bot_id: &str, kind: &str, subject: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .sql()
            .query_row("SELECT id FROM bot_sessions WHERE bot_id = ? AND subject_kind = ? AND subject_id = ? AND open = 1", params![bot_id, kind, subject], |r| r.get(0))
            .optional()?)
    }

    /// Push a session, whole (as its owner's admins see it), on the owner's agents stream (§9.2). A
    /// chat goes to its person's own stream alone, never the bot owner's: `bot_session`, its
    /// requests, and the bot's record with their `chat` summary. The owner's stream gets the
    /// bot's record without `chat` (each reader's own; absent means keep yours).
    pub(crate) fn push_bot_session(&self, session: &str) {
        // Marks handed to running turns' tokens reach their grants on roll's platform, and a turn
        // that ended (a stop, a session that closed) has none left (§5.14).
        super::platform::flush_marks(self);
        super::platform::sweep(self);
        let Ok(Some((owner, v))) = super::api::session_value(self, session) else { return };
        let bot = v["bot"].as_str().and_then(|b| bot_by_id(self.db.sql(), b).ok().flatten());
        let person = (v["subject"]["kind"] == "chat").then(|| self.db.sql().query_row("SELECT subject_id FROM bot_sessions WHERE id = ?", [session], |r| r.get::<_, String>(0)).ok()).flatten();
        let hub = self.agents.hub(person.as_deref().unwrap_or(&owner));
        let requests: Vec<Value> = v["requests"].as_array().cloned().unwrap_or_default();
        let _ = hub.events.send(Arc::new(agent_proto::StreamEvent::BotSession { session: Box::new(v.clone()) }));
        // The bot's own record and its requests (§9.2), so its list and Needs you follow along.
        let Some(bot) = bot else { return };
        if let Ok(mut b) = super::api::bot_json(self, &bot) {
            if let Some(p) = &person {
                b["chat"] = super::api::chat_summary_of(self, &bot, p).unwrap_or(Value::Null);
                let _ = hub.events.send(Arc::new(agent_proto::StreamEvent::Bot { bot: Box::new(b.clone()) }));
                if let Some(o) = b.as_object_mut() {
                    o.remove("chat");
                }
            }
            if person.as_deref() != Some(owner.as_str()) {
                let _ = self.agents.hub(&owner).events.send(Arc::new(agent_proto::StreamEvent::Bot { bot: Box::new(b) }));
            }
        }
        let Ok(public) = super::api::public_bot_json(self, &Caller::Admin, &bot) else { return };
        for request in requests {
            let item = json!({ "owner": self.owner_name_of(&bot.owner_id), "bot": public, "request": request, "subject": v["subject"] });
            let _ = hub.events.send(Arc::new(agent_proto::StreamEvent::BotRequest { item: Box::new(item) }));
        }
    }

    /// End a turn in one write: its state and reason, its token's grace (§4.1), the tracking
    /// comment's last text, the answer, the session's next turn (an inbox row), and the session
    /// closed after [`FAILS_CLOSE`] failures in a row. Nothing when it has ended already.
    pub(crate) fn end_turn(&self, turn: &str, end: End) -> Result<()> {
        let Some((t, s, bot)) = load(self, turn)? else { return Ok(()) };
        // The turn's platform asks (§5.14, "Parked steps"): each has its card, and what
        // roll-access says of each, read before the write that decides whether it parks.
        let parks = matches!(end.state, "done" | "failed");
        let asks = if parks { super::parked::asks_at_end(self, &t.id) } else { Default::default() };
        // A stopped turn says what it kept, as a report's `changed` (§5.9), unless it reported.
        let stopped = (end.state == "stopped").then(|| json!({ "status": "failed", "summary": end.tracking, "changed": kept_changed(self, &s, &bot.id), "left": [] }).to_string());
        // The agents it started outlive it in its record (§5.13), as private as the turn.
        let agents = kept_agents(self, &s, &t);
        // (comments, promises, the sessions that moved)
        type Ended = Option<(Vec<Kept>, Promises, Vec<String>)>;
        let done = self.db.sql().write(|c| -> code_sql::Result<Ended> {
            let mut promised = Promises::default();
            let at = now();
            let state: String = c.query_row("SELECT state FROM bot_turns WHERE id = ?", [t.id.as_str()], |r| r.get(0))?;
            if ENDED.contains(&state.as_str()) {
                return Ok(None);
            }
            // A turn that leaves cards open parks on them, decided in this write: a yes carries
            // the turn on, so it ends waiting, not failed. A yes it got while it ran and never
            // used carries it on now.
            let (parked, resumed) = if parks { super::parked::parks_on(c, self, &mut promised, &bot, &t.id, &asks)? } else { (None, vec![]) };
            let (state, reason, reason_text, tracking) = match &parked {
                Some(text) => ("done", Some(super::parked::PARKED.to_string()), Some(text.clone()), text.clone()),
                None => (end.state, end.reason.clone(), end.reason_text.clone(), end.tracking.clone()),
            };
            c.execute(
                &format!("UPDATE bot_turns SET state = ?, reason = ?, reason_text = ?, resume_at = NULL, ended_at = ? WHERE id = ? AND state NOT IN ('{}')", ENDED.join("', '")),
                params![state, reason, reason_text, at, t.id],
            )?;
            let mut kept: Vec<Kept> = super::events::turn(c, &mut promised, &s.id, "turn.finished", Some(&t.id))?.into_iter().collect();
            kept.extend(resumed);
            if let Some(r) = &stopped {
                c.execute("UPDATE bot_turns SET report = ? WHERE id = ? AND report IS NULL", params![r, t.id])?;
            }
            if let Some(a) = &agents {
                c.execute("UPDATE bot_turns SET agents = ? WHERE id = ?", params![a, t.id])?;
            }
            // The provider's own questions end with its run.
            kept.extend(super::requests::withdraw_thread(c, &mut promised, &t.id)?);
            // Asked from chat: the report goes back to the thread.
            crate::chatops::bots::queue_report(c, &t.id)?;
            c.execute("UPDATE owner_tokens SET expires_at = ? WHERE turn_id = ? AND (expires_at IS NULL OR expires_at > ?)", params![at + TURN_TOKEN_GRACE_S, t.id, at + TURN_TOKEN_GRACE_S])?;
            // Its real cost (`usage`) replaces what was reserved (§7.4).
            super::limits::release(c, &t.id)?;
            c.execute("DELETE FROM owner_tokens WHERE turn_id IS NOT NULL AND expires_at < ?", [at - 86_400])?;
            if let Some(tc) = &s.tracking {
                kept.extend(edit_tracking(self, c, &mut promised, tc, &tracking)?);
            }
            // A question (§2.1): the person who asked answers it, else whoever started the session.
            // In a chat whose person already said something after it (their next turn waits), that
            // turn goes on in the same conversation: a card would ask again what's already said.
            let went_on = s.subject_kind == "chat"
                && c.query_row(
                    "SELECT EXISTS (SELECT 1 FROM bot_turns n JOIN bot_turns t ON t.id = ? WHERE n.session_id = t.session_id AND n.seq > t.seq AND n.origin = 'chat' AND COALESCE(n.asked_by, '') = COALESCE(t.asked_by, '') AND n.state IN ('queued', 'held'))",
                    [t.id.as_str()],
                    |r| r.get::<_, bool>(0),
                )?;
            // A card of this turn still waiting (make the org, approve the deploy, where it goes) is
            // what it needs: its answer wakes the bot, and a second card would ask again. One it asked
            // for from a change or an issue is in its person's chat.
            let carded = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM bot_requests WHERE state = 'open' AND kind <> 'question' AND (turn_id = ?1 OR substr(key, 1, length(?2)) = ?2))",
                [t.id.clone(), super::manage::asked_by(&t.id)],
                |r| r.get::<_, bool>(0),
            )?;
            if s.subject_kind == "chat" {
                kept.extend(withdraw_questions_behind(c, &mut promised, &t.id)?);
            }
            if end.reason.as_deref() == Some("needs_input") && !went_on && !carded {
                let started_by: String = c.query_row("SELECT started_by FROM bot_sessions WHERE id = ?", [s.id.as_str()], |r| r.get(0))?;
                let who = t.asked_by.clone().filter(|a| !a.starts_with("bot_") && a != super::OPERATOR).unwrap_or(started_by);
                let payload = json!({ "title": format!("@{} needs your answer", bot.handle), "body": end.answer.clone().unwrap_or_default(), "options": [], "data": {} });
                kept.extend(super::requests::open(c, &mut promised, &s.id, Some(&t.id), "question", Some(&who), &payload, None, None, &format!("question:{}", t.id))?);
            }
            if let (Some(answer), Some(repo)) = (&end.answer, &s.repo_id)
                && matches!(s.subject_kind.as_str(), "change" | "work")
            {
                kept.extend(insert_answer(self, c, &mut promised, &bot, &s.subject_kind, &s.subject_id, repo, answer, &format!("answer:{}", t.id))?);
            }
            // Three failures in a row close a work session (§2.2); a chat never closes.
            let last: Vec<String> = c.query("SELECT state FROM bot_turns WHERE session_id = ? ORDER BY seq DESC LIMIT ?", params![s.id, FAILS_CLOSE as i64], |r| r.get(0))?;
            if s.subject_kind != "chat"
                && last.len() == FAILS_CLOSE && last.iter().all(|st| matches!(st.as_str(), "failed" | "refused")) {
                c.execute("UPDATE bot_sessions SET open = 0, ended = 'failed' WHERE id = ? AND open = 1", [s.id.as_str()])?;
                kept.extend(super::requests::withdraw(c, &mut promised, &s.id, None)?);
                c.execute(
                    "UPDATE bot_turns SET state = 'stopped', reason = 'session_failed', reason_text = ?, resume_at = NULL, ended_at = ? WHERE session_id = ? AND state IN ('queued', 'held')",
                    params![format!("The session closed after {FAILS_CLOSE} failed turns in a row."), at, s.id],
                )?;
                kept.extend(super::events::turn(c, &mut promised, &s.id, "session.ended", None)?);
            }
            // A plan's limit (§5.8, 2): the same ask carries on once it resets, if the session is open,
            // in a turn of its own origin (`carry_on`) on the same asker's rights and plan.
            if let Some(l) = &end.carry_on {
                let next = new_id("btn");
                let n = c.execute(
                    "INSERT INTO bot_turns (id, session_id, seq, key, origin, asked_by, principal, attended, message, model, state, reason, reason_text, resume_at, created_at, chat_thread, routine) \
                     SELECT ?, ?, (SELECT MAX(seq) + 1 FROM bot_turns WHERE session_id = ?), ?, ?, asked_by, principal, attended, ?, model, 'queued', ?, ?, ?, ?, chat_thread, routine \
                     FROM bot_turns WHERE id = ? AND EXISTS (SELECT 1 FROM bot_sessions WHERE id = ? AND open = 1) ON CONFLICT (key) DO NOTHING",
                    params![next, s.id, s.id, format!("carry_on:{}", t.id), CARRY_ON_ORIGIN, CARRY_ON, l.reason, l.waiting, l.resume_at, at, t.id, s.id],
                )?;
                if n == 1 {
                    // It carries on what this turn read.
                    crate::mcp_flow::hand_on(c, &t.id, &next)?;
                    kept.extend(super::events::turn(c, &mut promised, &s.id, "turn.queued", Some(&next))?);
                }
            }
            // Bots talking to each other (§5.10): its exchange ends with it, a sender may get its
            // answers, and a stopped sender's receivers stop.
            let moved = super::exchanges::turn_ended(c, &mut promised, &mut kept, &t.id, t.stopped_by.as_deref())?;
            c.execute("UPDATE bot_sessions SET updated_at = ? WHERE id = ?", params![at, s.id])?;
            c.wake("roll_automations");
            c.execute(
                "INSERT INTO bot_inbox (owner_id, bot_id, key, kind, payload, created_at) VALUES (?, ?, ?, 'next', ?, ?) ON CONFLICT (key) DO NOTHING",
                params![bot.owner_id, bot.id, format!("next:{}", t.id), json!({ "session": s.id, "after": t.id }).to_string(), at],
            )?;
            Ok(Some((kept, promised, moved)))
        })?;
        // Its grant on roll's platform ends with it (§5.14).
        super::platform::end(self, &t.id);
        if let Some((kept, mut promised, moved)) = done {
            emit_comments(self, &mut promised, kept);
            super::exchanges::after(self, moved);
            // A chat report, sent at once rather than at the worker's next pass.
            crate::chatops::bots::send_reports(self, &t.id);
            // A routine's run ended (done, failed, or waiting on someone): its routine says so live.
            self.push_routine_of(&t.id);
            self.wake_automations(&bot.owner_id);
            self.push_bot_session(&s.id);
            // A plan's session ended: one waiting for it may start (§6.6, 8).
            if t.credential.as_deref().is_some_and(|c| matches!(parse_json(c, Value::Null)["mode"].as_str(), Some("owner_plan" | "asker_plan"))) {
                self.wake_reason("plan_busy")?;
            }
        }
        Ok(())
    }

    /// One write whose events (`f` promises them) are emitted after it.
    pub(crate) fn in_write(&self, f: impl Fn(&Conn<'_>, &mut Promises) -> code_sql::Result<Vec<Kept>>) -> Result<()> {
        let (kept, mut promised) = self.db.sql().write(|c| {
            let mut p = Promises::default();
            let kept = f(c, &mut p)?;
            Ok::<_, code_sql::Error>((kept, p))
        })?;
        emit_comments(self, &mut promised, kept);
        Ok(())
    }

    /// Hold a turn (§6.6): it waits, saying why on the tracking comment.
    fn hold_turn(&self, t: &TurnRow, s: &SessionRow, reason: &str, text: &str) -> Result<()> {
        self.hold_until(t, s, reason, text, None)
    }

    /// Hold a turn until `resume_at` (Unix seconds), when its text starts "until …" (the words
    /// never hold a clock time: each reader's own comes from `resume_at`).
    fn hold_until(&self, t: &TurnRow, s: &SessionRow, reason: &str, text: &str, resume_at: Option<i64>) -> Result<()> {
        let line = if resume_at.is_some() { format!("Waiting {text}") } else { format!("Waiting: {text}") };
        let (kept, mut promised) = self.db.sql().write(|c| -> code_sql::Result<(Vec<Kept>, Promises)> {
            let mut promised = Promises::default();
            let n = c.execute(
                "UPDATE bot_turns SET state = 'held', reason = ?, reason_text = ?, resume_at = ? WHERE id = ? \
                 AND (state = 'dispatching' OR (state = 'held' AND (COALESCE(reason, '') != ? OR COALESCE(resume_at, 0) != ?)))",
                params![reason, text, resume_at, t.id, reason, resume_at.unwrap_or(0)],
            )?;
            let mut kept: Vec<Kept> = Vec::new();
            if n == 1 {
                kept.extend(super::events::turn(c, &mut promised, &s.id, "turn.held", Some(&t.id))?);
                // Waiting, it's still the conversation's latest: what an earlier turn asked is
                // behind it, as when it ends.
                if s.subject_kind == "chat" {
                    kept.extend(withdraw_questions_behind(c, &mut promised, &t.id)?);
                }
            }
            if let (Some(tc), 1) = (&s.tracking, n) {
                kept.extend(edit_tracking(self, c, &mut promised, tc, &line)?);
            }
            Ok((kept, promised))
        })?;
        if !kept.is_empty() {
            emit_comments(self, &mut promised, kept);
            self.push_bot_session(&s.id);
        }
        Ok(())
    }

    /// The credential step of `bot.prepare` (§3.4, §6.6): [`super::credential::decide`], then
    /// what it means for the turn. The credential is recorded on the turn whatever happens, and
    /// a new one (or a refusal) goes in the audit log with the setting that chose it (§7.7).
    fn credential_for(&self, bot: &BotRow, t: &TurnRow, s: &SessionRow, repo: Option<&RepoRow>) -> Result<Chosen> {
        use super::credential::Decision;
        // A request of this turn past its deadline has expired (§5.6: that's a decline).
        self.in_write(|c, p| super::requests::expire_turn(c, p, &t.id))?;
        let wait = Chosen::Done(StepOutcome::Wait { after: HELD_RETRY });
        match super::credential::decide(self, bot, t, repo)? {
            Decision::Run { credential, home } => {
                self.record_credential(bot, t, Some(&credential), None)?;
                Ok(Chosen::Run(credential, home))
            }
            Decision::Hold { credential, reason, text } => {
                self.record_credential(bot, t, credential.as_ref(), None)?;
                self.hold_turn(t, s, reason, &text)?;
                Ok(wait)
            }
            Decision::Refuse { credential, reason, text, offer } => {
                self.record_credential(bot, t, credential.as_ref(), Some(reason))?;
                if let (Some(endpoint), Some(asker)) = (offer, t.asked_by.as_deref()) {
                    let owner = super::credential::plans_owner(bot, repo);
                    let payload = super::credential::offer_payload(self, owner, &endpoint);
                    self.in_write(|c, p| super::requests::open(c, p, &s.id, Some(&t.id), "credential", Some(asker), &payload, None, None, &format!("offer:{}", t.id)))?;
                }
                Ok(Chosen::Done(match refused(self, t, reason, text) {
                    Ok(o) | Err(o) => o,
                }))
            }
            Decision::Ask { credential, person, asker, asker_has_plan } => {
                self.record_credential(bot, t, Some(&credential), None)?;
                let payload = super::credential::ask_payload(self, bot, t, &asker, asker_has_plan);
                let deadline = super::credential::ask_deadline();
                self.in_write(|c, p| super::requests::open(c, p, &s.id, Some(&t.id), "credential", Some(&person), &payload, Some(deadline), Some("decline"), &format!("credential:{}", t.id)))?;
                let text = format!("asking @{} whether to run this on their plan.", self.owner_name_of(&person));
                self.hold_turn(t, s, "asking", &text)?;
                self.push_bot_session(&s.id);
                Ok(wait)
            }
        }
    }

    /// Record a turn's credential when it's new, and in the audit log (§7.7): ids and setting
    /// names only. `refused`: the turn is refused for this reason.
    fn record_credential(&self, bot: &BotRow, t: &TurnRow, credential: Option<&Value>, refused: Option<&str>) -> Result<()> {
        self.db.sql().write(|c| -> code_sql::Result<()> {
            if let Some(cr) = credential {
                let n = c.execute("UPDATE bot_turns SET credential = ? WHERE id = ? AND (credential IS NULL OR credential != ?)", params![cr.to_string(), t.id, cr.to_string()])?;
                if n == 1 {
                    super::audit(c, &bot.owner_id, Some(&bot.id), super::OPERATOR, "turn.credential", &json!({ "turn": t.id, "mode": cr["mode"], "decided_by": cr["decided_by"] }))?;
                }
            }
            if let Some(reason) = refused {
                super::audit(c, &bot.owner_id, Some(&bot.id), super::OPERATOR, "turn.refused", &json!({ "turn": t.id, "reason": reason }))?;
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Rewrite a session's tracking comment now.
    fn set_tracking(&self, s: &SessionRow, text: &str) -> Result<()> {
        let Some(tc) = &s.tracking else { return Ok(()) };
        let (kept, mut promised) = self.db.sql().write(|c| {
            let mut promised = Promises::default();
            Ok::<_, code_sql::Error>((edit_tracking(self, c, &mut promised, tc, text)?, promised))
        })?;
        if let Some(k) = kept {
            emit_comments(self, &mut promised, vec![k]);
        }
        Ok(())
    }

    /// The caller a turn acts as: the bot within its principal's rights now (§4.1).
    fn turn_caller(&self, bot: &BotRow, t: &TurnRow) -> Result<(Arc<BotCaller>, Caller)> {
        let b = self.bot_caller_with(bot.clone(), Some(t.id.clone()), None)?;
        let caller = Caller::Owner {
            id: bot.owner_id.clone(),
            name: self.owner_name_of(&bot.owner_id),
            token: format!("agent:{}", bot.handle),
            orgs: Default::default(),
            bot: Some(b.clone()),
            repos: Default::default(),
        };
        Ok((b, caller))
    }
}

/// What the credential step left `prepare` to do.
enum Chosen {
    /// Run with this credential, on a member's home when it's their plan.
    Run(Value, Option<(Value, String)>),
    /// The turn waits, or ended.
    Done(StepOutcome),
}

/// How soon a held turn looks again (an answer or a resume wakes it sooner).
const HELD_RETRY: Duration = Duration::from_secs(30);
/// How soon a turn held on its budget looks again (raising the budget wakes it sooner).
const BUDGET_RETRY: Duration = Duration::from_secs(600);

fn refused(code: &Code, t: &TurnRow, reason: &str, text: String) -> Step<StepOutcome> {
    code.end_turn(&t.id, End::said("refused", Some(reason.into()), format!("Can't start: {text}"))).map_err(retry)?;
    Ok(StepOutcome::Done(json!({ "refused": reason })))
}

fn failed(code: &Code, t: &TurnRow, reason: &str, text: String) -> Step<StepOutcome> {
    code.end_turn(&t.id, End::said("failed", Some(reason.into()), format!("Failed: {text}"))).map_err(retry)?;
    Ok(StepOutcome::Done(json!({ "failed": reason })))
}

/// `Report.changed` for what a turn kept on its branch: pushed work stays, unpushed edits on its
/// home don't count (§5.9). `commits`: the bot's own on the branch, among its latest 100.
fn kept_changed(code: &Code, s: &SessionRow, bot_id: &str) -> Value {
    let (Some(branch), Some(repo)) = (&s.branch, &s.repo_id) else { return Value::Null };
    let Some(head) = code.store.get_ref(repo, &code_store::full_ref(branch)).ok().flatten() else {
        return json!({ "branch": branch, "commits": 0, "pushed": false });
    };
    let log = code.store.log(repo, &head, &code_store::LogQuery { limit: 100, ..Default::default() }).unwrap_or_default();
    let commits = log
        .iter()
        .filter(|c| {
            code.db
                .sql()
                .query_row("SELECT 1 FROM bot_written WHERE repo_id = ? AND changeset = ? AND bot_id = ?", params![repo, crate::cs_id(&c.id), bot_id], |_| Ok(()))
                .optional()
                .ok()
                .flatten()
                .is_some()
        })
        .count();
    json!({ "branch": branch, "commits": commits, "pushed": true })
}

fn kept_text(code: &Code, s: &SessionRow, t: &TurnRow) -> String {
    let mut out = String::new();
    let pushed = match (&s.branch, &s.repo_id) {
        (Some(b), Some(repo)) => code.store.get_ref(repo, &code_store::full_ref(b)).ok().flatten().map(|_| b.clone()),
        _ => None,
    };
    match pushed {
        Some(b) => out.push_str(&format!(" Kept: {b} (pushed).")),
        None => out.push_str(" Nothing was pushed."),
    }
    let left: Vec<String> = t.report.as_deref().map(|r| parse_json(r, Value::Null)).and_then(|r| serde_json::from_value(r["left"].clone()).ok()).unwrap_or_default();
    if !left.is_empty() {
        out.push_str(&format!(" Not done: {}.", left.join("; ")));
    }
    out
}

// ── bot.prepare ──

struct Prepare;

#[async_trait::async_trait]
impl StepKind for Prepare {
    fn info(&self) -> StepInfo {
        step_info(PREPARE, "Prepare a bot's turn", "roll's own: check, choose the credential and home, and start the bot's thread", &["machine", "thread", "base"])
    }

    fn check(&self, _owner: &OwnerRef, _config: &Value) -> std::result::Result<(), String> {
        Err(ROLLS_OWN.into())
    }

    fn default_retry(&self) -> Retry {
        Retry { attempts: 5, backoff_s: 15 }
    }

    /// A turn may wait held this long: a home offline, a plan's weekly window (§5.8), a budget.
    fn default_timeout(&self) -> Duration {
        Duration::from_secs(8 * 86_400)
    }

    async fn run(&self, ctx: &mut StepContext) -> StepOutcome {
        let code = ctx.code.clone();
        match prepare(&code, ctx).await {
            Ok(o) | Err(o) => o,
        }
    }

    async fn cleanup(&self, ctx: &mut StepContext, status: RunState) {
        orphaned(&ctx.code, &turn_of(ctx), status);
    }
}

/// A run that ended with its turn still going: the turn fails, visibly.
fn orphaned(code: &Code, turn: &str, status: RunState) {
    let text = match status {
        RunState::Cancelled => "its run was cancelled".to_string(),
        RunState::Succeeded => return,
        _ => "roll couldn't take it to the end (the home kept refusing it, or it ran too long)".to_string(),
    };
    if let Err(e) = code.end_turn(turn, End::said("failed", Some("run_ended".into()), format!("Failed: {text}."))) {
        tracing::warn!(turn, error = %e, "bots: ending an orphaned turn");
    }
}

async fn prepare(code: &Arc<Code>, ctx: &mut StepContext) -> Step<StepOutcome> {
    let turn = turn_of(ctx);
    let Some((t, mut s, bot)) = load(code, &turn).map_err(retry)? else { return Ok(StepOutcome::Done(json!({ "skip": true }))) };
    if !ctx.state().is_object() {
        ctx.set_state(json!({ "turn": t.id }));
    }
    if t.automation_run.is_none() {
        code.db.sql().execute("UPDATE bot_turns SET automation_run = ? WHERE id = ? AND automation_run IS NULL", params![ctx.run().as_str(), t.id]).map_err(retry)?;
    }
    if let (Some(m), Some(th)) = (ctx.state()["machine"].as_str(), ctx.state()["thread"].as_str()) {
        // Started on an earlier attempt that couldn't save its outcome.
        let out = json!({ "machine": m, "thread": th, "base": ctx.state()["base"] });
        ctx.started_thread(&MachineId(m.to_string()), &ThreadId(th.to_string()));
        return Ok(StepOutcome::Done(out));
    }
    match t.state.as_str() {
        "dispatching" | "held" => {}
        "stopping" => {
            code.end_turn(&t.id, End::said("stopped", Some("stopped".into()), stopped_text(code, &s, &t))).map_err(retry)?;
            return Ok(StepOutcome::Done(json!({ "skip": true })));
        }
        _ => return Ok(StepOutcome::Done(json!({ "skip": true }))),
    }
    // Another bot's message that hasn't moved in hours ends, and its sender is told (§5.10).
    if super::exchanges::stalled(code, &t.id) {
        code.end_turn(&t.id, stalled_end(code, &t)).map_err(retry)?;
        return Ok(StepOutcome::Done(json!({ "skip": true })));
    }
    // A continuation after a plan's limit waits until it resets (§5.8, 2).
    let waiting: Option<(String, String, i64)> = code
        .db
        .sql()
        .query_row(
            "SELECT reason, reason_text, resume_at FROM bot_turns WHERE id = ? AND reason IN ('plan_limit', 'pool_limited') AND resume_at > ?",
            params![t.id, now()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(retry)?;
    if let Some((reason, text, resume_at)) = waiting {
        code.hold_until(&t, &s, &reason, &text, Some(resume_at)).map_err(retry)?;
        return Ok(StepOutcome::Wait { after: Duration::from_secs((resume_at - now()).clamp(0, 3600) as u64 + 1) });
    }
    // A chat works in the bot's best repo within its asker's rights now, or in none (§2.1); a
    // routine's turn in its routine's repo, when it names one (§5.12).
    let chat = s.subject_kind == "chat";
    if chat {
        // A routine's turn works in its routine's repo (§5.12), refused when its maker can't reach it.
        let routine_repo: Option<String> = code
            .db
            .sql()
            .query_row("SELECT s.repo_id FROM bot_turns t JOIN bot_schedules s ON s.id = t.routine WHERE t.id = ?", [t.id.as_str()], |r| r.get(0))
            .optional()
            .map_err(retry)?
            .flatten();
        // A turn roll queued for one repo (an import's next turn, §4.6) works there while the bot
        // reaches it; else the best one.
        let wanted: Option<String> = code.db.sql().query_row("SELECT repo_id FROM bot_turns WHERE id = ?", [t.id.as_str()], |r| r.get(0)).optional().map_err(retry)?.flatten();
        let reaches = |id: &str| {
            let repo = code.db.repo_by_id(id).ok().flatten();
            repo.is_some_and(|r| code.bot_caller_with(bot.clone(), None, Some(t.principal.clone())).is_ok_and(|b| b.permission_on(&r).is_some()))
        };
        let r = match (routine_repo, wanted.filter(|w| reaches(w))) {
            (Some(routine_repo), _) => match code.routine_repo(&bot, &(Some(routine_repo), t.principal.clone())) {
                Ok(r) => r.map(|r| r.id),
                Err(Error::Forbidden(why) | Error::NotFound(why)) => return refused(code, &t, "no_access", why),
                Err(e) => return Err(retry(e)),
            },
            (None, Some(w)) => Some(w),
            (None, None) => super::sessions::chat_repo(code, &bot, &t.principal).map_err(retry)?.map(|r| r.id),
        };
        if s.repo_id != r {
            code.db.sql().execute("UPDATE bot_sessions SET repo_id = ? WHERE id = ?", params![r, s.id]).map_err(retry)?;
            s.repo_id = r;
        }
    }
    // 1. Rights, now (§4.1).
    let repo = s.repo_id.as_deref().and_then(|r| code.db.repo_by_id(r).ok().flatten());
    if repo.is_none() && !chat {
        return refused(code, &t, "no_repo", "the repository this is about is gone.".into());
    }
    let (rights, caller) = code.turn_caller(&bot, &t).map_err(retry)?;
    if let Some(repo) = &repo
        && rights.permission_on(repo).is_none()
    {
        let who = code.owner_name_of(&t.principal);
        let granted = code.bot_caller_with(bot.clone(), None, None).map_err(retry)?.permission_on(repo).is_some();
        let fix = if granted {
            format!("@{who} needs access to it first: an admin of {} can give it", repo.owner)
        } else if bot.full_access {
            format!("Full access covers only repositories available to {} and open to its bots", code.owner_name_of(&bot.owner_id))
        } else {
            format!("{} can give @{} access to it in its settings", code.fixer(&bot.owner_id, true), bot.handle)
        };
        return refused(code, &t, "no_access", format!("@{} can't reach {} within @{who}'s rights. {fix}.", bot.handle, repo.full_name()));
    }
    // Work on an issue or a change needs a checkout, which only some agents get (§7.1); a chat goes
    // on without one.
    if !chat
        && !rights.planning_only()
        && let Some(text) = super::checkout::turn_refused(&bot.handle, &ProviderId(bot.provider.clone()), &code.fixer(&bot.owner_id, true))
    {
        return refused(code, &t, "agent_no_checkout", text);
    }
    // An issue that waits for others holds until they're done (§6.6, row 19).
    if !bot.can_lead
        && let Some(text) = super::goals::blocked_text(code, &s.id).map_err(retry)?
    {
        code.hold_turn(&t, &s, "blocked_by", &text).map_err(retry)?;
        return Ok(StepOutcome::Wait { after: HELD_RETRY });
    }
    // 2. The credential (§3.4), every setting read now.
    let (mut credential, member) = match code.credential_for(&bot, &t, &s, repo.as_ref()).map_err(retry)? {
        Chosen::Run(c, member) => (c, member),
        Chosen::Done(o) => return Ok(o),
    };
    // One plan account runs two sessions at once (§6.6, 8).
    if let Some(text) = super::limits::plan_busy(code, &t, &credential).map_err(retry)? {
        code.hold_turn(&t, &s, "plan_busy", &text).map_err(retry)?;
        return Ok(StepOutcome::Wait { after: HELD_RETRY });
    }
    // 3. The home (§6.2): a member's when it runs on their plan.
    let Some(m) = home(code, ctx, &bot, &t, member.as_ref()).await? else {
        let text = match &member {
            Some((_, who)) => format!("@{}'s plan for bots is on a machine that's gone: they can set it up again in Settings → Bots → You.", code.owner_name_of(who)),
            None => format!("@{}'s home machine was removed: {} can choose another.", bot.handle, code.fixer(&bot.owner_id, false)),
        };
        return refused(code, &t, "no_home", text);
    };
    // Unattended work stops at 80% of a plan's window, until it resets (§5.8).
    if let Some((resets, text)) = super::limits::paced(&bot, &t, &credential, &m) {
        code.hold_until(&t, &s, "plan_paced", &text, Some(resets)).map_err(retry)?;
        let left = (resets - now()).max(0) as u64;
        return Ok(StepOutcome::Wait { after: Duration::from_secs(left.min(3600) + 1) });
    }
    if m.sandbox.is_none() && !code.agents.online(&m.id) {
        code.hold_turn(&t, &s, "home_offline", &format!("@{}'s home, {}, is offline. The turn starts when it's back.", bot.handle, m.name)).map_err(retry)?;
        return Ok(StepOutcome::Wait { after: Duration::from_secs(30) });
    }
    // The last turn ended at its report while its run was still winding down: the conversation
    // goes on once that run is over (the home refuses a second run on a busy thread).
    if winding_down(code, &s, &m).map_err(retry)? {
        return Ok(StepOutcome::Wait { after: Duration::from_secs(1) });
    }
    // A sandbox home whose daemon hasn't said hello yet (just made for the bot, or asleep since):
    // started now, and the turn waits for its hello. Its seal key comes from that hello, and the
    // pool's and the gateway's keys below are sealed to it, so nothing else would ever start it.
    if m.sandbox.is_some() && m.info.as_ref().is_none_or(|i| i.seal_key.is_none()) {
        code.hold_turn(&t, &s, "home_starting", &format!("Starting @{}'s sandbox, {}. The turn starts once it's up.", bot.handle, m.name)).map_err(retry)?;
        if let Err(why) = code.wake_for_stream(&m).await {
            code.hold_turn(&t, &s, "home_offline", &format!("@{}'s sandbox, {}, didn't start: {why}. It tries again shortly.", bot.handle, m.name)).map_err(retry)?;
            return Ok(StepOutcome::Wait { after: Duration::from_secs(30) });
        }
        return Ok(StepOutcome::Wait { after: Duration::from_secs(1) });
    }
    // On the org's pool (§6.3): its host now, its accounts, its live turns, and a client key
    // sealed to this home; or the pool's key when every account is limited and it falls back.
    let mut pool = None;
    if credential["mode"] == "pool" {
        let pool_owner = super::credential::plans_owner(&bot, repo.as_ref());
        match super::pool::dispatch(code, pool_owner, &t.id, &m).await.map_err(retry)? {
            super::pool::OnPool::Run(p) => pool = Some(p),
            super::pool::OnPool::Fallback(endpoint) => {
                credential = super::credential::pool_fallback(code, &bot, &endpoint);
                code.record_credential(&bot, &t, Some(&credential), None).map_err(retry)?;
            }
            super::pool::OnPool::Hold { reason, text, after } => {
                code.hold_turn(&t, &s, reason, &text).map_err(retry)?;
                return Ok(StepOutcome::Wait { after });
            }
        }
    }
    // Caps (§7.5), then money on a key or the gateway reserved in the write that checks the
    // budgets (§7.4): before anything is issued for the turn. The gateway's own count of the bot's
    // month goes in with roll's.
    if let Some(text) = super::limits::cap(code, &bot, &t).map_err(retry)? {
        return refused(code, &t, "cap", text);
    }
    let on_gateway = credential["mode"] == "gateway";
    let gateway_month = if on_gateway { super::gateway::month_usd(code, &bot).await } else { None };
    if let Some(text) = super::limits::reserve(code, &bot, &t, &credential, gateway_month).map_err(retry)? {
        code.hold_turn(&t, &s, "budget", &text).map_err(retry)?;
        return Ok(StepOutcome::Wait { after: BUDGET_RETRY });
    }
    // On the owner's model gateway (§6.1): a member who asked runs it under the members' limits
    // and in their own day.
    let mut gateway_person = None;
    if on_gateway {
        let person = super::gateway::limited_asker(code, &bot, &t).map_err(retry)?;
        if let Some(p) = &person
            && let Some((reason, text)) = super::gateway::over_member_limits(code, &bot, p).await.map_err(retry)?
        {
            return refused(code, &t, reason, text);
        }
        gateway_person = Some(person.unwrap_or_default());
    }
    // roll's platform for the turn (docs/code/bots.md §5.14), decided before its prompt says so.
    let mut platform = super::platform::plan(code, &bot, &t, rights.planning_only(), repo.as_ref()).map_err(retry)?;
    // What it uses that its home's roll may be too old for ("An older home"): its own sandbox
    // moves to the current image first; anywhere else it runs without, and says so.
    // `full_access` is decided below, once the turn's `untrusted` is written; an attended chat on
    // its own sandbox may get it, and that's enough to bring the sandbox up to date for.
    let own_box = super::own_sandbox(code, &bot.id, &m).map_err(retry)?;
    let wants_full = t.attended && chat && own_box;
    let lacking = super::home_update::missing(&m, &super::home_update::needs(platform.is_some(), wants_full, code.full_access_enabled(), own_box && !t.attended));
    let mut outdated = None;
    if !lacking.is_empty() {
        let mut st = ctx.state().clone();
        let on = super::home_update::bring_up(code, &bot, &m, &lacking, &mut st).await.map_err(retry)?;
        ctx.set_state(st);
        match on {
            super::home_update::OnHome::Hold { text, after } => {
                code.hold_turn(&t, &s, "home_updating", &text).map_err(retry)?;
                return Ok(StepOutcome::Wait { after });
            }
            super::home_update::OnHome::Again(after) => return Ok(StepOutcome::Wait { after }),
            super::home_update::OnHome::Without(line) => {
                if lacking.contains(&agent_proto::feature::BOT_MORE_MCP) {
                    platform = None;
                }
                outdated = Some(line);
            }
        }
    }
    let no_full = !super::home_update::takes_full_access(&m);
    // 4. Planning a goal gets no checkout. A manager in a person's chat works like any other bot.
    // An agent that can't leave the checkout's own settings and hooks out gets none either (§7.1).
    let mut checkout = repo.as_ref().filter(|_| !rights.planning_only() && ProviderId(bot.provider.clone()).leaves_checkout_config());
    let project = match checkout {
        None => None,
        Some(r) => match project_on(code, ctx, &m, r, &caller, &t).await? {
            HomeProject::Ready(p) => Some(p),
            HomeProject::Waiting => return Ok(StepOutcome::Wait { after: Duration::from_secs(2) }),
            // A conversation still works through the API if the home can't take a checkout.
            HomeProject::Unavailable(_) if chat => {
                checkout = None;
                None
            }
            HomeProject::Unavailable(reason) => return failed(code, &t, "clone_failed", reason),
        },
    };
    // On the gateway: its host now, an account for the bot's provider, and the bot's key for its
    // asker on this home. Last of what may wait: a new key comes sealed once, and a wait after it
    // would start the turn with a key its home was never given.
    let mut gateway = None;
    if let Some(person) = &gateway_person {
        match super::gateway::dispatch(code, &bot, &t.id, &m, person).await.map_err(retry)? {
            super::gateway::OnGateway::Run(g) => gateway = Some(g),
            super::gateway::OnGateway::Hold { reason, text, after } => {
                code.hold_turn(&t, &s, reason, &text).map_err(retry)?;
                return Ok(StepOutcome::Wait { after });
            }
            super::gateway::OnGateway::Again(after) => return Ok(StepOutcome::Wait { after }),
        }
    }
    release(code, &t).map_err(retry)?;
    // The conversation goes on where the last turn left it, or starts again, with a recap of the
    // chat when it couldn't go on (a new home, provider or repo, the thread gone).
    // (Read once, and first: a fresh start that comes from here on is the next turn's.)
    let since = fresh_after(code, &s.id).map_err(retry)?;
    let continuing = continuing_thread(code, &s, &bot, &m, project.as_ref()).map_err(retry)?;
    // 5. The branch: the session's, the change's when the bot may push it, else its own. A chat's
    // new conversation gets one of its own (`…-<turn>`): the last one's worktree keeps its branch.
    // A person's bot in an org's repo is masked there: its branch carries its id, not its handle.
    let who = checkout.as_ref().map_or_else(|| bot.handle.clone(), |r| super::assistant::branch_who(&bot, &r.owner_id));
    let own = format!("bot/{who}/{}", s.id.trim_start_matches("bss_").chars().take(8).collect::<String>());
    // A planning turn and a chat with no repo had none (an empty one).
    let branch = match (checkout, s.branch.as_deref()) {
        (None, _) => String::new(),
        (Some(_), Some(_)) if s.subject_kind == "chat" && continuing.is_none() => format!("{own}-{}", t.id.trim_start_matches("btn_").chars().take(8).collect::<String>()),
        (Some(_), Some(b)) if !b.is_empty() => b.to_string(),
        (Some(repo), _) => {
            let change = (s.subject_kind == "change").then(|| code.db.change(&s.subject_id).ok().flatten()).flatten();
            match change.filter(|c| c.trusted && !c.outside).and_then(|c| c.branch).filter(|b| rights.may_push(code, repo, &code_store::full_ref(b))) {
                Some(b) => b,
                None => own,
            }
        }
    };
    // 6. The prompt.
    let owner_name = code.owner_name_of(&bot.owner_id);
    // A scheduled ask's words are its maker's (they still manage the bot: `schedules`), not data,
    // unless a token that had read outside text made or changed it: then they're data on every
    // run, until a person saves it in their session (docs/mcp.md, "Hand-offs carry the marks").
    let scheduled = t.origin == "schedule";
    let maker_says = scheduled && !crate::mcp_flow::keeps_untrusted(code, &t.id).map_err(retry)?;
    let asked_by = match t.asked_by.as_deref() {
        _ if scheduled => Some(code.owner_name_of(&t.principal)),
        Some(a) if a.starts_with("bot_") => Some(bot_by_id(code.db.sql(), a).ok().flatten().map_or_else(|| a.to_string(), |b| b.handle)),
        a => a.map(|a| code.owner_name_of(a)),
    };
    let recap = match &continuing {
        None if s.subject_kind == "chat" => recap_of(code, &s, &t).map_err(retry)?,
        _ => None,
    };
    let chat_with = (s.subject_kind == "chat").then(|| code.owner_name_of(&s.subject_id));
    // A short reply like "the second one" needs its question even when a provider lost its
    // conversation. Keep the person's own message intact, and respect Start fresh.
    let question = match (&chat_with, &t.answer_to) {
        (Some(_), Some(id)) => answered_question(code, &s.id, id).map_err(retry)?,
        _ => None,
    };
    // Agents it may start on its home (docs/code/bots.md, "Agents a bot starts"): the owner's
    // setting, read now. A turn with no checkout starts none.
    let agents = if checkout.is_none() { 0 } else { super::credential::owner_settings(code.db.sql(), &bot.owner_id).map_err(retry)?.agents_per_turn.clamp(0, super::credential::AGENTS_MAX) };
    let renewed = super::home_update::renewed(code, &bot, &t, &m).map_err(retry)?;
    let ask = super::prompt::Ask {
        agents,
        renewed,
        platform: platform.as_ref(),
        outdated: outdated.as_deref(),
        rights: &rights,
        bot: &bot,
        chat_with: chat_with.as_deref(),
        question: question.as_deref(),
        recap: recap.as_deref(),
        owner: &owner_name,
        session: &s.id,
        turn: &t.id,
        kind: &s.subject_kind,
        subject_id: &s.subject_id,
        repo: repo.as_ref(),
        branch: &branch,
        asked_by,
        message: &t.message,
        // A carry-on's words are roll's own, and so is the turn that brings a bot its answers.
        message_untrusted: !t.attended && !maker_says && t.origin != CARRY_ON_ORIGIN && t.origin != super::exchanges::REPLIES_ORIGIN,
        origin: &t.origin,
        resumed: t.resumes,
        relayed: (t.origin == super::exchanges::EXCHANGE_ORIGIN).then(|| super::exchanges::relayed(code, &t.id)).flatten(),
    };
    let (prompt, loaded, held) = super::prompt::build(code, &ask).await.map_err(retry)?;
    // What the turn holds (bots.md §7.8; of its conversation nothing from before a fresh start),
    // before its token exists, so a `remember` never finds it
    // unknown: its own prompt's, or an earlier turn's of the session its conversation goes on from
    // (or recaps). Once untrusted, it stays so.
    let inherits = continuing.is_some() || recap.is_some();
    code.db
        .sql()
        .execute(
            "UPDATE bot_turns SET untrusted = CASE WHEN ?1 = 1 OR COALESCE(untrusted, 0) = 1 OR (?2 = 1 AND EXISTS (SELECT 1 FROM bot_turns e WHERE e.session_id = ?3 \
             AND e.id <> ?4 AND e.seq > ?5 AND e.started_at IS NOT NULL AND COALESCE(e.untrusted, 1) = 1)) THEN 1 ELSE 0 END WHERE id = ?4",
            params![held.is_some() as i64, inherits as i64, s.id, t.id, since],
        )
        .map_err(retry)?;
    // What of an outsider's its conversation has read already goes on with it.
    if inherits {
        code.db
            .sql()
            .execute(
                "UPDATE bot_turns SET read_outside = (SELECT MIN(e.read_outside) FROM bot_turns e WHERE e.session_id = ? AND e.id <> ? AND e.seq > ?) WHERE id = ? AND read_outside IS NULL",
                params![s.id, t.id, since, t.id],
            )
            .map_err(retry)?;
    }
    // A chat from before full access went on: it says once that a fresh one runs in it.
    if code.full_access_enabled() && inherits && s.subject_kind == "chat" {
        super::lower::fresh_note(code, &t.id, &s.id).map_err(retry)?;
    }
    // 7. The turn's token: the bot's API and MCP credential, until its end plus the grace. It
    // starts with the flow guard's marks of what the turn holds (docs/mcp.md, "Flow guard"):
    // `untrusted` when the turn is, `private` for teammates' replies (transcripts, as
    // `teammate_replies` answers them), what the requests that started it handed it, and the
    // marks of the turns it goes on from. A summoned bot that reads a private repo is held then.
    let token_until = now() + TURN_MAX.as_secs() as i64 + TURN_TOKEN_GRACE_S;
    let token = code.mint_turn_token(&t.id, token_until).map_err(retry)?;
    let untrusted = match held {
        Some(what) => Some(format!("the turn's prompt: {what}")),
        None => {
            let marked: i64 = code.db.sql().query_row("SELECT COALESCE(untrusted, 1) FROM bot_turns WHERE id = ?", [t.id.as_str()], |r| r.get(0)).map_err(retry)?;
            (marked == 1).then(|| super::outside::CONVERSATION.to_string())
        }
    };
    let replies = (t.origin == super::exchanges::REPLIES_ORIGIN).then_some("the turn's prompt: teammates' replies");
    crate::mcp_flow::start_turn(code, &token, &t.id, &s.id, untrusted.as_deref(), replies, inherits.then_some(since)).map_err(retry)?;
    // Its grant on roll's platform, with the token's marks (§5.14). Never a child's (§5.13).
    let more_mcp: Vec<BotMcp> = match &platform {
        Some(p) => super::platform::start(code, p, &bot, &t, &token, token_until).await.into_iter().collect(),
        None => Vec::new(),
    };
    let base = continuing.as_deref().map_or(0, |th| runs_of(code, &m.id, th).iter().map(|r| r.ordinal).max().unwrap_or(0));
    let title = match crate::bots::api::subject_of(code, &s.subject_kind, &s.subject_id).ok().flatten() {
        Some((r, v)) => format!("@{} on {}#{}", bot.handle, r.full_name(), v["number"]),
        None if s.subject_kind == "chat" => format!("@{} with @{}", bot.handle, code.owner_name_of(&s.subject_id)),
        None => format!("@{} in {}", bot.handle, repo.as_ref().map_or_else(String::new, |r| r.full_name())),
    };
    let api = code.config.api_url.trim_end_matches('/');
    let gateway_client = gateway.as_ref().map(|g| g.client.clone());
    // A trusted turn on its own sandbox: its thread, and the agents it starts, never stop to ask
    // before a command (docs/code/bots.md, "Its own sandbox"); anything else, auto_edit. After the
    // turn's `untrusted` is written above.
    // A home that can't take it (`no_full`) never gets it.
    // A thread a lowered turn ran stays lowered on its daemon, whatever this says.
    // Only on a provider whose own web tools its daemon turns off (`ProviderId::turns_web_off`).
    let full_access = !no_full && agent_proto::ProviderId(bot.provider.clone()).turns_web_off() && crate::agents::policy::may_start_full(code, &caller, Some(&token), &m).map_err(retry)?;
    if full_access {
        // Before the thread can run so: outside text it reads waits for `bot.lower` (`bots::lower`).
        super::lower::may_run_full(code, &t.id, &m.id).map_err(retry)?;
    }
    let cmd = Command::BotStart {
        project,
        provider: ProviderId(bot.provider.clone()),
        model: t.model.clone().or(bot.model.clone()),
        effort: bot.effort.clone(),
        title,
        prompt,
        thread: continuing.map(ThreadId),
        branch: branch.clone(),
        mcp: Box::new(BotMcp { name: "roll".into(), url: format!("{api}/v1/code/mcp"), headers: BTreeMap::from([("Authorization".to_string(), format!("Bearer {token}"))]) }),
        more_mcp,
        isolated: true,
        pool,
        gateway: gateway.map(Box::new),
        // No checkout: the daemon's `lead` turn (an empty directory of its own, no agents).
        lead: checkout.is_none(),
        agents: agents as u8,
        // A person's chat is theirs alone, and so are the agents it starts; so is anything a
        // person's own bot does that isn't public (§4.7: on an org's pool host, its thread would
        // otherwise be in the org's mirror).
        private_to: if s.subject_kind == "chat" {
            Some(s.subject_id.clone())
        } else {
            (bot.personal() && bot.visibility != "public").then(|| bot.owner_id.clone())
        },
        runtime_mode: full_access.then_some(agent_proto::RuntimeMode::FullAccess),
        // The turn its threads are (`bot.lower` reaches them): sent only lowering turns.
        turn: code.full_access_enabled().then(|| t.id.clone()),
        // On its own sandbox its commands never wait for a yes: whatever isn't full access (a
        // routine's turn, one that read outside text) runs them sealed ("Sealed commands").
        sealed: own_box,
        unattended: !t.attended,
    };
    let grant = match crate::agents::grant_for(code, &caller, &m, &cmd).await {
        Ok(g) => g.filter(|(_, r)| checkout.is_some_and(|repo| r.id == repo.id)).map(|(grant, _)| grant),
        Err(e) => return failed(code, &t, "home_refused", e.to_string()),
    };
    let thread = match code.machine_command(&m, format!("bot_{}", t.id), "roll".into(), cmd, grant).await {
        Reply::Created { id } => id,
        // The gateway's keys it dropped to make room for this one are revoked.
        Reply::BotStarted { id, dropped } => {
            super::gateway::dropped(code, &bot.owner_id, &m.id, &dropped);
            id
        }
        Reply::Error(e) if matches!(e.code, ErrorCode::MachineOffline | ErrorCode::Timeout | ErrorCode::Internal) => return Err(StepOutcome::Retry(e.message)),
        // The home no longer has the bot's key on the gateway, or can't open it: it's revoked, and
        // the next try issues another.
        Reply::Error(e) if e.code == ErrorCode::KeyGone && gateway_client.is_some() => {
            super::gateway::forget_key(code, &bot, &m.id, gateway_client.as_deref().unwrap_or_default()).map_err(retry)?;
            return Err(StepOutcome::Retry(e.message));
        }
        Reply::Error(e) => return failed(code, &t, "home_refused", format!("@{}'s home refused the turn: {}", bot.handle, e.message)),
        _ => return failed(code, &t, "home_refused", "the home didn't answer with a thread.".into()),
    };
    // 8. Running.
    let home = json!({ "kind": if m.sandbox.is_some() { "sandbox" } else { "machine" }, "id": m.id, "label": m.name });
    let (kept, mut promised) = code
        .db
        .sql()
        .write(|c| -> code_sql::Result<(Vec<Kept>, Promises)> {
            let mut promised = Promises::default();
            let at = now();
            let starting: bool = c.query_row("SELECT state IN ('dispatching', 'held') FROM bot_turns WHERE id = ?", [t.id.as_str()], |r| r.get(0))?;
            c.execute(
                "UPDATE bot_turns SET state = CASE WHEN state IN ('dispatching', 'held') THEN 'running' ELSE state END, reason = NULL, reason_text = NULL, started_at = COALESCE(started_at, ?), \
                 credential = ?, home = ?, thread_id = ?, loaded = ?, model = COALESCE(model, ?) WHERE id = ?",
                params![at, credential.to_string(), home.to_string(), thread, loaded.to_string(), bot.model, t.id],
            )?;
            c.execute("UPDATE bot_sessions SET machine_id = ?, thread_id = ?, branch = ?, updated_at = ? WHERE id = ?", params![m.id, thread, branch, at, s.id])?;
            let mut kept: Vec<Kept> = Vec::new();
            if starting {
                kept.extend(super::events::turn(c, &mut promised, &s.id, "turn.started", Some(&t.id))?);
                // A person's own bot working in an org's repo: a row in the org's audit log, never
                // what it was asked (§4.7).
                if let Some(r) = repo.as_ref() {
                    let detail = json!({ "repo": r.full_name(), "subject": s.subject_kind, "turn": t.id });
                    super::assistant::audit_in(c, &bot, &r.owner_id, &t.principal, "turn", &detail)?;
                }
            }
            if let Some(tc) = &s.tracking {
                kept.extend(edit_tracking(code, c, &mut promised, tc, "Thinking…")?);
            }
            Ok((kept, promised))
        })
        .map_err(retry)?;
    emit_comments(code, &mut promised, kept);
    code.push_bot_session(&s.id);
    ctx.started_thread(&MachineId(m.id.clone()), &ThreadId(thread.clone()));
    let out = json!({ "machine": m.id, "thread": thread, "base": base });
    let mut st = ctx.state().clone();
    for k in ["machine", "thread", "base"] {
        st[k] = out[k].clone();
    }
    ctx.set_state(st);
    Ok(StepOutcome::Done(out))
}

/// After a chat's latest fresh start: the seq of the newest turn that had started then (0: none).
fn fresh_after(code: &Code, session: &str) -> code_sql::Result<i64> {
    let fresh: Option<String> = code.db.sql().query_row("SELECT fresh FROM bot_sessions WHERE id = ?", [session], |r| r.get(0)).optional()?;
    Ok(fresh.map(|f| parse_json(&f, json!([]))).and_then(|l| l.as_array().and_then(|l| l.last()).and_then(|m| m["after"].as_i64())).unwrap_or(0))
}

/// The session's thread on `m`, when this turn goes on in its conversation: the thread is still
/// there with the bot's provider and the repo's project (no checkout, for a turn with none), and
/// no fresh start came after the last turn that ran on it. `None`: the turn starts a new
/// conversation.
fn continuing_thread(code: &Code, s: &SessionRow, bot: &BotRow, m: &MachineRow, project: Option<&ProjectId>) -> code_sql::Result<Option<String>> {
    let Some(thread) = s.thread_id.clone().filter(|_| s.machine_id.as_deref() == Some(m.id.as_str())) else { return Ok(None) };
    let Some((machine, th)) = crate::agents::store::thread_of(code.db.sql(), &m.owner_id, &thread)? else { return Ok(None) };
    // A turn with no checkout doesn't go on in a thread that had one (a chat whose repo went).
    if machine != m.id || th.provider.0 != bot.provider || project.map_or(th.worktree.is_some(), |p| *p != th.project) {
        return Ok(None);
    }
    let last_ran: i64 = code.db.sql().query_row("SELECT COALESCE(MAX(seq), 0) FROM bot_turns WHERE session_id = ? AND thread_id = ?", params![s.id, thread], |r| r.get(0))?;
    Ok((last_ran > fresh_after(code, &s.id)?).then_some(thread))
}

/// Whether the session's thread on `m` still runs a turn that already ended at its report (§7.6):
/// for at most [`SETTLE_MAX_S`] after that turn ended, after which the home says what it says.
fn winding_down(code: &Code, s: &SessionRow, m: &MachineRow) -> code_sql::Result<bool> {
    let Some(thread) = s.thread_id.as_deref().filter(|_| s.machine_id.as_deref() == Some(m.id.as_str())) else { return Ok(false) };
    let Some((machine, th)) = crate::agents::store::thread_of(code.db.sql(), &m.owner_id, thread)? else { return Ok(false) };
    if machine != m.id || !th.status.is_busy() && th.active_run.is_none() {
        return Ok(false);
    }
    let ended: Option<i64> = code.db.sql().query_row(
        "SELECT MAX(ended_at) FROM bot_turns WHERE session_id = ? AND thread_id = ? AND report IS NOT NULL",
        params![s.id, thread],
        |r| r.get(0),
    )?;
    Ok(ended.is_some_and(|at| now() - at < SETTLE_MAX_S))
}

/// The exchanges a chat's recap carries, at most, and how much of each side.
const RECAP_TURNS: i64 = 6;
const RECAP_ASKED: usize = 500;
const RECAP_ANSWER: usize = 1500;

fn answered_question(code: &Code, session: &str, request: &str) -> code_sql::Result<Option<String>> {
    let payload: Option<String> = code
        .db
        .sql()
        .query_row(
            "SELECT q.payload FROM bot_requests q JOIN bot_turns t ON t.id = q.turn_id AND t.session_id = q.session_id \
         WHERE q.id = ? AND q.session_id = ? AND q.kind = 'question' AND q.state = 'answered' AND t.seq > ?",
            params![request, session, fresh_after(code, session)?],
            |r| r.get(0),
        )
        .optional()?;
    Ok(payload.and_then(|p| parse_json(&p, Value::Null)["body"].as_str().map(|q| q.chars().take(RECAP_ANSWER).collect())))
}

/// What a chat's new conversation is told of the one it can't go on in (§2.1): the chat's last
/// exchanges since its latest fresh start, oldest first and bounded. `None` with nothing to tell.
fn recap_of(code: &Code, s: &SessionRow, t: &TurnRow) -> code_sql::Result<Option<String>> {
    let rows: Vec<(String, Option<String>, String, Option<String>)> = code.db.sql().query(
        "SELECT origin, asked_by, message, report FROM bot_turns WHERE session_id = ? AND seq > ? AND seq < (SELECT seq FROM bot_turns WHERE id = ?) \
         AND state IN ('done', 'failed', 'stopped') ORDER BY seq DESC LIMIT ?",
        params![s.id, fresh_after(code, &s.id)?, t.id, RECAP_TURNS],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let cut = |text: &str, max: usize| if text.chars().count() <= max { text.trim().to_string() } else { format!("{}…", text.chars().take(max).collect::<String>().trim_end()) };
    let lines: Vec<String> = rows
        .into_iter()
        .rev()
        .map(|(origin, asked_by, message, report)| {
            // A goal's progress, told here with no turn of the model's (§5.11).
            if origin == super::goals::PROGRESS_ORIGIN {
                return format!("roll told them, from you:\n{}", cut(&message, RECAP_ANSWER));
            }
            let who = match asked_by.as_deref() {
                Some(a) if origin != CARRY_ON_ORIGIN && !a.starts_with("bot_") => format!("@{}", code.owner_name_of(a)),
                _ if origin == "schedule" => "A scheduled ask".to_string(),
                _ => "roll".to_string(),
            };
            let answer = report.as_deref().map(|r| parse_json(r, Value::Null)).and_then(|r| r["summary"].as_str().map(str::to_string)).filter(|a| !a.trim().is_empty());
            let answered = answer.map_or_else(|| "(no answer: the turn stopped or failed first)".to_string(), |a| cut(&a, RECAP_ANSWER));
            format!("{who} said:\n{}\n\nYou answered:\n{answered}", cut(&message, RECAP_ASKED))
        })
        .collect();
    Ok((!lines.is_empty()).then(|| lines.join("\n\n---\n\n")))
}

/// The bot's home machine: its machine, or its sandbox (made the first time and kept in the
/// bot's `home`). `None` when its machine was removed.
async fn home(code: &Code, ctx: &mut StepContext, bot: &BotRow, t: &TurnRow, member: Option<&(Value, String)>) -> Step<Option<MachineRow>> {
    if let Some((h, who)) = member {
        let id = h["id"].as_str().unwrap_or_default();
        return crate::agents::store::machine(code.db.sql(), id).map(|m| m.filter(|m| &m.owner_id == who && !m.revoked)).map_err(retry);
    }
    let h = parse_json(&bot.home, json!({}));
    let machine = |id: &str| crate::agents::store::machine(code.db.sql(), id).map(|m| m.filter(|m| m.owner_id == bot.owner_id && !m.revoked)).map_err(retry);
    match h["kind"].as_str() {
        Some("machine") => machine(h["id"].as_str().unwrap_or_default()),
        // Whichever machine has the role now (docs/code/agents.md, "Roles"), read every turn.
        Some("role") => {
            let role = agent_proto::MachineRole::from(h["role"].as_str().unwrap_or("management").to_string());
            match crate::agents::roles::pick(code, &bot.owner_id, &role).map_err(retry)? {
                Some(m) => Ok(Some(m)),
                None => {
                    let text = format!("@{}'s home is the {} machine, and no machine has that role now: {} can give one the role, or the bot another home.", bot.handle, role.as_str(), code.fixer(&bot.owner_id, false));
                    Err(refused(code, t, "no_home", text).unwrap_or_else(|o| o))
                }
            }
        }
        _ => {
            // Only a sandbox its own turns made is the bot's, never one that merely has its name (a
            // person's, holding their secrets): "Its own sandbox".
            // (With full access on; off, the bot's sandbox is the one named for it, as it always was.)
            let on = code.full_access_enabled();
            let rows: Vec<(String, i64)> = if on {
                code.db.sql().query("SELECT sandbox_id, created_at FROM bot_sandboxes WHERE bot_id = ?", [bot.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?))).map_err(retry)?
            } else {
                Vec::new()
            };
            // A sandbox this bot's turn was about to make (written before it asked: `pending:<nonce>`)
            // that an interrupted attempt made after all.
            let pending: Vec<(String, i64)> = rows.iter().filter_map(|(id, at)| id.strip_prefix(PENDING).map(|n| (n.to_string(), *at))).collect();
            let mut mine: Vec<String> = rows.into_iter().map(|(id, _)| id).filter(|id| !id.starts_with(PENDING)).collect();
            let ours = h["sandbox"].as_str().is_some_and(|s| mine.iter().any(|m| m == s));
            let current = match h["machine"].as_str() {
                Some(m) => machine(m)?,
                None => None,
            };
            // Its own, but one whose agents run as the daemon's own user (its daemon said so: an
            // older sandbox, never two users): full access there could reach the daemon's data. It
            // moves only where a sandbox made now is two users (`SandboxBackend::two_users`): one on
            // an image that can't would be one user again, every turn.
            let fresh_two_users = on
                && match &code.sandboxes.backend {
                    Some(b) => b.two_users().await,
                    None => false,
                };
            // A machine whose daemon said it runs agents as itself (one that hasn't said yet may be
            // starting).
            let said_one_user = |m: &MachineRow| m.info.as_ref().is_some_and(|i| !i.has(agent_proto::feature::ISOLATED));
            let one_user = fresh_two_users && ours && current.as_ref().is_some_and(said_one_user);
            if one_user {
                mine.retain(|m| h["sandbox"] != m.as_str());
            }
            // A home sandbox roll has no record of the bot making (from before roll kept one), or a
            // one-user one, moves only for full access: with it off (`Config::bots_full_access`),
            // nothing about a live bot's home changes.
            let moves = on && h["sandbox"].is_string() && (!ours || one_user);
            if !moves && let Some(m) = current {
                return Ok(Some(m));
            }
            // It moves: to a new sandbox of its own, the old one left as it is.
            let old = h["sandbox"].as_str().filter(|_| moves).map(str::to_string);
            if code.sandboxes.backend.is_none() {
                let text = format!("@{}'s home is a sandbox, and this server has none: {} can give it a machine as its home.", bot.handle, code.fixer(&bot.owner_id, false));
                return Err(refused(code, t, "no_home", text).unwrap_or_else(|o| o));
            }
            let size = h["size"].as_str();
            let mut name = format!("bot-{}", bot.handle);
            let base = format!("/v1/code/agents/{}/sandboxes", ctx.owner().name);
            let list = ctx.api(Method::GET, &base, None).await;
            let live = |s: &&Value| s["status"] != "deleting";
            let sandboxes: Vec<Value> = list.body["sandboxes"].as_array().cloned().unwrap_or_default();
            // Another of its own it can go back to: never a one-user one where a new one would be two.
            let usable = |s: &&Value| -> bool {
                !fresh_two_users
                    || s["machine"].as_str().is_none_or(|mid| !crate::agents::store::machine(code.db.sql(), mid).ok().flatten().is_some_and(|m| said_one_user(&m)))
            };
            let (existing, mut created) = if on {
                match sandboxes.iter().filter(live).filter(usable).find(|s| s["id"].as_str().is_some_and(|id| mine.iter().any(|m| m == id))) {
                    Some(s) => (Some(s.clone()), false),
                    // One it was making when it was interrupted: the sandbox that carries the nonce
                    // it wrote before asking (roll's record alone, never shown).
                    None => {
                        let mut made = None;
                        for (nonce, _) in &pending {
                            if let Some((id, _)) = crate::agents::sandbox::store::by_nonce(code.db.sql(), &bot.owner_id, nonce).map_err(retry)? {
                                made = sandboxes.iter().filter(live).find(|s| s["id"] == id.as_str()).cloned();
                                if made.is_some() {
                                    break;
                                }
                            }
                        }
                        (made, true)
                    }
                }
            } else {
                // Off: the sandbox named for it, as it always was.
                (sandboxes.iter().filter(live).find(|s| s["name"] == name.as_str()).cloned(), false)
            };
            let created_now = existing.is_none();
            if on && existing.is_none() && sandboxes.iter().filter(live).any(|s| s["name"] == name.as_str()) {
                name = format!("bot-{}-{}", bot.handle, t.id.chars().rev().take(6).collect::<String>());
            }
            // Written before it's asked for, so a retry after a crash finds the one it made.
            let nonce = (existing.is_none() && on).then(|| crate::agents::api::random_hex(16));
            if let Some(n) = &nonce {
                code.db
                    .sql()
                    .execute("INSERT INTO bot_sandboxes (sandbox_id, bot_id, created_at) VALUES (?, ?, ?) ON CONFLICT (sandbox_id) DO NOTHING", params![format!("{PENDING}{n}"), bot.id, now()])
                    .map_err(retry)?;
            }
            created |= created_now;
            let made = match existing {
                Some(s) => s,
                None => {
                    let headers: Vec<(&'static str, String)> = nonce.iter().map(|n| (crate::agents::sandbox::api::NONCE_HEADER, n.clone())).collect();
                    let a = ctx.api_with(Method::POST, &base, Some(json!({ "name": name, "size": size })), &headers).await;
                    if !a.ok() {
                        if a.transient() {
                            return Err(StepOutcome::Retry(a.error()));
                        }
                        let text = format!("@{}'s sandbox couldn't be made: {}", bot.handle, a.error());
                        return Err(refused(code, t, "no_home", text).unwrap_or_else(|o| o));
                    }
                    a.body["sandbox"].clone()
                }
            };
            let (Some(sbx), Some(mid)) = (made["id"].as_str(), made["machine"].as_str()) else { return Err(StepOutcome::Retry("the sandbox route answered without an id".into())) };
            let stored = json!({ "kind": "sandbox", "size": size, "machine": mid, "sandbox": sbx });
            // The home, that this turn made the sandbox (`bot_sandboxes`) and, when it moved there
            // from one roll didn't record it made, the chat's word of it, in one write.
            let old_name = old.as_ref().and_then(|o| sandboxes.iter().find(|s| s["id"] == o.as_str())).and_then(|s| s["name"].as_str()).map(str::to_string);
            let said = code
                .db
                .sql()
                .write(|c| -> code_sql::Result<Option<String>> {
                    // With full access on, in the home's own write (it decides the bot's own sandbox).
                    if created && on {
                        c.execute("INSERT INTO bot_sandboxes (sandbox_id, bot_id, created_at) VALUES (?, ?, ?) ON CONFLICT (sandbox_id) DO NOTHING", params![sbx, bot.id, now()])?;
                        c.execute(&format!("DELETE FROM bot_sandboxes WHERE bot_id = ? AND sandbox_id LIKE '{PENDING}%'"), [bot.id.as_str()])?;
                    }
                    if c.execute("UPDATE bots SET home = ? WHERE id = ? AND home = ?", params![stored.to_string(), bot.id, bot.home])? == 0 {
                        return Ok(None);
                    }
                    match (&old, created) {
                        (Some(o), true) => {
                            let mut text = super::lower::moved_text(old_name.as_deref().unwrap_or(o), one_user);
                            // A plan's sign-in is the old machine's: it doesn't move with it.
                            if matches!(bot.credential.as_str(), "inherit" | "owner_plan" | "asker_plan") {
                                text.push_str(&super::lower::sign_in_again(&bot.provider));
                            }
                            super::lower::note(c, &t.id, super::lower::MOVED, &text)
                        }
                        _ => Ok(None),
                    }
                })
                .map_err(retry)?;
            if let Some(session) = said {
                code.push_bot_session(&session);
            }
            // Off: recorded after the home's write, and never in its way.
            if created
                && !on
                && let Err(e) = code.db.sql().execute("INSERT INTO bot_sandboxes (sandbox_id, bot_id, created_at) VALUES (?, ?, ?) ON CONFLICT (sandbox_id) DO NOTHING", params![sbx, bot.id, now()])
            {
                tracing::warn!(bot = %bot.id, error = %e, "recording the sandbox a bot's turn made");
            }
            machine(mid)
        }
    }
}

/// What `bot_sandboxes` holds for a sandbox a turn is about to make, before it asks (its nonce after):
/// a retry after a crash adopts the one it made ([`home`]).
const PENDING: &str = "pending:";

enum HomeProject {
    Ready(ProjectId),
    Waiting,
    Unavailable(String),
}

/// A held turn goes on: nothing holds it now.
fn release(code: &Code, t: &TurnRow) -> code_sql::Result<()> {
    if t.state == "held" {
        code.db.sql().execute("UPDATE bot_turns SET state = 'dispatching', reason = NULL, reason_text = NULL, resume_at = NULL WHERE id = ? AND state = 'held'", [t.id.as_str()])?;
    }
    Ok(())
}

/// The project for `repo` on the home, cloned there the first time with the bot's read grant.
async fn project_on(code: &Code, ctx: &mut StepContext, m: &MachineRow, repo: &RepoRow, caller: &Caller, t: &TurnRow) -> Step<HomeProject> {
    let (owner, name) = repo.full_name().split_once('/').map(|(o, n)| (o.to_string(), n.to_string())).unwrap_or_default();
    let is_repo = |p: &agent_proto::Project| p.repo.as_ref().is_some_and(|r| r.owner.eq_ignore_ascii_case(&owner) && r.repo.eq_ignore_ascii_case(&name));
    if let Some((_, p)) = projects(code, &m.owner_id).into_iter().find(|(mid, p)| mid == &m.id && is_repo(p)) {
        if repo.owner_id != m.owner_id && let Err(e) = crate::agents::check_project_home(code, caller, m, &RepoRef { owner, repo: name }) {
            return Ok(HomeProject::Unavailable(e.to_string()));
        }
        return Ok(HomeProject::Ready(p.id));
    }
    if let Some(at) = ctx.state()["cloning"].as_i64() {
        return Ok(if now() - at < 30 { HomeProject::Waiting } else { HomeProject::Unavailable(format!("{} didn't appear on the home after cloning.", repo.full_name())) });
    }
    let cmd = Command::ProjectAdd { background: false, path: String::new(), name: None, clone: Some(RepoRef { owner, repo: name }) };
    // Cloning can take a while: what the turn was held for is over.
    release(code, t).map_err(retry)?;
    let grant = match crate::agents::grant_for(code, caller, m, &cmd).await {
        Ok(g) => g.map(|(g, _)| g),
        Err(e) => return Ok(HomeProject::Unavailable(format!("{} can't be cloned on the home: {e}", repo.full_name()))),
    };
    match code.machine_command(m, format!("bot_{}_clone", t.id), "roll".into(), cmd, grant).await {
        Reply::Error(e) if matches!(e.code, ErrorCode::MachineOffline | ErrorCode::Timeout | ErrorCode::Internal) => Err(StepOutcome::Retry(e.message)),
        Reply::Error(e) => Ok(HomeProject::Unavailable(format!("{} couldn't be cloned on the home: {}", repo.full_name(), e.message))),
        // Its project's record follows the reply: wait for the mirror.
        _ => {
            let mut st = ctx.state().clone();
            st["cloning"] = json!(now());
            ctx.set_state(st);
            Ok(HomeProject::Waiting)
        }
    }
}

/// How a receiving turn that stalled ends (§5.10).
fn stalled_end(code: &Code, t: &TurnRow) -> End {
    let from = super::exchanges::relayed(code, &t.id).map_or_else(|| "the bot that asked".to_string(), |(h, _)| format!("@{h}"));
    let hours = super::exchanges::STALL_S / 3600;
    End::said("stopped", Some("stalled".into()), format!("Stopped: no progress in {hours} hours, so roll ended it and told {from}."))
}

fn stopped_text(code: &Code, s: &SessionRow, t: &TurnRow) -> String {
    let by = t.stopped_by.as_deref().map_or_else(|| "roll".to_string(), |b| format!("@{}", code.owner_name_of(b)));
    format!("Stopped by {by}.{}", kept_text(code, s, t))
}

// ── bot.report ──

struct Report;

#[async_trait::async_trait]
impl StepKind for Report {
    fn info(&self) -> StepInfo {
        step_info(REPORT, "Follow and report a bot's turn", "roll's own: keep the tracking comment current and end the turn with its report", &["state"])
    }

    fn check(&self, _owner: &OwnerRef, _config: &Value) -> std::result::Result<(), String> {
        Err(ROLLS_OWN.into())
    }

    fn default_retry(&self) -> Retry {
        Retry { attempts: 10, backoff_s: 10 }
    }

    fn default_timeout(&self) -> Duration {
        TURN_MAX
    }

    async fn run(&self, ctx: &mut StepContext) -> StepOutcome {
        let code = ctx.code.clone();
        match report(&code, ctx).await {
            Ok(o) | Err(o) => o,
        }
    }

    async fn cleanup(&self, ctx: &mut StepContext, status: RunState) {
        let turn = turn_of(ctx);
        if !matches!(status, RunState::Succeeded) {
            // A turn whose run ends past its time: interrupt what the home still runs.
            if let Ok(Some((t, s, _))) = load(&ctx.code, &turn)
                && !ENDED.contains(&t.state.as_str())
                && let (Some(m), Some(th)) = (s.machine_id.as_deref(), t.thread_id.as_deref())
                && let Ok(Some(m)) = crate::agents::store::machine(ctx.code.db.sql(), m)
            {
                let stop = Command::RunInterrupt { thread: ThreadId(th.to_string()), run: t.run_id.map(agent_proto::RunId) };
                let _ = ctx.code.machine_command(&m, format!("bot_stop_{}", t.id), "roll".into(), stop, None).await;
            }
        }
        orphaned(&ctx.code, &turn, status);
    }
}

async fn report(code: &Arc<Code>, ctx: &mut StepContext) -> Step<StepOutcome> {
    let turn = turn_of(ctx);
    let Some((t, s, bot)) = load(code, &turn).map_err(retry)? else { return Ok(StepOutcome::Done(json!({ "state": "gone" }))) };
    if ENDED.contains(&t.state.as_str()) {
        if let Some(reported) = ctx.state()["reported_at"].as_i64() {
            return wind_down(code, &t, &ctx.context()["steps"]["prepare"], reported).await;
        }
        return Ok(StepOutcome::Done(json!({ "state": t.state })));
    }
    let prep = ctx.context()["steps"]["prepare"].clone();
    let (Some(machine), Some(thread)) = (prep["machine"].as_str().map(str::to_string), prep["thread"].as_str().map(str::to_string)) else {
        // `bot.prepare` ended the turn without starting it.
        return Ok(StepOutcome::Done(json!({ "state": t.state })));
    };
    let base = prep["base"].as_u64().unwrap_or(0) as u32;
    let mut st = ctx.state().clone();
    if !st.is_object() {
        st = json!({ "turn": t.id });
    }
    let at_ms = code_sql::now_ms();
    let machine_owner = crate::agents::store::machine(code.db.sql(), &machine).map_err(retry)?.map_or_else(|| bot.owner_id.clone(), |m| m.owner_id);
    let Some((_, th)) = crate::agents::store::thread_of(code.db.sql(), &machine_owner, &thread).map_err(retry)? else {
        return failed(code, &t, "thread_gone", "its thread was deleted on the home.".into());
    };
    let runs: Vec<agent_proto::Run> = runs_of(code, &machine, &thread).into_iter().filter(|r| r.ordinal > base).collect();
    let run = runs.last().cloned();
    if let Some(r) = &run
        && t.run_id.as_deref() != Some(r.id.as_str())
    {
        code.db.sql().execute("UPDATE bot_turns SET run_id = ? WHERE id = ?", params![r.id.as_str(), t.id]).map_err(retry)?;
    }
    let m = crate::agents::store::machine(code.db.sql(), &machine).map_err(retry)?;
    // The provider's own approvals and questions are the session's requests (for the asker when a
    // person asked, else the repo's writers), and close when they're answered anywhere.
    if let Some(r) = &run {
        // A chat's are its person's.
        let person = (s.subject_kind == "chat").then_some(s.subject_id.as_str());
        let for_user = t.asked_by.as_deref().or(person).filter(|a| !a.starts_with("bot_") && *a != super::OPERATOR);
        let on = super::requests::OnThread { session: &s.id, turn: &t.id, for_user, handle: &bot.handle, machine: &machine, thread: &thread, run: r.id.as_str() };
        if super::requests::sync_thread(code, &on).map_err(retry)? {
            code.push_bot_session(&s.id);
        }
    }
    // Steers, in order, each once (its index is part of its command id).
    if let Some(m) = &m
        && matches!(t.state.as_str(), "running" | "waiting" | "dispatching")
    {
        let steers: Vec<Value> = t.steers.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        let mut sent = st["steered"].as_u64().unwrap_or(0) as usize;
        for (i, steer) in steers.iter().enumerate().skip(sent) {
            // Outside text waits for the turn's threads to ask first; held, it says so once and goes
            // on later (docs/code/bots.md, "Its own sandbox").
            if crate::bots::lower::active(code) && steer["outside"] == true && !super::lower::before_outside(code, super::lower::Holder::Turn(t.id.clone())).await {
                if st["held_steer"].as_u64() != Some(i as u64) {
                    st["held_steer"] = json!(i);
                    if let Err(e) = super::lower::steer_held(code, &t.id) {
                        tracing::warn!(turn = %t.id, error = %e, "saying a steer was held");
                    }
                }
                break;
            }
            let cmd = Command::MessageSend { thread: ThreadId(thread.clone()), text: steer["text"].as_str().unwrap_or_default().to_string(), attachments: vec![], mode: SendMode::Steer, bot_turn: None };
            match code.machine_command(m, format!("bot_{}_steer_{i}", t.id), "roll".into(), cmd, None).await {
                Reply::Error(e) if matches!(e.code, ErrorCode::MachineOffline | ErrorCode::Timeout | ErrorCode::Internal) => break,
                Reply::Error(e) => tracing::info!(turn = %t.id, error = %e.message, "bots: a steer was refused"),
                _ => {}
            }
            sent = i + 1;
        }
        st["steered"] = json!(sent);
    }
    let run_over = run.as_ref().is_some_and(|r| r.status.is_terminal()) && !th.status.is_busy() && th.active_run.is_none();
    // What it has used so far, and its money kept reserved while it runs (§7.4).
    let credential = t.credential.as_deref().map_or(Value::Null, |c| parse_json(c, Value::Null));
    let minutes = super::limits::turn_minutes(&bot);
    if let Some(r) = &run {
        super::limits::record_usage(code, &t, r, &credential).map_err(retry)?;
    }
    super::limits::renew(code, &t.id, minutes).map_err(retry)?;
    // A turn past its `turn_minutes` is interrupted (§7.4).
    let mut t = t;
    if matches!(t.state.as_str(), "running" | "waiting") && !run_over && now() - t.started_at.unwrap_or(t.created_at) >= minutes * 60 {
        code.db.sql().execute("UPDATE bot_turns SET state = 'stopping' WHERE id = ? AND state IN ('running', 'waiting')", [t.id.as_str()]).map_err(retry)?;
        st["overtime"] = json!(true);
        t.state = "stopping".into();
    }
    // Another bot's message with no step for hours (§5.10): it stops like a stop.
    if matches!(t.state.as_str(), "running" | "waiting") && !run_over && super::exchanges::stalled(code, &t.id) {
        code.db.sql().execute("UPDATE bot_turns SET state = 'stopping' WHERE id = ? AND state IN ('running', 'waiting')", [t.id.as_str()]).map_err(retry)?;
        st["stalled"] = json!(true);
        t.state = "stopping".into();
    }
    // Stop (§5.9): interrupt once; stopped when the mirror shows it, or after ABANDON_MS.
    if t.state == "stopping" {
        if st["stopping_since"].is_null() {
            st["stopping_since"] = json!(at_ms);
        }
        if st["interrupted"].as_bool() != Some(true)
            && let Some(m) = &m
        {
            let stop = Command::RunInterrupt { thread: ThreadId(thread.clone()), run: run.as_ref().map(|r| r.id.clone()) };
            match code.machine_command(m, format!("bot_stop_{}", t.id), "roll".into(), stop, None).await {
                Reply::Error(e) if e.code == ErrorCode::MachineOffline => {
                    if st["told_offline"].as_bool() != Some(true) {
                        code.set_tracking(&s, &format!("Stop sent. @{}'s home is offline, so it stops when the home reconnects. Nothing new starts.", bot.handle)).map_err(retry)?;
                        st["told_offline"] = json!(true);
                    }
                }
                Reply::Error(e) if matches!(e.code, ErrorCode::Timeout | ErrorCode::Internal) => {}
                _ => st["interrupted"] = json!(true),
            }
        }
        let since = st["stopping_since"].as_i64().unwrap_or(at_ms);
        if run_over || run.is_none() && !th.status.is_busy() || at_ms - since >= ABANDON_MS {
            let end = if st["stalled"].as_bool() == Some(true) {
                stalled_end(code, &t)
            } else if st["overtime"].as_bool() == Some(true) {
                End::said("stopped", Some("turn_minutes".into()), format!("Stopped after {minutes} minutes. Say 'continue' to go on."))
            } else {
                End::said("stopped", Some("stopped".into()), stopped_text(code, &s, &t))
            };
            code.end_turn(&t.id, end).map_err(retry)?;
            return Ok(StepOutcome::Done(json!({ "state": "stopped" })));
        }
        ctx.set_state(st);
        return Ok(StepOutcome::Wait { after: Duration::from_secs(5) });
    }
    // The end: its report, or a visible failure (§7.6). The report is the turn's terminal call, so
    // the turn ends at it, whatever its provider does after (a closing line, a stream that never
    // closes): the answer is in, and nothing after it is part of it.
    let started = t.started_at.unwrap_or(t.created_at);
    let reported = t.report.as_deref().is_some_and(|r| parse_json(r, Value::Null).is_object());
    if run_over || reported || th.status == ThreadStatus::Error && !th.status.is_busy() {
        // The plan's limit, not the work (§5.8, 2): it carries on once the limit resets.
        if let Some(l) = run.as_ref().filter(|_| run_over).and_then(|r| super::limits::limited(&bot, &credential, r, m.as_ref())) {
            let said = End::said("failed", Some(l.reason.into()), l.ended.clone());
            let end = End { carry_on: Some(l), ..said };
            code.end_turn(&t.id, end).map_err(retry)?;
            return Ok(StepOutcome::Done(json!({ "state": "failed" })));
        }
        let rep = t.report.as_deref().map(|r| parse_json(r, Value::Null)).filter(|r| r.is_object());
        let end = match rep {
            Some(r) => {
                let summary = r["summary"].as_str().unwrap_or_default().trim().to_string();
                match r["status"].as_str() {
                    Some("failed") => End {
                        state: "failed",
                        reason: Some("reported_failure".into()),
                        tracking: format!("Failed after {}. Its report is below.", took(started, now())),
                        reason_text: Some("It reported that it couldn't finish.".into()),
                        answer: Some(summary),
                        carry_on: None,
                    },
                    Some("needs_input") => End {
                        state: "done",
                        reason: Some("needs_input".into()),
                        tracking: format!("Needs input, after {}. Its question is below.", took(started, now())),
                        reason_text: Some("It needs an answer to go on.".into()),
                        answer: Some(summary),
                        carry_on: None,
                    },
                    _ => End {
                        state: "done",
                        reason: None,
                        tracking: format!("Done in {}. Its answer is below.", took(started, now())),
                        reason_text: None,
                        answer: Some(summary),
                        carry_on: None,
                    },
                }
            }
            None => {
                let step = run
                    .as_ref()
                    .and_then(|r| last_step(code, &machine, &thread, r.id.as_str()))
                    .or_else(|| run.as_ref().and_then(|r| r.error.clone()))
                    .or_else(|| run.as_ref().and_then(|r| last_message(code, &machine, &thread, r.id.as_str())).map(|m| first_line(&m, 200)))
                    .unwrap_or_else(|| "nothing".into());
                let text = format!("@{} stopped without saying what it did. Its last step was: {}.", bot.handle, step.trim_end_matches('.'));
                End::said("failed", Some("no_report".into()), format!("Failed: {text}"))
            }
        };
        let state = end.state;
        code.end_turn(&t.id, end).map_err(retry)?;
        if !run_over && (th.status.is_busy() || th.active_run.is_some()) {
            st["reported_at"] = json!(at_ms);
            ctx.set_state(st);
            return Ok(StepOutcome::Wait { after: Duration::from_secs(2) });
        }
        return Ok(StepOutcome::Done(json!({ "state": state })));
    }
    // Running ⇄ waiting.
    let waiting = th.status == ThreadStatus::Waiting;
    let want = if waiting { "waiting" } else { "running" };
    if matches!(t.state.as_str(), "running" | "waiting") && t.state != want {
        code.db.sql().execute("UPDATE bot_turns SET state = ? WHERE id = ? AND state IN ('running', 'waiting')", params![want, t.id]).map_err(retry)?;
        code.push_bot_session(&s.id);
    }
    // Live, and the tracking comment at most every TRACK_EVERY_MS.
    let nodes = run.as_ref().map(|r| nodes_of(code, &machine, &thread, r.id.as_str())).unwrap_or_default();
    let live = if run.is_some() { live_of_nodes(code, &machine, &nodes, true) } else { json!({ "step": null, "plan": [] }) };
    let text = tracking_text(&live, waiting);
    // What it writes and does moves its session too (its words, its work log), at most every
    // PUSH_EVERY_MS; a run's records wake this step, so the last of them is never left behind.
    let progress = json!(progress_of(&nodes));
    let since = at_ms - st["pushed_at"].as_i64().unwrap_or(0);
    let mut next = Duration::from_secs(5);
    let moved = st["live"] != live;
    if moved {
        st["live"] = live;
        super::exchanges::progressed(code, &t.id);
    }
    if moved || st["progress"] != progress {
        if moved || since >= PUSH_EVERY_MS {
            st["progress"] = progress;
            st["pushed_at"] = json!(at_ms);
            code.push_bot_session(&s.id);
        } else {
            next = Duration::from_millis((PUSH_EVERY_MS - since) as u64);
        }
    }
    if st["tracked"].as_str() != Some(text.as_str()) && at_ms - st["tracked_at"].as_i64().unwrap_or(0) >= TRACK_EVERY_MS {
        code.set_tracking(&s, &text).map_err(retry)?;
        st["tracked"] = json!(text);
        st["tracked_at"] = json!(at_ms);
    }
    ctx.set_state(st);
    // The thread's records wake the run sooner (automation_threads); this is the safety net.
    Ok(StepOutcome::Wait { after: next })
}

/// After a turn ended at its report (§7.6) with its run still going: the run gets
/// [`REPORT_GRACE_MS`] to end on its own, then it's interrupted once, so the thread is free for
/// the session's next turn.
async fn wind_down(code: &Arc<Code>, t: &TurnRow, prep: &Value, reported: i64) -> Step<StepOutcome> {
    let done = || Ok(StepOutcome::Done(json!({ "state": t.state })));
    // The session may already have moved to another machine, or started a new run on this
    // very thread. Follow only the run that reported, even if the worker missed the idle gap.
    let (Some(machine), Some(thread), Some(id)) = (prep["machine"].as_str(), t.thread_id.as_deref(), t.run_id.as_deref()) else { return done() };
    // What it used still counts: its cost comes with its run's end.
    if let Some(Entity::Run(r)) = crate::agents::store::mirrored(code.db.sql(), machine, agent_proto::EntityKind::Run, id).map_err(retry)? {
        let credential = t.credential.as_deref().map_or(Value::Null, |c| parse_json(c, Value::Null));
        super::limits::record_usage(code, t, &r, &credential).map_err(retry)?;
        if r.status.is_terminal() {
            return done();
        }
    }
    let Some(Entity::Thread(th)) = crate::agents::store::mirrored(code.db.sql(), machine, agent_proto::EntityKind::Thread, thread).map_err(retry)? else { return done() };
    if th.active_run.as_ref().is_none_or(|run| run.as_str() != id) {
        return done();
    }
    if code_sql::now_ms() - reported < REPORT_GRACE_MS {
        return Ok(StepOutcome::Wait { after: Duration::from_secs(2) });
    }
    let Some(m) = crate::agents::store::machine(code.db.sql(), machine).map_err(retry)? else { return done() };
    let stop = Command::RunInterrupt { thread: th.id, run: th.active_run };
    match code.machine_command(&m, format!("bot_wind_down_{}", t.id), "roll".into(), stop, None).await {
        Reply::Error(e) if matches!(e.code, ErrorCode::Timeout | ErrorCode::Internal) => Err(StepOutcome::Retry(e.message)),
        _ => done(),
    }
}

/// Inside a write: stop a session (§5.9). Queued and held turns stop; the active one is
/// `stopping` (its `bot.report` interrupts it and ends it); an inbox row wakes it. A work session
/// closes; a chat stays open. `None` when it wasn't open, else the turn that was under way.
/// Whoever stopped it is `by` (`own_…`, or a bot's id).
pub(crate) fn stop_on(c: &Conn<'_>, promised: &mut Promises, kept: &mut Vec<Kept>, session: &str, by: &str) -> code_sql::Result<Option<Option<String>>> {
    let found: Option<(String, String, i64, String)> = c
        .query_row("SELECT b.owner_id, b.id, s.open, s.subject_kind FROM bot_sessions s JOIN bots b ON b.id = s.bot_id WHERE s.id = ?", [session], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((owner_id, bot_id, open, kind)) = found else { return Ok(None) };
    if open == 0 {
        return Ok(None);
    }
    let at = now();
    // A chat stays (its next message starts a new turn); only its turns stop.
    if kind == "chat" {
        c.execute("UPDATE bot_sessions SET updated_at = ? WHERE id = ?", params![at, session])?;
    } else {
        c.execute("UPDATE bot_sessions SET open = 0, ended = 'stopped', updated_at = ? WHERE id = ?", params![at, session])?;
    }
    kept.extend(super::requests::withdraw(c, promised, session, None)?);
    if kind != "chat" {
        kept.extend(super::events::turn(c, promised, session, "session.stopped", None)?);
    }
    // Its words follow the end, never the hold it was in.
    let name: Option<String> = if by.starts_with("bot_") {
        c.query_row("SELECT '@' || handle FROM bots WHERE id = ?", [by], |r| r.get(0)).optional()?
    } else {
        c.query_row("SELECT '@' || name FROM owners WHERE id = ?", [by], |r| r.get(0)).optional()?
    };
    let text = format!("Stopped by {}.", name.as_deref().unwrap_or(super::OPERATOR));
    let waiting: Vec<String> = c.query("SELECT id FROM bot_turns WHERE session_id = ? AND state IN ('queued', 'held')", [session], |r| r.get(0))?;
    c.execute(
        "UPDATE bot_turns SET state = 'stopped', reason = 'stopped', reason_text = ?, resume_at = NULL, stopped_by = ?, ended_at = ? WHERE session_id = ? AND state IN ('queued', 'held')",
        params![text, by, at, session],
    )?;
    // Bots talking to each other (§5.10): what these turns set going stops with them.
    for t in &waiting {
        super::exchanges::turn_ended(c, promised, kept, t, Some(by))?;
    }
    c.execute("DELETE FROM bot_reservations WHERE turn_id IN (SELECT id FROM bot_turns WHERE session_id = ? AND state = 'stopped')", [session])?;
    let active: Option<String> =
        c.query_row("SELECT id FROM bot_turns WHERE session_id = ? AND state IN ('dispatching', 'running', 'waiting') ORDER BY seq LIMIT 1", [session], |r| r.get(0)).optional()?;
    if let Some(turn) = &active {
        c.execute("UPDATE bot_turns SET state = 'stopping', stopped_by = ? WHERE id = ?", params![by, turn])?;
        super::exchanges::cascade(c, promised, kept, turn, by)?;
        c.wake("roll_automations");
        c.execute(
            "INSERT INTO bot_inbox (owner_id, bot_id, key, kind, payload, created_at) VALUES (?, ?, ?, 'stop', ?, ?) ON CONFLICT (key) DO NOTHING",
            params![owner_id, bot_id, format!("stop:{turn}"), json!({ "session": session, "turn": turn }).to_string(), at],
        )?;
    }
    Ok(Some(active))
}

impl Code {
    /// Stop a session (§5.9) for `by` (`own_…`): one write ([`stop_on`]), then the engine is
    /// woken. When no turn was under way the tracking comment says so at once.
    pub(crate) async fn stop_session(&self, session: &str, by: &str) -> Result<()> {
        let Some(s) = session_by_id(self.db.sql(), session)? else { return Err(Error::NotFound(format!("session {session}"))) };
        let bot_owner: String = self.db.sql().query_row("SELECT b.owner_id FROM bot_sessions s JOIN bots b ON b.id = s.bot_id WHERE s.id = ?", [session], |r| r.get(0))?;
        let (stopped, kept, mut promised) = self.db.sql().write(|c| -> code_sql::Result<_> {
            let (mut kept, mut promised) = (Vec::new(), Promises::default());
            let stopped = stop_on(c, &mut promised, &mut kept, session, by)?;
            if let (Some(None), Some(tc)) = (&stopped, &s.tracking) {
                let name = if by.starts_with("bot_") { "a bot".to_string() } else { format!("@{}", self.owner_name_of(by)) };
                kept.extend(edit_tracking(self, c, &mut promised, tc, &format!("Stopped by {name}. Nothing had started."))?);
            }
            Ok((stopped, kept, promised))
        })?;
        emit_comments(self, &mut promised, kept);
        if stopped.is_some() {
            self.wake_automations(&bot_owner);
            self.push_bot_session(session);
        }
        Ok(())
    }
}
