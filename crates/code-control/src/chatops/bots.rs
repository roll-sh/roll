//! A bot asked from chat (docs/code/chatops.md, "Asking a bot"; docs/code/bots.md §8.6): a
//! mention of a bot (`@rev …`, `@owner/rev …`) in Slack, or `/roll prompt: @rev …` in Discord,
//! opens a chat session with it as the person who wrote it, and its report comes back to the
//! thread.
//!
//! - **As the person.** Only the install's members, and only once they linked their chat identity
//!   to their roll account themselves ([`super::product`]); the session is opened through the API
//!   as that person ([`Code::as_person`]: rolld's gate decides it as their session would be, now),
//!   so who may ask which bot is the bots API's own.
//! - **The thread** is bound to the session (`chat_bot_threads`): a reply there is a message to
//!   the session, as whoever wrote the reply (Slack; Discord's bot sees no messages).
//! - **The report** is queued as a chat action (`<platform>.bot_report`, keyed by the turn) in the
//!   write that ends the turn, so it goes out once, from whichever node's worker claims it, and is
//!   tried again when the platform fails.
//! - The bot's words are model output: escaped for the platform, never mentioning anyone.
//! - In Slack's agent conversations (Rollie, [`super::agent`]) the same chat is followed live
//!   instead: the turn's report goes out with its streamed answer, not as a message of its own.

use super::{Handled, Install, Platform};
use crate::Code;
use axum::body::Body as AxumBody;
use axum::http::{Method, Request, StatusCode};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

pub(crate) const SCHEMA: &str = r#"
-- A chat thread a bot's session answers in: replies there are messages to it.
CREATE TABLE IF NOT EXISTS chat_bot_threads (
    id TEXT PRIMARY KEY,
    install_id TEXT NOT NULL,
    channel TEXT NOT NULL,
    -- Slack's thread_ts; in Discord the interaction's id (no replies come back from there).
    thread_ts TEXT NOT NULL,
    session_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE (install_id, channel, thread_ts)
);
CREATE INDEX IF NOT EXISTS chat_bot_threads_session ON chat_bot_threads (session_id);
"#;

/// The most of an answer read back from the API.
const MAX_ANSWER: usize = 1 << 20;
/// The most of a report said in chat (Slack's text limit is 40,000; Discord's 2,000).
const SLACK_MAX: usize = 3_500;
const DISCORD_MAX: usize = 1_800;

/// A bot a chat message asks: the first mention in it that names a bot of the install's owner,
/// or `owner/handle`.
pub(super) fn asked(code: &Code, install: &Install, text: &str) -> Option<(String, String)> {
    let owner = code.db.owner_by_id(&install.owner_id).ok().flatten()?;
    for m in crate::bots::mentions::mentions(text) {
        let (owner_name, owner_id) = match &m.owner {
            None => (owner.name.clone(), owner.id.clone()),
            Some(o) => match code.db.owner(o) {
                Ok(Some(row)) => (row.name, row.id),
                _ => continue,
            },
        };
        if let Ok(Some(b)) = crate::bots::bot_by_handle(code.db.sql(), &owner_id, &m.handle) {
            return Some((owner_name, b.handle));
        }
    }
    None
}

/// A session bound to a chat thread.
pub(super) fn bound(code: &Code, install: &str, channel: &str, thread_ts: &str) -> Option<String> {
    code.db.sql().query_row("SELECT session_id FROM chat_bot_threads WHERE install_id = ? AND channel = ? AND thread_ts = ?", params![install, channel, thread_ts], |r| r.get(0)).optional().ok().flatten()
}

/// What asking from chat came to.
pub(super) enum Asked {
    /// A message in the person's chat: its turn (a new one, or the one it steered).
    Sent { session: String, turn: String },
    /// The thread's session is gone: nothing to do.
    Gone,
    /// Said to the person alone (why not, or how to link their account).
    Tell(String),
    /// Try again later.
    Retry(String),
}

/// Where a chat message came from.
pub(super) struct From<'a> {
    pub install: &'a Install,
    pub channel: &'a str,
    /// The thread the session answers in.
    pub thread: &'a str,
    pub user: &'a str,
    pub user_name: &'a str,
    /// The platform's id for the message: the turn's key.
    pub key: &'a str,
}

/// Ask `owner/handle` as the person who wrote `text`: a message in their chat with the bot
/// (docs/code/bots.md §2.1), and the thread bound to the bot, so replies there are messages too.
pub(super) async fn ask(code: &Arc<Code>, from: &From<'_>, (owner, handle): (&str, &str), text: &str) -> Asked {
    let person = match super::product::presser(code, from.install, from.user, from.user_name) {
        Ok(p) => p,
        Err(tell) => return Asked::Tell(tell),
    };
    let body = json!({ "message": text, "key": format!("{}:{}", from.install.platform.as_str(), from.key) });
    let (status, v) = code.as_person(&person, Method::POST, &format!("/v1/code/agents/{owner}/bots/{handle}/chat"), Some(body)).await;
    let (Some(session), Some(turn)) = (v["session"].as_str().filter(|_| status.is_success()), v["id"].as_str()) else { return refused(status, &v, &format!("roll didn't ask @{handle}")) };
    bind(code, from, session, turn)
}

/// The thread bound to the chat the turn is in, and the turn to the thread (its report goes there);
/// a turn that ended before that reports now.
fn bind(code: &Arc<Code>, from: &From<'_>, session: &str, turn: &str) -> Asked {
    let (install, channel, thread) = (from.install.id.clone(), from.channel.to_string(), from.thread.to_string());
    let bound = code.db.write(|c| {
        c.execute(
            "INSERT INTO chat_bot_threads (id, install_id, channel, thread_ts, session_id, created_at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (install_id, channel, thread_ts) DO NOTHING",
            params![crate::new_id("cbt"), install, channel, thread, session, code_sql::now_ms()],
        )?;
        let binding: String = c.query_row("SELECT id FROM chat_bot_threads WHERE install_id = ? AND channel = ? AND thread_ts = ?", params![install, channel, thread], |r| r.get(0))?;
        c.execute("UPDATE bot_turns SET chat_thread = ? WHERE id = ? AND chat_thread IS NULL", params![binding, turn])?;
        let ended: bool = c.query_row("SELECT ended_at IS NOT NULL FROM bot_turns WHERE id = ?", [turn], |r| r.get(0))?;
        if ended {
            queue_report(c, turn)?;
        }
        Ok(ended)
    });
    match bound {
        Ok(ended) => {
            if ended {
                send_reports(code, turn);
            }
            Asked::Sent { session: session.to_string(), turn: turn.to_string() }
        }
        Err(e) => Asked::Retry(e.to_string()),
    }
}

/// A reply in a bound thread: a message to the bot in the chat of the person who wrote it.
pub(super) async fn reply(code: &Arc<Code>, from: &From<'_>, session: &str, text: &str) -> Asked {
    let person = match super::product::presser(code, from.install, from.user, from.user_name) {
        Ok(p) => p,
        Err(tell) => return Asked::Tell(tell),
    };
    let Some((owner, handle)) = session_bot(code, session) else { return Asked::Gone };
    let body = json!({ "message": text, "key": format!("{}:{}", from.install.platform.as_str(), from.key) });
    let (status, v) = code.as_person(&person, Method::POST, &format!("/v1/code/agents/{owner}/bots/{handle}/chat"), Some(body)).await;
    match (v["session"].as_str().filter(|_| status.is_success()), v["id"].as_str()) {
        (Some(chat), Some(turn)) => bind(code, from, chat, turn),
        _ => refused(status, &v, &format!("roll didn't pass that on to @{handle}")),
    }
}

/// The bot a session is with: its owner's name and its handle.
pub(super) fn session_bot(code: &Code, session: &str) -> Option<(String, String)> {
    code.db
        .sql()
        .query_row(
            "SELECT o.name, b.handle FROM bot_sessions s JOIN bots b ON b.id = s.bot_id JOIN owners o ON o.id = b.owner_id WHERE s.id = ?",
            [session],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .ok()
        .flatten()
}

pub(super) fn refused(status: StatusCode, v: &Value, what: &str) -> Asked {
    let why = v["error"].as_str().unwrap_or("it gave no reason");
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        return Asked::Retry(format!("{what}: {status} {why}"));
    }
    Asked::Tell(format!("{what}: {why}"))
}

/// In the write that ends a turn: its report, queued for the Slack or Discord thread it was asked
/// from (`bot_turns.chat_thread`). A Slack agent conversation's turn is followed instead (its
/// follower, made now if the turn had none, ends it with the report).
pub(crate) fn queue_report(c: &Conn<'_>, turn: &str) -> code_sql::Result<()> {
    let bound: Option<(String, String, String, String, bool)> = c
        .query_row(
            "SELECT t.install_id, i.platform, t.channel, t.thread_ts, \
             EXISTS (SELECT 1 FROM chat_agent_threads a WHERE a.install_id = t.install_id AND a.channel = t.channel AND a.thread_ts = t.thread_ts) \
             FROM bot_turns bt JOIN chat_bot_threads t ON t.id = bt.chat_thread JOIN chat_installs i ON i.id = t.install_id WHERE bt.id = ?",
            [turn],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((install, platform, channel, thread, agent)) = bound else { return Ok(()) };
    if agent {
        return super::agent::queue_follow(c, &install, turn);
    }
    let now = code_sql::now_ms();
    let payload = json!({ "turn": turn, "channel": channel, "thread": thread }).to_string();
    c.wake("roll_chat_actions");
    c.execute(
        "INSERT INTO chat_actions (id, key, install_id, kind, payload, state, attempts, next_at, created_at) VALUES (?, ?, ?, ?, ?, 'pending', 0, ?, ?) ON CONFLICT (key) DO NOTHING",
        params![crate::new_id("cha"), format!("bot-report:{turn}"), install, format!("{platform}.bot_report"), payload, now, now],
    )?;
    Ok(())
}

/// A platform's `bold` and `escape`.
type Markup = (fn(&str) -> String, fn(&str) -> String);
/// A turn's state, reason, report, bot handle and owner name.
type ReportRow = (String, Option<String>, Option<String>, String, String);

/// A turn's report, in parts, as plain text (each platform escapes it).
pub(super) struct Report {
    pub handle: String,
    /// The bot's summary, or why it didn't get there.
    pub summary: String,
    /// The branch it changed, its commits, and whether they're pushed.
    pub changed: Option<(String, u64, bool)>,
    /// What it left for someone else.
    pub left: Vec<String>,
    /// The bot's page (a thread's turns are its person's chat with the bot: it opens on it).
    pub url: String,
}

impl Report {
    /// "Changed `branch`: 2 commits, pushed.", with `escape` the platform's.
    pub fn changed_line(&self, escape: fn(&str) -> String) -> Option<String> {
        let (branch, n, pushed) = self.changed.as_ref()?;
        let pushed = if *pushed { "pushed" } else { "not pushed" };
        Some(format!("Changed `{}`: {n} commit{}, {pushed}.", escape(branch), if *n == 1 { "" } else { "s" }))
    }
}

/// A turn's report, read back.
pub(super) fn report(code: &Code, turn: &str) -> Option<Report> {
    let row: Option<ReportRow> = code
        .db
        .sql()
        .query_row(
            "SELECT t.state, t.reason_text, t.report, b.handle, o.name FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id \
             JOIN bots b ON b.id = s.bot_id JOIN owners o ON o.id = b.owner_id WHERE t.id = ?",
            [turn],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .ok()
        .flatten();
    let (state, reason, report, handle, owner) = row?;
    let report: Value = report.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or(Value::Null);
    let summary = match report["summary"].as_str().filter(|s| !s.trim().is_empty()) {
        Some(s) => s.trim().to_string(),
        None => reason.unwrap_or_else(|| (if state == "done" { "Done." } else { "It stopped without a report." }).to_string()),
    };
    let changed = report["changed"]["branch"].as_str().map(|b| (b.to_string(), report["changed"]["commits"].as_u64().unwrap_or(0), report["changed"]["pushed"].as_bool() == Some(true)));
    let left = report["left"].as_array().into_iter().flatten().filter_map(Value::as_str).take(10).map(str::to_string).collect();
    let url = format!("{}/dashboard/bots/{owner}/{handle}", code.config.web_url.trim_end_matches('/'));
    Some(Report { handle, summary, changed, left, url })
}

/// What a turn's report says in chat, as `bold` and `escape` write it for the platform: who, the
/// bot's summary (or why it didn't get there), what it changed, what it left, and the bot's page.
fn report_text(code: &Code, turn: &str, (bold, escape): Markup, max: usize) -> Option<String> {
    let r = report(code, turn)?;
    let mut lines = vec![escape(&r.summary)];
    lines.extend(r.changed_line(escape));
    lines.extend(r.left.iter().map(|l| format!("• Left: {}", escape(l))));
    let mut text = lines.join("\n");
    if text.len() > max {
        let mut cut = max;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push('…');
    }
    Some(format!("{}: {text}\n{}", bold(&format!("@{}", r.handle)), r.url))
}

/// A report, posted: `<platform>.bot_report`.
pub(super) async fn post_report(code: &Arc<Code>, install: &Install, payload: &str) -> Handled {
    let p: Value = serde_json::from_str(payload).unwrap_or_default();
    let (Some(turn), Some(channel), Some(thread)) = (p["turn"].as_str(), p["channel"].as_str(), p["thread"].as_str()) else {
        return Handled::Fail("a report's action without its turn".into());
    };
    match install.platform {
        Platform::Slack => {
            let Some((_, client)) = code.slack() else { return Handled::Retry("Slack isn't configured on this node".into()) };
            let Some(token) = install.token(code) else { return Handled::Fail("the install's token can't be opened (ROLL_SECRET_KEY)".into()) };
            let Some(text) = report_text(code, turn, (|s| format!("*{s}*"), super::slack::slack_escape), SLACK_MAX) else { return Handled::Done };
            let m = code_chat::slack::Message { channel: channel.into(), text, blocks: None, thread_ts: Some(thread.into()) };
            match client.post_message(&token, &m).await {
                Ok(_) => Handled::Done,
                Err(e) if e.transient() => Handled::Retry(e.to_string()),
                Err(e) => Handled::Fail(e.to_string()),
            }
        }
        Platform::Discord => {
            let Some((_, client)) = code.discord() else { return Handled::Retry("Discord isn't configured on this node".into()) };
            let Some(text) = report_text(code, turn, (|s| format!("**{}**", discord_escape(s)), discord_escape), DISCORD_MAX) else { return Handled::Done };
            // Only a channel of this install's own server (one bot serves every install).
            if let Err(e) = super::access::in_guild(client, &install.team_id, channel).await {
                return Handled::Fail(e);
            }
            match client.create_message(channel, &json!({ "content": text, "allowed_mentions": { "parse": [] } })).await {
                Ok(_) => Handled::Done,
                Err(e) if e.transient() => Handled::Retry(e.to_string()),
                Err(e) => Handled::Fail(e.to_string()),
            }
        }
    }
}

/// Discord's markdown and mentions made plain text.
fn discord_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '\\' | '*' | '_' | '~' | '`' | '|' | '>' | '<' | '@' | '#' | '[' | ']' | '(' | ')') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

impl Code {
    /// Call the API as the person `person` (`usr_…`) for something they did where roll knows it
    /// was them without a session (a chat message from the chat identity they linked): through
    /// rolld's gate ([`roll_auth::ActAsPerson`], decided as their session would be, now). With no
    /// gate in front (roll code on its own), roll's accounts say who they are now and the API
    /// decides as their session; with neither, nobody acts so.
    pub(crate) async fn as_person(self: &Arc<Self>, person: &str, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let b = Request::builder().method(method).uri(path);
        let req = match body {
            Some(v) => b.header("content-type", "application/json").body(AxumBody::from(v.to_string())),
            None => b.body(AxumBody::empty()),
        };
        let Ok(mut req) = req else { return (StatusCode::BAD_REQUEST, json!({ "error": "bad request" })) };
        let router = match self.relay_api.get() {
            Some(gated) => {
                let who = roll_auth::ActAsPerson(person.into());
                req.extensions_mut().insert(roll_cluster::Acting(who.hop()));
                req.extensions_mut().insert(who);
                gated.clone()
            }
            None => {
                let Some(accounts) = self.chat_accounts.get().cloned() else {
                    return (StatusCode::FORBIDDEN, json!({ "error": "acting for a person from chat needs roll's accounts, which this deployment doesn't have" }));
                };
                let unavailable = |e: String| (StatusCode::SERVICE_UNAVAILABLE, json!({ "error": format!("roll's accounts are unavailable: {e}") }));
                match accounts.sessions.person(person).await {
                    Ok(Some(me)) => drop(req.extensions_mut().insert(me)),
                    Ok(None) => return (StatusCode::FORBIDDEN, json!({ "error": "the roll account this chat identity is linked to can't sign in" })),
                    Err(e) => return unavailable(e),
                }
                // The company's sign-in policy holds for an action with no session, as the gate's.
                match accounts.sessions.acting_lacks(person).await {
                    Ok(None) => {}
                    Ok(Some(_)) => return (StatusCode::FORBIDDEN, json!({ "error": "your company's sign-in policy needs a sign-in to roll for this" })),
                    Err(e) => return unavailable(e),
                }
                crate::api::router(self.clone())
            }
        };
        let resp = match router.oneshot(req).await {
            Ok(r) => r,
            Err(e) => match e {},
        };
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), MAX_ANSWER).await.unwrap_or_default();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
}

/// Send a turn's queued chat report now (the worker would at its next pass), or wake its agent
/// conversation's follower when it's due.
pub(crate) fn send_reports(code: &Code, turn: &str) {
    let Some(code) = code.me.upgrade() else { return };
    for key in [format!("bot-report:{turn}"), super::agent::follow_key(turn)] {
        let due: Option<(String, i64)> = code
            .db
            .sql()
            .query_row("SELECT id, next_at FROM chat_actions WHERE key = ? AND state = 'pending' AND next_at <= ?", params![key, code_sql::now_ms()], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()
            .flatten();
        if let Some((id, next_at)) = due {
            super::spawn_action(&code, id, next_at);
        }
    }
}
