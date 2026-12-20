//! A bot's trusted turn that reads outside text drops to `auto_edit` (docs/code/bots.md, "Its own
//! sandbox"): its threads in `full_access` are lowered at once, a running one before its next tool
//! call (the daemon's `feature::THREAD_LOWERS_RUNNING`; roll gives `full_access` to no other).
//!
//! - **Which threads.** The turn's own (`bot.start`'s) and those its token made or raised through
//!   the agents API, kept in `bot_turn_threads` with whether each could run in `full_access`
//!   ([`started`]); and the agents any of them delegated to (the mirror's `lineage.root`; the
//!   daemon lowers a thread's agents with it too). A thread once lowered stays so for its life: its
//!   transcript holds the outside text ([`thread_lowered`]).
//! - **When.** In the write that marks the turn's token `untrusted` ([`mark`]): the turn is lowered
//!   (`bot_turns.lowered_at`) and holds outside text from then on (`bot_turns.untrusted`, which its
//!   chat's later turns inherit), its receipt says so, and the outbox (`bot_lower_out`) holds one
//!   row per machine until that machine's daemon answered Ok to every `thread.configure
//!   {runtime_mode: auto_edit}` it needed, sent as roll, never as an agent ([`flush`]).
//! - **Where.** A machine's link is on the node holding its owner's agents (`agents:<owner>`):
//!   only that node sends; any other kicks it ([`flush`]), and it drains the outbox when kicked,
//!   when it takes the lease, and when a machine links up.
//! - **Before the answer.** The tool call whose answer brings the outside text waits for the
//!   turn's rows to be done ([`settled`], a few seconds at most); else roll's MCP server withholds
//!   the answer ([`HELD`]).
//! - **Again.** A thread of a lowered turn the mirror still shows in `full_access` is lowered again
//!   whenever roll sees it: its record coming in ([`mirrored`]), its machine linking up
//!   ([`linked`]), and before any other command for it ([`before`]).

use crate::Code;
use crate::agents::store::{self as mirror, MachineRow};
use crate::db::{now, now_ms};
use agent_proto::{Command, Entity, EntityKind, Reply, RuntimeMode, ThreadId};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

pub(crate) const SCHEMA: &str = r#"
-- The threads a bot's turn started or made (its `bot.start` thread, its token's `thread.create`,
-- `thread.fork` and raising `thread.configure`), and whether each could run in full_access: what
-- roll lowers when the turn reads outside text (`bots::lower`).
CREATE TABLE IF NOT EXISTS bot_turn_threads (
    turn_id TEXT NOT NULL,
    machine_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    full_access INTEGER NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (turn_id, machine_id, thread_id)
);
CREATE INDEX IF NOT EXISTS bot_turn_threads_thread ON bot_turn_threads (machine_id, thread_id);
-- A lowered turn's machines whose daemon hasn't answered Ok yet (`bots::lower::flush`), sent from
-- the node holding `agents:<owner_id>`.
CREATE TABLE IF NOT EXISTS bot_lower_out (
    turn_id TEXT NOT NULL,
    machine_id TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (turn_id, machine_id)
);
"#;

/// What the turn's receipt says.
pub(crate) const RECEIPT: &str = "read outside text: commands ask from now on";

/// What a tool call answers instead of outside text its turn's threads weren't lowered for in time.
pub const HELD: &str = "held: commands on your sandbox couldn't be made to ask first; try again";

/// How long that call waits for its turn's threads to ask first ([`settled`]).
pub(crate) const WAIT: Duration = Duration::from_secs(5);

/// The receipt's kind (`bot_actions.kind`).
const KIND: &str = "turn.lowered";

/// Outbox rows being delivered on this node, so two flushes don't send them twice.
static DELIVERING: LazyLock<Mutex<HashSet<(String, String)>>> = LazyLock::new(Mutex::default);

/// When this node last kicked each owner's agents node about its outbox rows.
static KICKED: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);

/// How often an owner's agents node is kicked about the same rows.
const KICK_EVERY: Duration = Duration::from_millis(500);

/// Inside a write: turn `turn`'s token took the `untrusted` mark. The turn holds outside text and
/// is lowered for good, and each of its machines with a thread in `full_access` waits in the outbox
/// for [`flush`].
pub(crate) fn mark(c: &Conn<'_>, turn: &str) -> code_sql::Result<()> {
    c.execute("UPDATE bot_turns SET untrusted = 1 WHERE id = ?", [turn])?;
    if c.execute("UPDATE bot_turns SET lowered_at = ? WHERE id = ? AND lowered_at IS NULL", params![now_ms(), turn])? == 0 {
        return Ok(());
    }
    c.execute(
        "INSERT INTO bot_lower_out (turn_id, machine_id, owner_id, at) \
         SELECT DISTINCT r.turn_id, r.machine_id, m.owner_id, ? FROM bot_turn_threads r JOIN agent_machines m ON m.id = r.machine_id \
         WHERE r.turn_id = ? AND r.full_access = 1 ON CONFLICT (turn_id, machine_id) DO NOTHING",
        params![now_ms(), turn],
    )?;
    tell(c, turn)
}

/// Inside a write: turn `turn` started or made `thread` on `machine` (`full_access`: in
/// `full_access`, or free to raise it there). A turn lowered already lowers it too ([`flush`]).
pub(crate) fn started(c: &Conn<'_>, turn: &str, machine: &str, thread: &str, full_access: bool) -> code_sql::Result<()> {
    c.execute(
        "INSERT INTO bot_turn_threads (turn_id, machine_id, thread_id, full_access, at) VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT (turn_id, machine_id, thread_id) DO UPDATE SET full_access = CASE WHEN excluded.full_access = 1 THEN 1 ELSE bot_turn_threads.full_access END",
        params![turn, machine, thread, full_access as i64, now_ms()],
    )?;
    let lowered: bool = c.query_row("SELECT lowered_at IS NOT NULL FROM bot_turns WHERE id = ?", [turn], |r| r.get(0)).optional()?.unwrap_or(false);
    if lowered && full_access {
        c.execute(
            "INSERT INTO bot_lower_out (turn_id, machine_id, owner_id, at) SELECT ?, id, owner_id, ? FROM agent_machines WHERE id = ? \
             ON CONFLICT (turn_id, machine_id) DO NOTHING",
            params![turn, now_ms(), machine],
        )?;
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
             WHERE t.id = ? AND t.lowered_at IS NOT NULL AND EXISTS (SELECT 1 FROM bot_turn_threads WHERE turn_id = t.id AND full_access = 1) \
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

/// Whether `thread` on `machine` was ever a lowered turn's (or delegated from one's, `root`): it
/// never runs in `full_access` again, whichever turn goes on with it.
pub(crate) fn thread_lowered(code: &Code, machine: &str, thread: &str, root: Option<&str>) -> bool {
    code.db
        .sql()
        .query_row(
            "SELECT 1 FROM bot_turn_threads r JOIN bot_turns t ON t.id = r.turn_id WHERE r.machine_id = ? AND r.thread_id IN (?, ?) AND t.lowered_at IS NOT NULL LIMIT 1",
            params![machine, thread, root.unwrap_or(thread)],
            |_| Ok(()),
        )
        .optional()
        .map(|r| r.is_some())
        // Unknown: as if it were, so it asks.
        .unwrap_or(true)
}

/// [`thread_lowered`] for a thread named in a command: the agent it was delegated from counts too
/// (the mirror's `lineage.root`).
pub(crate) fn named_thread_lowered(code: &Code, machine: &str, thread: &str) -> bool {
    let root = match mirror::mirrored(code.db.sql(), machine, EntityKind::Thread, thread) {
        Ok(Some(Entity::Thread(t))) => t.lineage.map(|l| l.root.0),
        _ => None,
    };
    thread_lowered(code, machine, thread, root.as_deref())
}

/// Deliver the outbox's rows (after a write that may have lowered turns, [`mark`] and [`started`];
/// and whenever the rows may be deliverable). Rows whose machine's link is on this node are sent;
/// for any other, the owner's agents node is kicked (it drains them in [`Code::resume_repo`]).
pub(crate) fn flush(code: &Code) {
    let rows: Vec<(String, String, String)> =
        code.db.sql().query("SELECT turn_id, machine_id, owner_id FROM bot_lower_out ORDER BY at LIMIT 100", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap_or_default();
    if rows.is_empty() {
        return;
    }
    let (Some(me), Ok(rt)) = (code.me.upgrade(), tokio::runtime::Handle::try_current()) else { return };
    let mut kick: HashSet<String> = HashSet::new();
    for (turn, machine, owner) in rows {
        let key = format!("{}{owner}", crate::cluster::AGENTS_KEY);
        if code.cluster().is_some_and(|c| !c.owns(&key)) {
            kick.insert(key);
            continue;
        }
        if !DELIVERING.lock().unwrap_or_else(|e| e.into_inner()).insert((turn.clone(), machine.clone())) {
            continue;
        }
        let me = me.clone();
        rt.spawn(async move {
            let done = deliver(&me, &turn, &machine).await;
            if done {
                if let Err(e) = me.db.sql().execute("DELETE FROM bot_lower_out WHERE turn_id = ? AND machine_id = ?", params![turn, machine]) {
                    tracing::warn!(turn, machine, error = %e, "clearing a delivered lowering");
                }
                let session: Option<String> = me.db.sql().query_row("SELECT session_id FROM bot_turns WHERE id = ?", [turn.as_str()], |r| r.get(0)).optional().ok().flatten();
                if let Some(s) = session {
                    me.push_bot_session(&s);
                }
            }
            DELIVERING.lock().unwrap_or_else(|e| e.into_inner()).remove(&(turn, machine));
        });
    }
    let now = Instant::now();
    let mut kicked = KICKED.lock().unwrap_or_else(|e| e.into_inner());
    for key in kick {
        if kicked.get(&key).is_none_or(|t| now.duration_since(*t) >= KICK_EVERY) {
            kicked.insert(key.clone(), now);
            code.kick_owner(&key);
        }
    }
}

/// Lower turn `turn`'s threads on `machine`: whether its daemon answered Ok for every one that
/// needed it (none needed is done).
async fn deliver(code: &Arc<Code>, turn: &str, machine: &str) -> bool {
    let rows: Vec<(String, bool)> = code
        .db
        .sql()
        .query("SELECT thread_id, full_access FROM bot_turn_threads WHERE turn_id = ? AND machine_id = ?", params![turn, machine], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1)))
        .unwrap_or_default();
    let mut done = true;
    for (thread, full_access) in rows {
        done &= lower(code, machine, &thread, full_access).await;
    }
    done
}

/// Lower `thread` on `machine` and the agents it delegated to, each that the mirror shows in
/// `full_access` (`thread` itself, also when the mirror hasn't shown it yet and it could run so):
/// whether each that needed it was answered Ok.
async fn lower(code: &Arc<Code>, machine: &str, thread: &str, full_access: bool) -> bool {
    let db = code.db.sql();
    let own = match mirror::mirrored(db, machine, EntityKind::Thread, thread) {
        Ok(Some(Entity::Thread(t))) => t.runtime_mode == RuntimeMode::FullAccess,
        Ok(_) => full_access,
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
    let mut ok = true;
    for t in threads {
        ok &= send(code, machine, &t).await;
    }
    ok
}

/// `thread.configure {runtime_mode: auto_edit}` to `thread` on `machine`, as roll, over its link on
/// this node: whether the daemon answered Ok (or no longer has the thread).
async fn send(code: &Arc<Code>, machine: &str, thread: &str) -> bool {
    if !code.agents.online(machine) {
        return false;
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
    match code.agents.command_quiet(machine, id, "roll".into(), cmd).await {
        Reply::Error(e) if e.code == agent_proto::ErrorCode::NotFound => true,
        Reply::Error(e) => {
            tracing::warn!(machine, thread, error = %e.message, "lowering a bot's thread to auto_edit after outside text");
            false
        }
        _ => true,
    }
}

/// Whether turn `turn`'s threads all ask now (none of its machines waits in the outbox), waiting
/// up to [`WAIT`] while they're delivered. Anything unknown is `false`.
pub(crate) async fn settled(code: &Code, turn: &str) -> bool {
    let deadline = Instant::now() + WAIT;
    loop {
        match code.db.sql().query_row("SELECT 1 FROM bot_lower_out WHERE turn_id = ? LIMIT 1", [turn], |_| Ok(())).optional() {
            Ok(None) => return true,
            Ok(Some(())) => {}
            Err(e) => {
                tracing::warn!(turn, error = %e, "reading a turn's lowering");
                return false;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        flush(code);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Thread records just mirrored from `machine`: one of a lowered turn still in `full_access` is
/// lowered again (a daemon that went back on it, an agent delegated before the lowering).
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
            if thread_lowered(&code, &machine, &thread, root.as_deref()) {
                send(&code, &machine, &thread).await;
            }
        }
    });
}

/// `machine` linked up (here, its owner's agents node): the outbox is drained, and every thread of
/// a lowered turn there that the mirror still shows in `full_access` is lowered (a reconnect sends
/// only records that changed).
pub(crate) fn linked(code: &Arc<Code>, machine: &MachineRow) {
    flush(code);
    let (code, machine) = (code.clone(), machine.id.clone());
    tokio::spawn(async move {
        let rows: Vec<(String, bool)> = code
            .db
            .sql()
            .query(
                "SELECT r.thread_id, r.full_access FROM bot_turn_threads r JOIN bot_turns t ON t.id = r.turn_id \
                 WHERE r.machine_id = ? AND t.lowered_at IS NOT NULL ORDER BY t.lowered_at DESC LIMIT 200",
                [machine.as_str()],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1)),
            )
            .unwrap_or_default();
        for (thread, full_access) in rows {
            lower(&code, &machine, &thread, full_access).await;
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
    if t.runtime_mode != RuntimeMode::FullAccess || !thread_lowered(code, &m.id, thread, t.lineage.as_ref().map(|l| l.root.as_str())) {
        return;
    }
    if let Some(me) = code.me.upgrade() {
        send(&me, &m.id, thread).await;
    }
}

impl Code {
    /// Deliver bots' lowerings waiting in the outbox (docs/code/bots.md, "Its own sandbox"): what a
    /// write that lowered a turn does next; on a node without the machine's link, a kick to the
    /// node with it.
    pub fn flush_lowerings(&self) {
        flush(self);
    }
}
