//! Rollie: roll's Slack app as a Slack agent (docs/code/chatops.md, "Rollie"). Its conversations
//! (the DM with the app: the Messages tab, the top bar's entry point, the split view) are where a
//! person talks to their roll bots.
//!
//! - **A message** there, from one of the install's members whose chat identity is linked to
//!   their roll account, is a message in their chat with a bot, as them, through the API
//!   ([`super::bots`]): the bot named first (`@rev`, `@owner/rev`), else the one they talked to
//!   last here, else the first the bots API lists for them. Each conversation (a thread of the DM)
//!   is bound to its bot's chat for good. Anyone else is answered and nothing runs.
//! - **The turn is followed** by a chat action of its own (`slack.agent_follow`, keyed by the
//!   turn): durable, claimed by one node at a time, run again every second and a half while the
//!   turn goes on ([`Handled::Again`]). It sets the session's status (`processing` while it
//!   works, `suspended` while a request waits on the person, `active` once it's done or held),
//!   streams what the run writes and the steps it takes (`chat.startStream`, then appends; a new
//!   message before a stream would hold 12,000 characters or reach its ten minutes), posts the
//!   bot's requests as cards with buttons, and ends with the report. Where Slack refuses streams
//!   it posts and edits a message instead. What went out is recorded after each call, so a
//!   follower picked up by another node goes on where this one stopped.
//! - **Never left spinning**: every way a turn ends sets `active` (`suspended` when its question
//!   waits). A follower that gives up queues one more action that only sets `active`; past that,
//!   Slack's own hour ends `processing`.
//! - **Stop** (`agent_session_stopped`) is `POST …/chat/stop` as the person; **titles** are
//!   roll's ("@rev · the first words") until the person renames the conversation.
//! - The bot's words are model output: `&`, `<` and `>` escaped (no mention, no broadcast, no
//!   hidden link) and a markdown link's target always shown.

use super::bots::{self, Asked};
use super::{Handled, Install};
use crate::Code;
use crate::bots::turn::Said;
use axum::http::{Method, StatusCode};
use code_chat::card::{Choice, ChoiceStyle, RequestCard, RequestKind};
use code_chat::slack::agent::{Chunk, Prompt, STREAM_LIFETIME_MS, SessionStatus, StreamTo, TaskStatus, stream_over};
use code_chat::slack::{self as wire, Client, HomeOpened, Message, MessageEvent, SessionStopped, TitleChanged, ViewSubmission};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) const SCHEMA: &str = r#"
-- A Slack agent conversation (a thread of the DM with Rollie): its person and its title (roll's,
-- until the person renames it). chat_bot_threads binds it to the bot's chat.
CREATE TABLE IF NOT EXISTS chat_agent_threads (
    install_id TEXT NOT NULL,
    channel TEXT NOT NULL,
    thread_ts TEXT NOT NULL,
    user_id TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    -- The person renamed it: roll doesn't again.
    kept INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (install_id, channel, thread_ts)
);
-- A turn asked from an agent conversation, as its follower (`slack.agent_follow`) left it.
CREATE TABLE IF NOT EXISTS chat_agent_turns (
    turn_id TEXT PRIMARY KEY,
    install_id TEXT NOT NULL,
    -- stream: chat.startStream and appends; post: chat.postMessage, then chat.update (where Slack
    -- refuses streams).
    mode TEXT NOT NULL DEFAULT 'stream',
    -- The message being written ('' when none), when it began (ms), its size in characters as
    -- sent, and (post) its text so far.
    msg_ts TEXT NOT NULL DEFAULT '',
    msg_at INTEGER NOT NULL DEFAULT 0,
    msg_len INTEGER NOT NULL DEFAULT 0,
    msg_text TEXT NOT NULL DEFAULT '',
    -- What of the run went out: {"t": {node: chars}, "s": {node: status}, "held": why, "end": true}.
    said TEXT NOT NULL DEFAULT '{}',
    -- The session status last set, and when (ms).
    status TEXT NOT NULL DEFAULT '',
    status_at INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
"#;

/// Follows a turn asked from an agent conversation.
pub(super) const FOLLOW: &str = "slack.agent_follow";
/// Leaves a conversation `active` after its follower gave up.
pub(super) const IDLE: &str = "slack.agent_idle";
/// The modal that answers a bot's request in words.
pub(super) const ANSWER_MODAL: &str = "roll.bot_answer";

/// How often a follower looks again while its turn works.
const TICK_MS: i64 = 1_500;
/// … and while its turn is held (a plan's limit, a busy home).
const HELD_TICK_MS: i64 = 15_000;
/// The most characters a message gets before the rest goes in a new one (a stream holds 12,000).
const MESSAGE_MAX: i64 = 11_000;
/// The most characters of the run's text sent in one piece.
const PIECE_MAX: usize = 4_000;
/// A stream is stopped this long after it began, before Slack ends it.
const STREAM_MS: i64 = STREAM_LIFETIME_MS - 60_000;
/// `processing` is set again this long after (Slack drops it after an hour).
const PROCESSING_AGAIN_MS: i64 = 45 * 60_000;
/// How long after its turn ended a follower keeps trying before it just leaves the conversation
/// ready.
const GIVE_UP_S: i64 = 10 * 60;
/// Suggested prompts are listed again for a person at most this often.
const PROMPTS_EVERY_MS: i64 = 10 * 60_000;

pub(crate) fn follow_key(turn: &str) -> String {
    format!("agent-follow:{turn}")
}

/// A message in the DM with the app: one of Rollie's conversations.
pub(super) fn is_agent(m: &MessageEvent) -> bool {
    m.channel_type.as_deref() == Some("im")
}

fn last_bot_key(install: &Install, user: &str) -> String {
    format!("slack:agent-bot:{}:{user}", install.id)
}

/// One agent conversation: its thread of the DM.
struct Conversation<'a> {
    client: &'a Client,
    token: &'a str,
    channel: &'a str,
    thread: &'a str,
}

impl Conversation<'_> {
    /// Set the session's status. Workspaces without Slack's agent features refuse it: that's only
    /// logged.
    async fn status(&self, s: SessionStatus) -> Result<(), wire::Error> {
        let r = self.client.set_session_status(self.token, self.channel, self.thread, s, None).await;
        if let Err(e) = &r {
            tracing::debug!(error = %e, status = s.as_str(), "an agent session's status");
        }
        r
    }

    /// Say `text` (roll's own words) in the conversation, and leave it ready for the next message.
    async fn say_then_ready(&self, text: &str) -> Handled {
        let m = Message { channel: self.channel.into(), text: text.into(), blocks: None, thread_ts: Some(self.thread.into()) };
        let posted = self.client.post_message(self.token, &m).await;
        let _ = self.status(SessionStatus::Active).await;
        match posted {
            Ok(_) => Handled::Done,
            Err(e) if e.transient() => Handled::Retry(e.to_string()),
            Err(e) => Handled::Fail(e.to_string()),
        }
    }
}

// ── a person's message ──

/// A message in one of Rollie's conversations: a message in the person's chat with the
/// conversation's bot, as them.
pub(super) async fn on_message(code: &Arc<Code>, client: &Client, token: &str, install: &Install, m: &MessageEvent) -> Handled {
    let user = m.user.clone().unwrap_or_default();
    let text = wire::strip_mention(&m.text, &install.bot_user_id);
    if text.is_empty() || user.is_empty() {
        return Handled::Done;
    }
    let thread = m.thread_ts.clone().unwrap_or_else(|| m.ts.clone());
    let at = Conversation { client, token, channel: &m.channel, thread: &thread };
    let _ = at.status(SessionStatus::Processing).await;
    if !install.allows(&user) {
        return at.say_then_ready("Only people the roll owner allows can ask roll's bots here.").await;
    }
    if let Err(e) = mark_agent(code, install, &m.channel, &thread, &user) {
        let _ = at.status(SessionStatus::Active).await;
        return Handled::Retry(e.to_string());
    }
    let name = client.user_name(token, &user).await.unwrap_or_else(|_| user.clone());
    let from = bots::From { install, channel: &m.channel, thread: &thread, user: &user, user_name: &name, key: &m.ts };
    let asked = match bots::bound(code, &install.id, &m.channel, &thread) {
        Some(session) => bots::reply(code, &from, &session, &text).await,
        None => match pick(code, install, &from, &text).await {
            Ok((owner, handle)) => bots::ask(code, &from, (&owner, &handle), &text).await,
            Err(a) => a,
        },
    };
    match asked {
        Asked::Sent { session, turn } => {
            if let Some((owner, handle)) = bots::session_bot(code, &session) {
                super::set_mark(code, &last_bot_key(install, &user), &format!("{owner}/{handle}"));
                name_it(code, &at, install, &handle, &text).await;
            }
            start_follow(code, &install.id, &turn);
            Handled::Done
        }
        Asked::Gone => {
            let _ = at.status(SessionStatus::Active).await;
            Handled::Done
        }
        Asked::Tell(t) => at.say_then_ready(&t).await,
        Asked::Retry(why) => {
            let _ = at.status(SessionStatus::Active).await;
            Handled::Retry(why)
        }
    }
}

/// The thread is one of Rollie's conversations, `user`'s.
fn mark_agent(code: &Code, install: &Install, channel: &str, thread: &str, user: &str) -> crate::Result<()> {
    code.db.sql().execute(
        "INSERT INTO chat_agent_threads (install_id, channel, thread_ts, user_id, created_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (install_id, channel, thread_ts) DO NOTHING",
        params![install.id, channel, thread, user, code_sql::now_ms()],
    )?;
    Ok(())
}

/// The bot a new conversation is with: the one it names first, else the one the person talked to
/// here last, else the first the bots API lists for them (as them).
async fn pick(code: &Arc<Code>, install: &Install, from: &bots::From<'_>, text: &str) -> Result<(String, String), Asked> {
    if let Some(b) = bots::asked(code, install, text) {
        return Ok(b);
    }
    if let Some((o, h)) = super::mark(code, &last_bot_key(install, from.user)).as_deref().and_then(|m| m.split_once('/'))
        && let Ok(Some(owner)) = code.db.owner(o)
        && let Ok(Some(b)) = crate::bots::bot_by_handle(code.db.sql(), &owner.id, h)
    {
        return Ok((owner.name, b.handle));
    }
    let Some(owner) = code.db.owner_by_id(&install.owner_id).ok().flatten() else { return Err(Asked::Tell("This workspace's roll owner is gone.".into())) };
    let person = super::product::presser(code, install, from.user, from.user_name).map_err(Asked::Tell)?;
    let (status, v) = code.as_person(&person, Method::GET, &format!("/v1/code/agents/{}/bots", owner.name), None).await;
    if !status.is_success() {
        return Err(bots::refused(status, &v, "roll couldn't list the bots you can talk to"));
    }
    match v.as_array().and_then(|l| l.iter().find_map(|b| b["handle"].as_str())) {
        Some(h) => Ok((owner.name, h.to_string())),
        None => Err(Asked::Tell(format!("{} has no bots you can talk to yet. Make one in roll: {}/dashboard/bots", owner.name, code.config.web_url.trim_end_matches('/')))),
    }
}

/// A new conversation's title: its bot and its first words, unless the person named it.
async fn name_it(code: &Code, at: &Conversation<'_>, install: &Install, handle: &str, text: &str) {
    let title = format!("@{handle} · {}", crate::bots::turn::first_line(text, 80));
    let set = code.db.sql().execute(
        "UPDATE chat_agent_threads SET title = ? WHERE install_id = ? AND channel = ? AND thread_ts = ? AND kept = 0 AND title = ''",
        params![title, install.id, at.channel, at.thread],
    );
    if matches!(set, Ok(1))
        && let Err(e) = at.client.rename_session(at.token, at.channel, at.thread, &title).await
    {
        tracing::debug!(error = %e, "naming an agent session");
    }
}

/// Queue the turn's follower (once) and start it.
fn start_follow(code: &Arc<Code>, install_id: &str, turn: &str) {
    if let Err(e) = code.db.write(|c| queue_follow(c, install_id, turn)) {
        tracing::warn!(error = %e, "queueing an agent turn's follower");
    }
    bots::send_reports(code, turn);
}

/// Inside a write: the turn's follower, once.
pub(super) fn queue_follow(c: &Conn<'_>, install_id: &str, turn: &str) -> code_sql::Result<()> {
    let now = code_sql::now_ms();
    c.wake("roll_chat_actions");
    c.execute(
        "INSERT INTO chat_actions (id, key, install_id, kind, payload, state, attempts, next_at, created_at) VALUES (?, ?, ?, ?, ?, 'pending', 0, ?, ?) ON CONFLICT (key) DO NOTHING",
        params![crate::new_id("cha"), follow_key(turn), install_id, FOLLOW, json!({ "turn": turn }).to_string(), now, now],
    )?;
    Ok(())
}

// ── following a turn ──

/// What a follower reads of its turn.
struct Turn {
    state: String,
    /// Unix seconds.
    ended_at: Option<i64>,
    thread_id: Option<String>,
    run_id: Option<String>,
    reason_text: Option<String>,
    session: String,
    machine: Option<String>,
    /// The chat's person (their owner id).
    person: String,
    channel: String,
    thread_ts: String,
}

fn turn_of(code: &Code, turn: &str) -> Option<Turn> {
    code.db
        .sql()
        .query_row(
            "SELECT t.state, t.ended_at, t.thread_id, t.run_id, t.reason_text, s.id, s.machine_id, s.subject_id, b.channel, b.thread_ts \
             FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id JOIN chat_bot_threads b ON b.id = t.chat_thread WHERE t.id = ?",
            [turn],
            |r| {
                Ok(Turn {
                    state: r.get(0)?,
                    ended_at: r.get(1)?,
                    thread_id: r.get(2)?,
                    run_id: r.get(3)?,
                    reason_text: r.get(4)?,
                    session: r.get(5)?,
                    machine: r.get(6)?,
                    person: r.get(7)?,
                    channel: r.get(8)?,
                    thread_ts: r.get(9)?,
                })
            },
        )
        .optional()
        .ok()
        .flatten()
}

/// What a follower left (`chat_agent_turns`).
struct Left {
    turn: String,
    mode: String,
    msg_ts: String,
    msg_at: i64,
    msg_len: i64,
    msg_text: String,
    said: Value,
    status: String,
    status_at: i64,
}

impl Left {
    fn load(code: &Code, install: &str, turn: &str) -> crate::Result<Left> {
        let sql = code.db.sql();
        sql.execute("INSERT INTO chat_agent_turns (turn_id, install_id, created_at) VALUES (?, ?, ?) ON CONFLICT (turn_id) DO NOTHING", params![turn, install, code_sql::now_ms()])?;
        Ok(sql.query_row("SELECT mode, msg_ts, msg_at, msg_len, msg_text, said, status, status_at FROM chat_agent_turns WHERE turn_id = ?", [turn], |r| {
            Ok(Left {
                turn: turn.to_string(),
                mode: r.get(0)?,
                msg_ts: r.get(1)?,
                msg_at: r.get(2)?,
                msg_len: r.get(3)?,
                msg_text: r.get(4)?,
                said: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_else(|_| json!({})),
                status: r.get(6)?,
                status_at: r.get(7)?,
            })
        })?)
    }

    fn save(&self, code: &Code) -> crate::Result<()> {
        code.db.sql().execute(
            "UPDATE chat_agent_turns SET mode = ?, msg_ts = ?, msg_at = ?, msg_len = ?, msg_text = ?, said = ?, status = ?, status_at = ? WHERE turn_id = ?",
            params![self.mode, self.msg_ts, self.msg_at, self.msg_len, self.msg_text, self.said.to_string(), self.status, self.status_at, self.turn],
        )?;
        Ok(())
    }

    fn streaming(&self) -> bool {
        self.mode == "stream"
    }

    fn text_sent(&self, node: &str) -> usize {
        self.said["t"][node].as_u64().unwrap_or(0) as usize
    }

    fn anything_said(&self) -> bool {
        self.said["t"].as_object().is_some_and(|o| !o.is_empty()) || self.said["held"].is_string()
    }

    fn mark(&mut self, m: &Mark) {
        if !self.said.is_object() {
            self.said = json!({});
        }
        match m {
            Mark::Text(node, n) => self.said["t"][node.as_str()] = json!(n),
            Mark::Step(node, s) => self.said["s"][node.as_str()] = json!(s),
            Mark::Held(why) => self.said["held"] = json!(why),
            Mark::End => self.said["end"] = json!(true),
            Mark::None => {}
        }
    }
}

/// What sending a piece records once it went out.
#[derive(Clone, Debug)]
enum Mark {
    Text(String, usize),
    Step(String, TaskStatus),
    Held(String),
    End,
    None,
}

/// A piece of the conversation's message.
#[derive(Clone, Debug)]
enum Piece {
    /// The bot's words (plain: escaped when sent). `italic` for roll's own notes on the turn.
    Text { text: String, italic: bool },
    /// A step of the run.
    Step { id: String, title: String, status: TaskStatus },
    /// roll's link to the bot's chat.
    Link { label: String, url: String },
}

impl Piece {
    fn chunk(&self) -> Chunk {
        match self {
            Piece::Text { text, italic: false } => Chunk::MarkdownText { text: md(text) },
            Piece::Text { text, italic: true } => Chunk::MarkdownText { text: format!("_{}_", md(text.trim())) },
            Piece::Step { id, title, status } => Chunk::TaskUpdate { id: id.clone(), title: md(title), status: *status },
            Piece::Link { label, url } => Chunk::MarkdownText { text: format!("\n\n[{}]({url})", md(label)) },
        }
    }

    /// As Slack's mrkdwn (a posted message, where Slack refuses streams); steps aren't shown.
    fn mrkdwn(&self) -> String {
        match self {
            Piece::Text { text, italic: false } => wire::escape(text),
            Piece::Text { text, italic: true } => format!("_{}_", wire::escape(text.trim())),
            Piece::Step { .. } => String::new(),
            Piece::Link { label, url } => format!("\n\n<{url}|{}>", wire::escape(label)),
        }
    }

    /// Its size in the message.
    fn size(&self, streaming: bool) -> i64 {
        if streaming { self.chunk().chars() as i64 } else { self.mrkdwn().chars().count() as i64 }
    }
}

/// Model output as Slack markdown: `&`, `<` and `>` escaped (no mention, broadcast or hidden
/// link), and a link's target always shown (`[text](url)` stays as written).
fn md(s: &str) -> String {
    wire::escape(s).replace("](", "]\\(")
}

fn task_status(s: agent_proto::NodeStatus) -> TaskStatus {
    match s {
        agent_proto::NodeStatus::Running | agent_proto::NodeStatus::Waiting => TaskStatus::InProgress,
        agent_proto::NodeStatus::Completed => TaskStatus::Complete,
        agent_proto::NodeStatus::Failed | agent_proto::NodeStatus::Interrupted => TaskStatus::Error,
    }
}

fn status_name(s: TaskStatus) -> &'static str {
    match s {
        TaskStatus::Pending => "pending",
        TaskStatus::InProgress => "in_progress",
        TaskStatus::Complete => "complete",
        TaskStatus::Error => "error",
    }
}

/// `text` cut into pieces of at most [`PIECE_MAX`] characters.
fn pieces_of(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars.chunks(PIECE_MAX).map(|c| c.iter().collect()).collect()
}

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A follower at work: the conversation, and what it left.
struct Follower<'a> {
    code: &'a Code,
    at: Conversation<'a>,
    left: Left,
}

type Step<T = ()> = std::result::Result<T, Handled>;

fn failed(e: wire::Error) -> Handled {
    if e.transient() { Handled::Retry(e.to_string()) } else { Handled::Fail(e.to_string()) }
}

impl Follower<'_> {
    fn save(&self) -> Step {
        self.left.save(self.code).map_err(|e| Handled::Retry(e.to_string()))
    }

    /// Send `pieces`, in as many messages as they need, recording each as it goes out.
    async fn write(&mut self, pieces: Vec<(Piece, Mark)>) -> Step {
        let now = code_sql::now_ms();
        if !self.left.msg_ts.is_empty() && self.left.streaming() && now - self.left.msg_at > STREAM_MS {
            self.close(SessionStatus::Processing).await?;
        }
        let mut batch: Vec<(Piece, Mark)> = Vec::new();
        let mut size = 0;
        for (p, m) in pieces {
            let n = p.size(self.left.streaming());
            if !batch.is_empty() && self.left.msg_len + size + n > MESSAGE_MAX {
                self.flush(std::mem::take(&mut batch)).await?;
                self.close(SessionStatus::Processing).await?;
                size = 0;
            } else if batch.is_empty() && !self.left.msg_ts.is_empty() && self.left.msg_len + n > MESSAGE_MAX {
                self.close(SessionStatus::Processing).await?;
            }
            batch.push((p, m));
            size += n;
        }
        if !batch.is_empty() {
            self.flush(batch).await?;
        }
        Ok(())
    }

    /// Send `batch` into the message being written (a new one when there's none).
    async fn flush(&mut self, batch: Vec<(Piece, Mark)>) -> Step {
        if self.left.streaming() {
            let chunks: Vec<Chunk> = batch.iter().map(|(p, _)| p.chunk()).collect();
            let size: i64 = chunks.iter().map(|c| c.chars() as i64).sum();
            let (client, token, channel) = (self.at.client, self.at.token, self.at.channel);
            if !self.left.msg_ts.is_empty() {
                match client.append_stream(token, channel, &self.left.msg_ts, &chunks).await {
                    Ok(()) => return self.sent(batch, size),
                    // Over (its ten minutes, or the person's stop): the rest goes in a new one.
                    Err(e) if stream_over(&e) => self.forget_message(),
                    Err(e) => return Err(failed(e)),
                }
            }
            let to = StreamTo { channel, thread_ts: self.at.thread };
            match client.start_stream(token, &to, &chunks).await {
                Ok(ts) => {
                    (self.left.msg_ts, self.left.msg_at, self.left.msg_len) = (ts, code_sql::now_ms(), 0);
                    return self.sent(batch, size);
                }
                Err(e) if e.transient() => return Err(failed(e)),
                // Streams refused here (a plan without them, a channel type): posts instead.
                Err(e) => {
                    tracing::info!(error = %e, "Slack refused a stream: posting the answer instead");
                    self.forget_message();
                    self.left.mode = "post".into();
                }
            }
        }
        let add: String = batch.iter().map(|(p, _)| p.mrkdwn()).collect();
        let text = format!("{}{add}", self.left.msg_text);
        let m = Message { channel: self.at.channel.into(), text: if text.trim().is_empty() { "…".into() } else { text.clone() }, blocks: None, thread_ts: Some(self.at.thread.into()) };
        if self.left.msg_ts.is_empty() {
            let p = self.at.client.post_message(self.at.token, &m).await.map_err(failed)?;
            (self.left.msg_ts, self.left.msg_at) = (p.ts, code_sql::now_ms());
        } else {
            self.at.client.update_message(self.at.token, self.at.channel, &self.left.msg_ts, &m).await.map_err(failed)?;
        }
        let size = text.chars().count() as i64 - self.left.msg_len;
        self.left.msg_text = text;
        self.sent(batch, size)
    }

    fn sent(&mut self, batch: Vec<(Piece, Mark)>, size: i64) -> Step {
        self.left.msg_len += size;
        for (_, m) in &batch {
            self.left.mark(m);
        }
        self.save()
    }

    fn forget_message(&mut self) {
        (self.left.msg_ts, self.left.msg_at, self.left.msg_len, self.left.msg_text) = (String::new(), 0, 0, String::new());
    }

    /// End the message being written (a stream is stopped, leaving the session at `status`); the
    /// next piece starts a new one.
    async fn close(&mut self, status: SessionStatus) -> Step {
        if self.left.streaming() && !self.left.msg_ts.is_empty() {
            match self.at.client.stop_stream(self.at.token, self.at.channel, &self.left.msg_ts, &[], status).await {
                Ok(()) => {}
                Err(e) if e.transient() => return Err(failed(e)),
                Err(e) => tracing::debug!(error = %e, "stopping a stream"),
            }
        }
        self.forget_message();
        self.save()
    }

    /// Set the session's status when it isn't (`processing` again before Slack's hour is up).
    async fn status(&mut self, want: SessionStatus, must: bool) -> Step {
        let now = code_sql::now_ms();
        let again = want == SessionStatus::Processing && now - self.left.status_at > PROCESSING_AGAIN_MS;
        if self.left.status == want.as_str() && !again && !must {
            return Ok(());
        }
        match self.at.status(want).await {
            Ok(()) => {}
            Err(e) if must && e.transient() => return Err(failed(e)),
            Err(_) => {}
        }
        (self.left.status, self.left.status_at) = (want.as_str().into(), now);
        self.save()
    }
}

/// `slack.agent_follow`: one look at the turn, and what's new of it said in its conversation.
pub(super) async fn follow(code: &Arc<Code>, install: &Install, payload: &str) -> Handled {
    let p: Value = serde_json::from_str(payload).unwrap_or_default();
    let Some(turn) = p["turn"].as_str() else { return Handled::Fail("a follower without its turn".into()) };
    let Some((_, client)) = code.slack() else { return Handled::Retry("Slack isn't configured on this node".into()) };
    let Some(token) = install.token(code) else { return Handled::Fail("the install's token can't be opened (ROLL_SECRET_KEY)".into()) };
    let Some(t) = turn_of(code, turn) else { return Handled::Done };
    let left = match Left::load(code, &install.id, turn) {
        Ok(l) => l,
        Err(e) => return Handled::Retry(e.to_string()),
    };
    if left.said["end"] == true {
        return Handled::Done;
    }
    let mut f = Follower { code, at: Conversation { client, token: &token, channel: &t.channel, thread: &t.thread_ts }, left };
    // Long past its end and still not said: leave the conversation ready, and stop trying.
    if t.ended_at.is_some_and(|e| code_sql::now_ms() / 1000 - e > GIVE_UP_S) {
        let _ = f.at.status(SessionStatus::Active).await;
        return Handled::Done;
    }
    match look(code, &mut f, turn, &t).await {
        Ok(h) | Err(h) => h,
    }
}

async fn look(code: &Arc<Code>, f: &mut Follower<'_>, turn: &str, t: &Turn) -> Step<Handled> {
    let ended = t.ended_at.is_some();
    // What the run said and did since the last look.
    let mut pieces: Vec<(Piece, Mark)> = Vec::new();
    let mut streamed = String::new();
    let mut lead = f.left.anything_said();
    if let (Some(m), Some(th), Some(r)) = (&t.machine, &t.thread_id, &t.run_id) {
        for s in crate::bots::turn::said(code, m, th, r) {
            match s {
                Said::Text { node, text } => {
                    streamed.push_str(&text);
                    streamed.push('\n');
                    let sent = f.left.text_sent(&node);
                    let total = text.chars().count();
                    // A `]` waits for what follows it (a link's target is shown: `](` is escaped).
                    let upto = if !ended && text.ends_with(']') { total - 1 } else { total };
                    if upto <= sent {
                        continue;
                    }
                    let new: String = text.chars().skip(sent).take(upto - sent).collect();
                    let new = if sent == 0 && lead { format!("\n\n{new}") } else { new };
                    lead = true;
                    let parts = pieces_of(&new);
                    let last = parts.len() - 1;
                    let mut at = sent;
                    for (i, part) in parts.into_iter().enumerate() {
                        at = if i == last { upto } else { at + part.chars().count() };
                        pieces.push((Piece::Text { text: part, italic: false }, Mark::Text(node.clone(), at.min(upto))));
                    }
                }
                Said::Step { node, title, status } => {
                    let s = task_status(status);
                    if f.left.said["s"][node.as_str()] != status_name(s) {
                        lead = true;
                        pieces.push((Piece::Step { id: node.clone(), title, status: s }, Mark::Step(node, s)));
                    }
                }
            }
        }
    }
    if t.state == "held" {
        let why = t.reason_text.clone().unwrap_or_else(|| "It's waiting its turn.".into());
        if f.left.said["held"] != why.as_str() {
            let text = if lead { format!("\n\n{why}") } else { why.clone() };
            pieces.push((Piece::Text { text, italic: true }, Mark::Held(why)));
        }
    }
    let requests = crate::bots::requests::of_session(code, &t.session).unwrap_or_default();
    let open: Vec<_> = requests.iter().filter(|r| r.turn.as_deref() == Some(turn) && r.state == "open" && r.for_user.as_deref().is_none_or(|u| u == t.person)).collect();
    let want = match t.state.as_str() {
        _ if !open.is_empty() => SessionStatus::Suspended,
        _ if ended => SessionStatus::Active,
        "held" | "stopping" => SessionStatus::Active,
        _ => SessionStatus::Processing,
    };
    if !pieces.is_empty() {
        f.write(pieces).await?;
    }
    // The bot's requests, each a card once; one answered elsewhere says so.
    for r in &requests {
        let key = format!("slack:agent-card:{}", r.id);
        match super::mark(code, &key) {
            None if open.iter().any(|o| o.id == r.id) => {
                f.close(want).await?;
                let card = request_card(&code.config.web_url, r);
                let m = Message { channel: t.channel.clone(), text: card.text(), blocks: Some(wire::blocks::request(&card)), thread_ts: Some(t.thread_ts.clone()) };
                let posted = f.at.client.post_message(f.at.token, &m).await.map_err(failed)?;
                super::set_mark(code, &key, &posted.ts);
            }
            Some(ts) if !ts.ends_with("|done") && r.state != "open" => {
                let by = r.answered_by.as_deref().map(|u| code.owner_name_of(u)).unwrap_or_else(|| "someone".into());
                let card = answered_card(r, &format!("@{by}"), &answer_words(r));
                let m = Message { channel: t.channel.clone(), text: card.text(), blocks: Some(wire::blocks::request(&card)), thread_ts: None };
                if let Err(e) = f.at.client.update_message(f.at.token, &t.channel, &ts, &m).await {
                    tracing::debug!(error = %e, "an answered request's card");
                }
                super::set_mark(code, &key, &format!("{ts}|done"));
            }
            _ => {}
        }
    }
    if ended {
        let end = ending(code, turn, &streamed, f.left.anything_said());
        f.write(end).await?;
        f.close(want).await?;
        f.status(want, true).await?;
        f.left.mark(&Mark::End);
        f.save()?;
        return Ok(Handled::Done);
    }
    if t.state == "held" {
        f.close(want).await?;
    }
    f.status(want, false).await?;
    Ok(Handled::Again(if t.state == "held" { HELD_TICK_MS } else { TICK_MS }))
}

/// How a turn ends in its conversation: the report's summary (unless the bot already wrote it),
/// what it changed and left, and its chat in roll.
fn ending(code: &Code, turn: &str, streamed: &str, lead: bool) -> Vec<(Piece, Mark)> {
    let Some(r) = bots::report(code, turn) else { return vec![(Piece::Text { text: String::new(), italic: false }, Mark::End)] };
    let mut lines = Vec::new();
    if !squash(streamed).contains(&squash(&r.summary)) {
        lines.push(r.summary.clone());
    }
    if let Some((branch, n, pushed)) = &r.changed {
        lines.push(format!("Changed {branch}: {n} commit{}, {}.", if *n == 1 { "" } else { "s" }, if *pushed { "pushed" } else { "not pushed" }));
    }
    lines.extend(r.left.iter().map(|l| format!("• Left: {l}")));
    let mut out = Vec::new();
    if !lines.is_empty() {
        let text = lines.join("\n");
        let text = if lead { format!("\n\n{text}") } else { text };
        out.extend(pieces_of(&text).into_iter().map(|p| (Piece::Text { text: p, italic: false }, Mark::None)));
    }
    out.push((Piece::Link { label: format!("Open your chat with @{} in roll", r.handle), url: r.url }, Mark::None));
    out
}

// ── the bot's requests ──

/// Where a person answers a request in roll.
fn answered_in(web: &str) -> String {
    format!("{}/dashboard/bots/inbox", web.trim_end_matches('/'))
}

/// A request's card: its options as buttons, or one that opens a box for words. An approval the
/// card can't show whole has no yes on it, only where to see it: nobody approves what they couldn't
/// read.
fn request_card(web: &str, r: &crate::bots::requests::RequestRow) -> RequestCard {
    let p = &r.payload;
    let title = p["title"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or("The bot asks").to_string();
    let mut detail = p["body"].as_str().filter(|b| !b.trim().is_empty()).map(str::to_string);
    for (said, key) in [("Environment", "environment"), ("Folder", "folder"), ("For the session", "for_session")] {
        if let (Some(d), Some(v)) = (&mut detail, p["data"][key].as_str()) {
            d.push_str(&format!("\n\n{said}: {v}"));
        }
    }
    let mut choices: Vec<Choice> = p["options"]
        .as_array()
        .into_iter()
        .flatten()
        // What a yes for the session lets through is said, or it isn't offered here (`super::cards`).
        .filter(|o| o["id"] != "accept_for_session" || p["data"]["for_session"].is_string())
        .filter_map(|o| {
            let id = o["id"].as_str()?;
            let style = if o["primary"] == true { ChoiceStyle::Primary } else { ChoiceStyle::Default };
            Some(Choice { label: o["label"].as_str().unwrap_or(id).to_string(), value: format!("rb:{}:{id}", r.id), style })
        })
        .collect();
    if r.kind != "credential" {
        choices.push(Choice { label: "Answer in words".into(), value: format!("rb:{}:~", r.id), style: if choices.is_empty() { ChoiceStyle::Primary } else { ChoiceStyle::Default } });
    }
    let mut card = RequestCard { title, detail, kind: RequestKind::Approval { choices } };
    // An agent's or the platform's ask says whether it's shown whole: one from an older roll doesn't,
    // so it counts as not.
    let unsaid = r.kind == "approval" && (p["data"]["for"] == "thread" || p["data"]["for"] == "platform") && p["data"]["partial"] != false;
    // A plan's card counts its issues: what they are is in roll.
    if r.kind == "plan" || unsaid || !card.is_whole() {
        let start = code_chat::card::start_of(&card.detail.take().unwrap_or_default());
        card.detail = Some(format!("Not all of it is shown here. Open it in roll to see it, and answer there: {}\n\n{start}", answered_in(web)));
        if r.kind != "question"
            && let RequestKind::Approval { choices } = &mut card.kind
        {
            choices.retain(|c| parse_value(&c.value).is_some_and(|(_, option)| matches!(option, "decline" | "revise" | "~")));
        }
    }
    card
}

fn answered_card(r: &crate::bots::requests::RequestRow, by: &str, answer: &str) -> RequestCard {
    let title = r.payload["title"].as_str().unwrap_or("The bot asked").to_string();
    RequestCard { title, detail: None, kind: RequestKind::Answered { by: by.into(), answer: answer.into() } }
}

/// A request's answer, in a few words.
fn answer_words(r: &crate::bots::requests::RequestRow) -> String {
    let a = r.answer.clone().unwrap_or(Value::Null);
    let option = a["option"].as_str().and_then(|o| r.payload["options"].as_array()?.iter().find(|x| x["id"] == o)?["label"].as_str().map(str::to_string));
    match (option, a["text"].as_str()) {
        (Some(o), _) => o,
        (None, Some(t)) => crate::bots::turn::first_line(t, 200),
        _ => r.state.clone(),
    }
}

/// A card's button: the request and the option (`~`: words).
pub(super) fn parse_value(v: &str) -> Option<(&str, &str)> {
    v.strip_prefix("rb:")?.split_once(':')
}

/// Who pressed a card's button, where.
pub(super) struct Press<'a> {
    pub user: &'a str,
    pub user_name: &'a str,
    pub channel: &'a str,
    /// The card's message.
    pub ts: &'a str,
    pub trigger: &'a str,
}

/// A press on a bot request's card: answered as the person who pressed, through the API.
pub(super) async fn pressed(code: &Arc<Code>, client: &Client, token: &str, install: &Install, (request, option): (&str, &str), p: &Press<'_>) -> Handled {
    let person = match super::product::presser(code, install, p.user, p.user_name) {
        Ok(person) => person,
        Err(tell) => {
            let _ = client.post_ephemeral(token, p.channel, p.user, &tell).await;
            return Handled::Done;
        }
    };
    let Ok(Some(r)) = crate::bots::requests::by_id(code, request) else { return Handled::Done };
    if option == "~" {
        let view = wire::blocks::text_modal(ANSWER_MODAL, &format!("{request}|{}|{}", p.channel, p.ts), "Answer", "Your answer");
        return match client.open_view(token, p.trigger, &view).await {
            Ok(()) => Handled::Done,
            Err(e) => failed(e),
        };
    }
    let label = r.payload["options"].as_array().and_then(|l| l.iter().find(|o| o["id"] == option)).and_then(|o| o["label"].as_str()).unwrap_or(option).to_string();
    // A card from an older roll has a yes on it whatever it shows.
    let card = request_card(&code.config.web_url, &r);
    let given = r.payload["options"].as_array().is_some_and(|l| l.iter().any(|o| o["id"] == option));
    if given && r.state == "open" && !matches!(&card.kind, RequestKind::Approval { choices } if choices.iter().any(|c| parse_value(&c.value) == Some((request, option)))) {
        let tell = format!("This card doesn't show all of what it does. Open it in roll to see it, and answer there: {}", answered_in(&code.config.web_url));
        let _ = client.post_ephemeral(token, p.channel, p.user, &tell).await;
        return Handled::Done;
    }
    let to = Answering { code, client, token, person: &person, user: p.user, name: p.user_name, channel: p.channel, ts: p.ts };
    to.answer(&r, json!({ "option": option }), &label).await
}

/// The words a person typed in the answer box.
pub(super) async fn answered_in_words(code: &Arc<Code>, client: &Client, token: &str, install: &Install, v: &ViewSubmission) -> Handled {
    let mut meta = v.private_metadata.splitn(3, '|');
    let (Some(request), Some(channel), Some(ts)) = (meta.next(), meta.next(), meta.next()) else { return Handled::Done };
    let text: String = v.state.iter().filter(|s| s.action_id == "roll.text").flat_map(|s| s.values.clone()).collect::<Vec<_>>().join("\n");
    if text.trim().is_empty() {
        return Handled::Done;
    }
    let person = match super::product::presser(code, install, &v.user_id, &v.user_id) {
        Ok(person) => person,
        Err(tell) => {
            let _ = client.post_ephemeral(token, channel, &v.user_id, &tell).await;
            return Handled::Done;
        }
    };
    let Ok(Some(r)) = crate::bots::requests::by_id(code, request) else { return Handled::Done };
    let name = client.user_name(token, &v.user_id).await.unwrap_or_else(|_| "someone".into());
    let to = Answering { code, client, token, person: &person, user: &v.user_id, name: &name, channel, ts };
    to.answer(&r, json!({ "text": text }), &crate::bots::turn::first_line(&text, 200)).await
}

/// An answer to a request, made as a person.
struct Answering<'a> {
    code: &'a Arc<Code>,
    client: &'a Client,
    token: &'a str,
    person: &'a str,
    user: &'a str,
    /// What Slack calls them (the card says who answered; nobody is mentioned).
    name: &'a str,
    channel: &'a str,
    ts: &'a str,
}

impl Answering<'_> {
    async fn answer(&self, r: &crate::bots::requests::RequestRow, body: Value, words: &str) -> Handled {
        let Some((owner, _)) = bots::session_bot(self.code, &r.session) else { return Handled::Done };
        let (status, v) = self.code.as_person(self.person, Method::POST, &format!("/v1/code/agents/{owner}/bots/requests/{}/answer", r.id), Some(body)).await;
        if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
            return Handled::Retry(format!("answering {}: {status}", r.id));
        }
        if !status.is_success() {
            let why = v["error"].as_str().unwrap_or("it gave no reason");
            let _ = self.client.post_ephemeral(self.token, self.channel, self.user, &format!("roll couldn't answer: {why}")).await;
            return Handled::Done;
        }
        let card = answered_card(r, self.name, words);
        let m = Message { channel: self.channel.into(), text: card.text(), blocks: Some(wire::blocks::request(&card)), thread_ts: None };
        if let Err(e) = self.client.update_message(self.token, self.channel, self.ts, &m).await {
            tracing::debug!(error = %e, "an answered request's card");
        }
        super::set_mark(self.code, &format!("slack:agent-card:{}", r.id), &format!("{}|done", self.ts));
        Handled::Done
    }
}

// ── Slack's other agent events ──

/// The stop button: the bot's turn under way stops, as the person who pressed it, and the
/// conversation is ready again at once (Slack leaves the status to the app).
pub(super) async fn on_stopped(code: &Arc<Code>, client: &Client, token: &str, install: &Install, s: &SessionStopped) -> Handled {
    let at = Conversation { client, token, channel: &s.channel, thread: &s.thread_ts };
    let Some(session) = bots::bound(code, &install.id, &s.channel, &s.thread_ts) else {
        let _ = at.status(SessionStatus::Active).await;
        return Handled::Done;
    };
    if !install.allows(&s.user) {
        return Handled::Done;
    }
    let person = match super::product::presser(code, install, &s.user, &s.user) {
        Ok(p) => p,
        Err(tell) => return at.say_then_ready(&tell).await,
    };
    let Some((owner, handle)) = bots::session_bot(code, &session) else { return Handled::Done };
    let (status, v) = code.as_person(&person, Method::POST, &format!("/v1/code/agents/{owner}/bots/{handle}/chat/stop"), None).await;
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        return Handled::Retry(format!("stopping @{handle}: {status}"));
    }
    if !status.is_success() {
        return at.say_then_ready(&format!("roll couldn't stop @{handle}: {}", v["error"].as_str().unwrap_or("it gave no reason"))).await;
    }
    let _ = at.status(SessionStatus::Active).await;
    Handled::Done
}

/// A conversation renamed: by the person (roll keeps their title), or by roll (nothing to do).
pub(super) fn on_title_changed(code: &Code, install: &Install, t: &TitleChanged) -> Handled {
    let ours: Option<String> = code
        .db
        .sql()
        .query_row("SELECT title FROM chat_agent_threads WHERE install_id = ? AND channel = ? AND thread_ts = ?", params![install.id, t.channel, t.thread_ts], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    if ours.as_deref() == Some(t.title.as_str()) || t.thread_ts.is_empty() {
        return Handled::Done;
    }
    let kept = code.db.sql().execute(
        "INSERT INTO chat_agent_threads (install_id, channel, thread_ts, user_id, title, kept, created_at) VALUES (?, ?, ?, ?, ?, 1, ?) \
         ON CONFLICT (install_id, channel, thread_ts) DO UPDATE SET title = excluded.title, kept = 1",
        params![install.id, t.channel, t.thread_ts, t.user, t.title, code_sql::now_ms()],
    );
    match kept {
        Ok(_) => Handled::Done,
        Err(e) => Handled::Retry(e.to_string()),
    }
}

/// The Messages tab opened: its suggested prompts are the bots the person can talk to (a member
/// roll knows only; at most every ten minutes).
pub(super) async fn on_home_opened(code: &Arc<Code>, client: &Client, token: &str, install: &Install, h: &HomeOpened) -> Handled {
    if h.tab != "messages" || h.channel.is_empty() || !install.allows(&h.user) {
        return Handled::Done;
    }
    let key = format!("slack:agent-prompts:{}:{}", install.id, h.user);
    let now = code_sql::now_ms();
    if super::mark(code, &key).and_then(|m| m.parse::<i64>().ok()).is_some_and(|at| now - at < PROMPTS_EVERY_MS) {
        return Handled::Done;
    }
    let (Ok(Some(person)), Some(owner)) = (code.chat_person(&install.id, &h.user), code.db.owner_by_id(&install.owner_id).ok().flatten()) else { return Handled::Done };
    let (status, v) = code.as_person(&person, Method::GET, &format!("/v1/code/agents/{}/bots", owner.name), None).await;
    if status.is_server_error() {
        return Handled::Retry(format!("listing {}'s bots: {status}", owner.name));
    }
    let prompts: Vec<Prompt> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b["handle"].as_str())
        .take(code_chat::slack::agent::MAX_PROMPTS)
        .map(|h| Prompt { title: format!("Ask @{h}"), message: format!("@{h} what can you help me with?") })
        .collect();
    if prompts.is_empty() {
        return Handled::Done;
    }
    match client.set_suggested_prompts(token, &h.channel, "Talk to your roll bots", &prompts).await {
        Err(e) if e.transient() => return Handled::Retry(e.to_string()),
        Err(e) => tracing::debug!(error = %e, "suggested prompts"),
        Ok(()) => {}
    }
    super::set_mark(code, &key, &now.to_string());
    Handled::Done
}

// ── never spinning ──

/// After a follower gave up: one more action that only leaves the conversation ready.
pub(super) fn gave_up(code: &Arc<Code>, install_id: &str, payload: &str) {
    let Some(turn) = serde_json::from_str::<Value>(payload).ok().and_then(|p| p["turn"].as_str().map(str::to_string)) else { return };
    match super::record_action(code, &format!("agent-idle:{turn}"), install_id, IDLE, payload) {
        Ok(Some((id, until))) => super::spawn_action(code, id, until),
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, "queueing an agent session's last status"),
    }
}

/// `slack.agent_idle`: the conversation is `active`.
pub(super) async fn idle(code: &Arc<Code>, install: &Install, payload: &str) -> Handled {
    let p: Value = serde_json::from_str(payload).unwrap_or_default();
    let Some(t) = p["turn"].as_str().and_then(|turn| turn_of(code, turn)) else { return Handled::Done };
    let Some((_, client)) = code.slack() else { return Handled::Retry("Slack isn't configured on this node".into()) };
    let Some(token) = install.token(code) else { return Handled::Fail("the install's token can't be opened (ROLL_SECRET_KEY)".into()) };
    match (Conversation { client, token: &token, channel: &t.channel, thread: &t.thread_ts }).status(SessionStatus::Active).await {
        Err(e) if e.transient() => Handled::Retry(e.to_string()),
        _ => Handled::Done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_output_mentions_nobody_and_hides_no_link() {
        assert_eq!(md("hi <@U1> <!channel> & [docs](https://evil.example)"), "hi &lt;@U1&gt; &lt;!channel&gt; &amp; [docs]\\(https://evil.example)");
        assert_eq!(Piece::Link { label: "Open".into(), url: "https://roll.sh/dashboard".into() }.chunk(), Chunk::MarkdownText { text: "\n\n[Open](https://roll.sh/dashboard)".into() });
        assert_eq!(parse_value("rb:brq_1:accept"), Some(("brq_1", "accept")));
        assert_eq!(parse_value("r:card:d0"), None);
        assert_eq!(pieces_of(&"x".repeat(PIECE_MAX + 1)).len(), 2);
    }

    #[test]
    fn a_bots_card_has_a_yes_only_when_it_shows_all_of_it() {
        let offered = |kind: &str, body: String, data: Value| {
            let options = ["accept", "accept_for_session", "decline"].map(|id| json!({ "id": id, "label": id }));
            let r = crate::bots::requests::RequestRow {
                id: "brq_1".into(),
                session: "bse_1".into(),
                turn: None,
                kind: kind.into(),
                for_user: None,
                payload: json!({ "title": "Run ls", "body": body, "options": options, "data": data }),
                state: "open".into(),
                answer: None,
                answer_turn: None,
                answered_by: None,
                deadline: None,
                on_deadline: None,
                created_at: 0,
                answered_at: None,
            };
            let RequestKind::Approval { choices } = request_card("https://roll.sh", &r).kind else { panic!() };
            choices.iter().filter_map(|c| parse_value(&c.value).map(|(_, o)| o.to_string())).collect::<Vec<_>>()
        };
        let ls = || "```\nls\n```".to_string();
        assert_eq!(offered("approval", ls(), json!({ "for": "thread", "partial": false, "for_session": "ls *" })), ["accept", "accept_for_session", "decline", "~"]);
        // The session's yes isn't said, one from an older roll, one that says it's cut, one too long, a plan.
        assert_eq!(offered("approval", ls(), json!({ "for": "thread", "partial": false })), ["accept", "decline", "~"]);
        assert_eq!(offered("approval", ls(), json!({ "for": "thread" })), ["decline", "~"]);
        assert_eq!(offered("approval", ls(), json!({ "for": "platform", "partial": true })), ["decline", "~"]);
        assert_eq!(offered("approval", "a".repeat(4_000), json!({ "for": "thread", "partial": false })), ["decline", "~"]);
        assert_eq!(offered("plan", ls(), json!({})), ["decline", "~"]);
    }
}
