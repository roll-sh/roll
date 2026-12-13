//! The bots' durable wake-ups (docs/code/bots.md §5.2, step 3). Whatever starts, steers or stops
//! a turn writes a `bot_inbox` row in its own write; the automations engine's round on the bot
//! owner's agents node takes the rows after `bot_inbox_cursor` ([`Code::bot_inbox_round`]),
//! never the broadcast channel, so nothing is missed when a node is busy or restarts.
//!
//! - `mention`, `chat`, `message`, `next`: the session may start its oldest queued turn
//!   ([`Code::dispatch_next`]): one turn per session at a time, each its own run of the bot's
//!   hidden automation (`turn`'s `bot.prepare` then `bot.report`).
//! - `steer`, `stop`: wake the turn's run; `bot.report` sends the steers and the interrupt, so a
//!   home that's offline gets them when it's back (each command's id is its idempotency key).

use super::BOT_SOURCE;
use crate::Code;
use crate::agents::automations::registry::{NewEvent, record_event, wake_run};
use agent_proto::automation::AutomationId;
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

/// Rows one round takes for an owner.
const PAGE: i64 = 200;

/// Owners with inbox rows after their cursor (a union arm of the engine's due owners).
pub(crate) const INBOX_DUE: &str = "SELECT i.owner_id FROM bot_inbox i WHERE i.id > COALESCE((SELECT c.last_id FROM bot_inbox_cursor c WHERE c.owner_id = i.owner_id), 0)";

/// The id of a bot's hidden automation: one per bot, never listed (`source = 'bot'`).
pub(crate) fn automation_id(bot_id: &str) -> String {
    format!("aut_{bot_id}")
}

/// Make the bot's hidden automation if it isn't there (inside a write): its trigger is the bot
/// source, its steps `bot.prepare` and `bot.report`, its runs parallel (one per turn; one turn per
/// session dispatches at a time, which [`dispatch_on`] keeps).
fn ensure_automation(c: &Conn<'_>, owner_id: &str, bot_id: &str, handle: &str) -> code_sql::Result<String> {
    let id = automation_id(bot_id);
    let spec = json!({
        "name": format!("@{handle}'s turns"),
        "trigger": { "type": "integration", "source": BOT_SOURCE, "events": ["turn"] },
        "steps": [
            { "id": "prepare", "kind": super::turn::PREPARE },
            { "id": "report", "kind": super::turn::REPORT },
        ],
        "concurrency": "parallel",
        "rate_limit": { "max": 100_000, "per_s": 60 },
    });
    let now = code_sql::now_ms();
    c.execute(
        "INSERT INTO automations (id, owner_id, spec, enabled, source, revision, cursor, created_at, updated_at, created_by) VALUES (?, ?, ?, 1, ?, 1, 0, ?, ?, 'roll') \
         ON CONFLICT (id) DO NOTHING",
        params![id, owner_id, spec.to_string(), BOT_SOURCE, now, now],
    )?;
    Ok(id)
}

/// Inside a write: if `session` is open and has no turn under way, take its oldest queued turn to
/// `dispatching` and record the event that runs it. The owner's engine must be woken after the
/// commit. Whether a turn was dispatched.
pub(crate) fn dispatch_on(c: &Conn<'_>, session: &str) -> code_sql::Result<bool> {
    let found: Option<(String, String, String, i64)> = c
        .query_row(
            "SELECT b.id, b.owner_id, b.handle, s.open FROM bot_sessions s JOIN bots b ON b.id = s.bot_id WHERE s.id = ?",
            [session],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((bot_id, owner_id, handle, open)) = found else { return Ok(false) };
    if open == 0 {
        return Ok(false);
    }
    let busy: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM bot_turns WHERE session_id = ? AND state IN ('dispatching', 'running', 'waiting', 'held', 'stopping'))",
        [session],
        |r| r.get(0),
    )?;
    if busy {
        return Ok(false);
    }
    let next: Option<String> = c.query_row("SELECT id FROM bot_turns WHERE session_id = ? AND state = 'queued' ORDER BY seq LIMIT 1", [session], |r| r.get(0)).optional()?;
    let Some(turn) = next else { return Ok(false) };
    c.execute("UPDATE bot_turns SET state = 'dispatching' WHERE id = ? AND state = 'queued'", [turn.as_str()])?;
    let automation = ensure_automation(c, &owner_id, &bot_id, &handle)?;
    record_event(
        c,
        &owner_id,
        &NewEvent {
            source: BOT_SOURCE.into(),
            kind: "turn".into(),
            id: turn.clone(),
            data: json!({ "turn": turn, "session": session, "bot": bot_id }),
            summary: format!("@{handle}'s turn"),
            automation: Some(AutomationId(automation)),
        },
    )?;
    Ok(true)
}

impl Code {
    /// Take `owner_id`'s inbox rows after its cursor (the engine's round, on the node that serves
    /// the owner's agents).
    pub(crate) async fn bot_inbox_round(self: &Arc<Self>, owner_id: &str) {
        let rows: Vec<(i64, String, String)> = match self.db.sql().query(
            "SELECT id, kind, payload FROM bot_inbox WHERE owner_id = ? AND id > COALESCE((SELECT last_id FROM bot_inbox_cursor WHERE owner_id = ?), 0) ORDER BY id LIMIT ?",
            params![owner_id, owner_id, PAGE],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ) {
            Ok(r) => r,
            Err(e) => return tracing::warn!(owner = %owner_id, error = %e, "bots: reading the inbox"),
        };
        let Some(last) = rows.last().map(|r| r.0) else { return };
        let mut woke = false;
        let done = self.db.sql().write(|c| {
            for (_, kind, payload) in &rows {
                let p: Value = serde_json::from_str(payload).unwrap_or_default();
                let session = p["session"].as_str().unwrap_or_default();
                match kind.as_str() {
                    "steer" | "stop" => {
                        let run: Option<String> = c
                            .query_row("SELECT automation_run FROM bot_turns WHERE id = ?", [p["turn"].as_str().unwrap_or_default()], |r| r.get(0))
                            .optional()?
                            .flatten();
                        if let Some(run) = run {
                            woke |= wake_run(c, &run)?;
                        }
                        // A stop also lets the next session's work go (nothing queued is left).
                        woke |= dispatch_on(c, session)?;
                    }
                    _ => woke |= dispatch_on(c, session)?,
                }
            }
            c.execute(
                "INSERT INTO bot_inbox_cursor (owner_id, last_id) VALUES (?, ?) ON CONFLICT (owner_id) DO UPDATE SET last_id = excluded.last_id WHERE excluded.last_id > bot_inbox_cursor.last_id",
                params![owner_id, last],
            )?;
            Ok::<_, code_sql::Error>(())
        });
        match done {
            Ok(()) if woke || rows.len() == PAGE as usize => self.wake_automations(owner_id),
            Ok(()) => {}
            Err(e) => tracing::warn!(owner = %owner_id, error = %e, "bots: taking the inbox"),
        }
    }
}
