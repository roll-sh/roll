//! A bot's trusted turn that reads outside text drops to `auto_edit` (docs/code/bots.md, "Its own
//! sandbox"): its threads in `full_access` are lowered at once, a running one before its next tool
//! call (the daemon's `feature::THREAD_LOWERS_RUNNING`; roll gives `full_access` to no other).
//!
//! - **Which threads.** The turn's own (`bot.start`'s) and those its token made or raised through
//!   the agents API, kept in `bot_turn_threads` with whether each could run in `full_access`
//!   ([`started`]); and the agents any of them delegated to (the mirror's `lineage.root`). A thread
//!   goes by the newest turn that named it: a chat's thread carries on in its later turns.
//! - **When.** In the write that marks the turn's token `untrusted` ([`mark`]): the turn is lowered
//!   (`bot_turns.lowered_at`), its receipt says so, and the outbox (`bot_lower_out`) holds it until
//!   [`flush`], after the write, sends `thread.configure {runtime_mode: auto_edit}` to each thread
//!   the mirror still shows in `full_access` (or hasn't shown yet), as roll (`roll`), never as an
//!   agent.
//! - **Durable.** The record is the lowering; a send is only its delivery. A thread of a lowered
//!   turn the mirror shows in `full_access` is lowered again whenever roll sees it: its record
//!   coming in ([`mirrored`]), its machine linking up ([`linked`]: a reconnect sends only what
//!   changed), and before any other command for it ([`before`]).

use crate::Code;
use crate::agents::store::{self as mirror, MachineRow};
use crate::db::{now, now_ms};
use agent_proto::{Command, Entity, EntityKind, RuntimeMode, ThreadId};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::json;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};

pub(crate) const SCHEMA: &str = r#"
-- The threads a bot's turn started or made (its `bot.start` thread, its token's `thread.create`,
-- `thread.fork` and raising `thread.configure`), and whether each could run in full_access: what
-- roll lowers when the turn reads outside text (`bots::lower`).
CREATE TABLE IF NOT EXISTS bot_turn_threads (
    turn_id TEXT NOT NULL,
    machine_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    full INTEGER NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (turn_id, machine_id, thread_id)
);
CREATE INDEX IF NOT EXISTS bot_turn_threads_thread ON bot_turn_threads (machine_id, thread_id, at);
-- Turns lowered in a write, for `bots::lower::flush` to send to once it's in.
CREATE TABLE IF NOT EXISTS bot_lower_out (
    turn_id TEXT PRIMARY KEY
);
"#;

/// What the turn's receipt says.
pub(crate) const RECEIPT: &str = "read outside text: commands ask from now on";

/// The receipt's kind (`bot_actions.kind`).
const KIND: &str = "turn.lowered";

/// The newest turn naming a thread governs it: no later row names the same thread.
const GOVERNS: &str = "NOT EXISTS (SELECT 1 FROM bot_turn_threads o WHERE o.machine_id = r.machine_id AND o.thread_id = r.thread_id AND o.at > r.at)";

/// Threads with a lowering on its way, so a burst of records sends one.
static SENDING: LazyLock<Mutex<HashSet<(String, String)>>> = LazyLock::new(Mutex::default);

/// Whether turn `turn` was lowered: it never gets `full_access` again (`agents::policy::full_access`),
/// also once its token's mark ends an hour later.
pub(crate) fn is_lowered(code: &Code, turn: &str) -> code_sql::Result<bool> {
    Ok(code.db.sql().query_row("SELECT lowered_at IS NOT NULL FROM bot_turns WHERE id = ?", [turn], |r| r.get(0)).optional()?.unwrap_or(false))
}

/// Inside a write: turn `turn`'s token took the `untrusted` mark. The turn is lowered for good,
/// and [`flush`] sends it once the write is in.
pub(crate) fn mark(c: &Conn<'_>, turn: &str) -> code_sql::Result<()> {
    if c.execute("UPDATE bot_turns SET lowered_at = ? WHERE id = ? AND lowered_at IS NULL", params![now_ms(), turn])? == 0 {
        return Ok(());
    }
    c.execute("INSERT INTO bot_lower_out (turn_id) VALUES (?) ON CONFLICT (turn_id) DO NOTHING", [turn])?;
    tell(c, turn)
}

/// Inside a write: turn `turn` started or made `thread` on `machine` (`full`: in `full_access`, or
/// free to raise it there). A turn lowered already lowers it too, after the write ([`flush`]).
pub(crate) fn started(c: &Conn<'_>, turn: &str, machine: &str, thread: &str, full: bool) -> code_sql::Result<()> {
    c.execute(
        "INSERT INTO bot_turn_threads (turn_id, machine_id, thread_id, full, at) VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT (turn_id, machine_id, thread_id) DO UPDATE SET full = CASE WHEN excluded.full = 1 THEN 1 ELSE bot_turn_threads.full END, at = excluded.at",
        params![turn, machine, thread, full as i64, now_ms()],
    )?;
    let lowered: bool = c.query_row("SELECT lowered_at IS NOT NULL FROM bot_turns WHERE id = ?", [turn], |r| r.get(0)).optional()?.unwrap_or(false);
    if lowered {
        c.execute("INSERT INTO bot_lower_out (turn_id) VALUES (?) ON CONFLICT (turn_id) DO NOTHING", [turn])?;
        tell(c, turn)?;
    }
    Ok(())
}

/// The turn's receipt, once: only a lowered turn that had a thread in `full_access` (any other's
/// commands asked already).
fn tell(c: &Conn<'_>, turn: &str) -> code_sql::Result<()> {
    let row: Option<(String, String, String)> = c
        .query_row(
            "SELECT t.principal, s.bot_id, b.owner_id FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id JOIN bots b ON b.id = s.bot_id \
             WHERE t.id = ? AND t.lowered_at IS NOT NULL AND EXISTS (SELECT 1 FROM bot_turn_threads WHERE turn_id = t.id AND full = 1) \
             AND NOT EXISTS (SELECT 1 FROM bot_actions WHERE turn_id = t.id AND kind = ?)",
            params![turn, KIND],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((principal, bot, owner)) = row else { return Ok(()) };
    let root = super::exchanges::chain_of(c, turn)?.0;
    c.execute(
        "INSERT INTO bot_actions (id, owner_id, bot_id, turn_id, seq, root_turn, principal, kind, target, text, undo, at) \
         VALUES (?, ?, ?, ?, (SELECT COUNT(*) + 1 FROM bot_actions WHERE turn_id = ?), ?, ?, ?, ?, ?, '{}', ?)",
        params![crate::new_id("bac"), owner, bot, turn, turn, root, principal, KIND, turn, RECEIPT, now()],
    )?;
    super::audit(c, &owner, Some(&bot), &bot, KIND, &json!({ "person": principal, "turn": turn }))
}

/// After a write that may have lowered turns ([`mark`], [`started`]): each one's threads are sent
/// `auto_edit`, and its chat shows the receipt.
pub(crate) fn flush(code: &Code) {
    let turns: Vec<String> = code.db.sql().query("SELECT turn_id FROM bot_lower_out LIMIT 50", (), |r| r.get(0)).unwrap_or_default();
    if turns.is_empty() {
        return;
    }
    let (Some(me), Ok(rt)) = (code.me.upgrade(), tokio::runtime::Handle::try_current()) else { return };
    for turn in turns {
        // Claimed before its threads are read: one lowered after the read sets the row again.
        match code.db.sql().execute("DELETE FROM bot_lower_out WHERE turn_id = ?", [turn.as_str()]) {
            Ok(n) if n > 0 => {}
            _ => continue,
        }
        let me = me.clone();
        rt.spawn(async move {
            let rows: Vec<(String, String, bool)> = me
                .db
                .sql()
                .query(&format!("SELECT r.machine_id, r.thread_id, r.full FROM bot_turn_threads r WHERE r.turn_id = ? AND {GOVERNS}"), [turn.as_str()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? == 1))
                })
                .unwrap_or_default();
            for (machine, thread, full) in rows {
                lower(&me, &machine, &thread, full).await;
            }
            let session: Option<String> = me.db.sql().query_row("SELECT session_id FROM bot_turns WHERE id = ?", [turn.as_str()], |r| r.get(0)).optional().ok().flatten();
            if let Some(s) = session {
                me.push_bot_session(&s);
            }
        });
    }
}

/// Lower `thread` on `machine` and the agents it delegated to, each that the mirror shows in
/// `full_access` (`thread` itself, also when the mirror hasn't shown it yet and it started `full`).
async fn lower(code: &Arc<Code>, machine: &str, thread: &str, full: bool) {
    let db = code.db.sql();
    let own = match mirror::mirrored(db, machine, EntityKind::Thread, thread) {
        Ok(Some(Entity::Thread(t))) => t.runtime_mode == RuntimeMode::FullAccess,
        Ok(_) => full,
        Err(_) => true,
    };
    let mut threads: Vec<String> = own.then(|| thread.to_string()).into_iter().collect();
    // Its agents (one level deep for a bot, but any delegated thread names its root).
    let children: Vec<String> = db
        .query(
            "SELECT json FROM agent_entities WHERE machine_id = ? AND kind = 'thread' AND json LIKE ?",
            params![machine, format!("%\"root\":\"{thread}\"%")],
            |r| r.get(0),
        )
        .unwrap_or_default();
    for json in children {
        if let Ok(Entity::Thread(t)) = serde_json::from_str::<Entity>(&json)
            && t.lineage.as_ref().is_some_and(|l| l.root.as_str() == thread)
            && t.runtime_mode == RuntimeMode::FullAccess
        {
            threads.push(t.id.0);
        }
    }
    for t in threads {
        send(code, machine, &t).await;
    }
}

/// `thread.configure {runtime_mode: auto_edit}` to `thread` on `machine`, as roll, when its link is
/// up (a machine that's away gets it when it links up again, [`linked`]).
async fn send(code: &Arc<Code>, machine: &str, thread: &str) {
    if !code.agents.online(machine) {
        return;
    }
    let key = (machine.to_string(), thread.to_string());
    if !SENDING.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone()) {
        return;
    }
    let cmd = Command::ThreadConfigure {
        thread: ThreadId(thread.to_string()),
        title: None,
        provider: None,
        model: None,
        effort: None,
        options: None,
        runtime_mode: Some(RuntimeMode::AutoEdit),
        interaction_mode: None,
    };
    // A fresh id each time: a daemon runs an id once, and this is sent again until it holds.
    let id = format!("lower_{thread}_{}", now_ms());
    let reply = code.agents.command_quiet(machine, id, "roll".into(), cmd).await;
    SENDING.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
    if let agent_proto::Reply::Error(e) = reply {
        tracing::warn!(machine, thread, error = %e.message, "lowering a bot's thread to auto_edit after outside text");
    }
}

/// Whether `thread` (or the thread its agent's `lineage` goes back to) belongs to a lowered turn,
/// by the newest turn that named it.
fn lowered(code: &Code, machine: &str, thread: &str, root: Option<&str>) -> bool {
    let sql = format!(
        "SELECT 1 FROM bot_turn_threads r JOIN bot_turns t ON t.id = r.turn_id WHERE r.machine_id = ? AND r.thread_id IN (?, ?) AND t.lowered_at IS NOT NULL AND {GOVERNS} LIMIT 1"
    );
    code.db.sql().query_row(&sql, params![machine, thread, root.unwrap_or(thread)], |_| Ok(())).optional().map(|r| r.is_some()).unwrap_or(true)
}

/// Thread records just mirrored from `machine`: one of a lowered turn still in `full_access` is
/// lowered again (a send that didn't arrive, an agent delegated before the lowering).
pub(crate) fn mirrored(code: &Arc<Code>, machine: &MachineRow, records: &[agent_proto::Mirrored]) {
    let full: Vec<(String, Option<String>)> = records
        .iter()
        .filter_map(|r| match &r.entity {
            Entity::Thread(t) if t.runtime_mode == RuntimeMode::FullAccess => Some((t.id.0.clone(), t.lineage.as_ref().map(|l| l.root.0.clone()))),
            _ => None,
        })
        .collect();
    if full.is_empty() {
        return;
    }
    let (code, machine) = (code.clone(), machine.id.clone());
    tokio::spawn(async move {
        for (thread, root) in full {
            if lowered(&code, &machine, &thread, root.as_deref()) {
                send(&code, &machine, &thread).await;
            }
        }
    });
}

/// `machine` linked up: every thread of a lowered turn there that the mirror still shows in
/// `full_access` is lowered (a reconnect only sends records that changed).
pub(crate) fn linked(code: &Arc<Code>, machine: &MachineRow) {
    let (code, machine) = (code.clone(), machine.id.clone());
    tokio::spawn(async move {
        let rows: Vec<(String, bool)> = code
            .db
            .sql()
            .query(
                &format!(
                    "SELECT r.thread_id, r.full FROM bot_turn_threads r JOIN bot_turns t ON t.id = r.turn_id \
                     WHERE r.machine_id = ? AND t.lowered_at IS NOT NULL AND {GOVERNS} ORDER BY t.lowered_at DESC LIMIT 200"
                ),
                [machine.as_str()],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1)),
            )
            .unwrap_or_default();
        for (thread, full) in rows {
            lower(&code, &machine, &thread, full).await;
        }
    });
}

/// Before a command for one of `m`'s threads (anyone's, roll's own): a thread of a lowered turn
/// still in `full_access` is lowered first. `bot.start` carries its own mode.
pub(crate) async fn before(code: &Code, m: &MachineRow, command: &Command) {
    if matches!(command, Command::BotStart { .. }) {
        return;
    }
    let v = serde_json::to_value(command).unwrap_or_default();
    let Some(thread) = v.get("thread").and_then(|t| t.as_str()) else { return };
    let Ok(Some(Entity::Thread(t))) = mirror::mirrored(code.db.sql(), &m.id, EntityKind::Thread, thread) else { return };
    if t.runtime_mode != RuntimeMode::FullAccess || !lowered(code, &m.id, thread, t.lineage.as_ref().map(|l| l.root.as_str())) {
        return;
    }
    if let Some(me) = code.me.upgrade() {
        send(&me, &m.id, thread).await;
    }
}
