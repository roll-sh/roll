//! roll bots (docs/code/bots.md): named teammates under an owner. Slices 1 to 4 of its build
//! order (§13): bots as records, the bot caller (§4.1), comments on changes and issues, mentions
//! and their acknowledgements; turns on a daemon (`inbox` takes the durable wake-ups, `turn`'s
//! `bot.prepare` and `bot.report` steps run each turn on the automations engine, `sessions` is
//! chat, messages, stop and the bot's report); and a bot's authority (`authority`: its branches,
//! its refusals and the `bot_authored` blocker).
//!
//! People are named by their roll code owner (`own_…`) in these tables, as everywhere in roll
//! code, and by that owner's name in the API.

pub(crate) mod access;
pub(crate) mod api;
pub(crate) mod assistant;
pub(crate) mod authority;
pub(crate) mod comments;
pub(crate) mod credential;
pub mod events;
pub(crate) mod exchanges;
pub(crate) mod gateway;
pub(crate) mod github;
pub(crate) mod goals;
pub(crate) mod home_update;
pub(crate) mod inbox;
pub(crate) mod limits;
pub(crate) mod lower;
pub(crate) mod manage;
pub(crate) mod orgs;
pub(crate) mod memory;
pub(crate) mod parked;
pub(crate) mod platform;
pub(crate) mod place;
pub(crate) mod pool;
pub(crate) mod profile;
pub mod mentions;
pub(crate) mod prompt;
pub(crate) mod requests;
pub(crate) mod schedules;
pub(crate) mod sessions;
pub(crate) mod settings;
pub(crate) mod stops;
pub(crate) mod turn;
pub mod unattended;
pub(crate) mod ways;

pub use comments::Asked;

/// Someone else's words made safe to quote where a bot will read them (what can hide instructions
/// or leak data removed, bounded): [`prompt::sanitize`].
pub fn quotable(text: &str) -> String {
    prompt::sanitize(text)
}

/// Whether an automation is one of roll's own for bots (a bot's turns, `aut_bot_…`; a scheduled
/// ask, `aut_bsc_…`): never listed, streamed or changed through the automations API.
pub fn hidden_automation(id: &str) -> bool {
    id.starts_with("aut_bot_") || id.starts_with("aut_bsc_")
}

/// The automations engine's source for bots' turns: each bot's hidden automation (one run per
/// turn), its events and its steps (`bot.prepare`, `bot.report`).
pub const BOT_SOURCE: &str = "bot";

use crate::db::now;
use crate::model::{OwnerKind, RepoRow};
use crate::{Caller, Code, Error, RepoPermission, Result, new_id};
use code_sql::{Conn, OptionalExtension, Row, params};
use serde_json::Value;
use std::sync::Arc;

pub(crate) const SCHEMA: &str = r#"
-- A bot (docs/code/bots.md §2.1). Its owner is a person's or an org's owner row; `owner_user` is
-- the person, for a personal bot.
CREATE TABLE IF NOT EXISTS bots (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    handle TEXT NOT NULL,
    handle_lower TEXT NOT NULL,
    display_name TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT '',
    avatar TEXT NOT NULL DEFAULT '{"kind":"generated"}',
    visibility TEXT NOT NULL DEFAULT 'public',
    state TEXT NOT NULL DEFAULT 'active',
    can_lead INTEGER NOT NULL DEFAULT 0,
    provider TEXT NOT NULL,
    model TEXT,
    effort TEXT,
    credential TEXT NOT NULL DEFAULT 'inherit',
    endpoint_id TEXT,
    teammates TEXT NOT NULL DEFAULT 'ask_owner',
    home TEXT NOT NULL,
    owner_user TEXT,
    allow TEXT NOT NULL DEFAULT '[]',
    fix_checks INTEGER NOT NULL DEFAULT 1,
    budget TEXT NOT NULL DEFAULT '{}',
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (owner_id, handle_lower)
);
-- Selected repositories only. Full access follows the owner's current repositories and roles.
CREATE TABLE IF NOT EXISTS bot_access (
    bot_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    level TEXT NOT NULL,
    granted_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (bot_id, repo_id)
);
CREATE INDEX IF NOT EXISTS bot_access_repo ON bot_access (repo_id);
-- Instructions: every edit a revision.
CREATE TABLE IF NOT EXISTS bot_instructions (
    bot_id TEXT NOT NULL,
    rev INTEGER NOT NULL,
    text TEXT NOT NULL,
    edited_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (bot_id, rev)
);
-- One session per (bot, subject) while it is open. A chat's subject is its person (`own_…`, or
-- the bot that asks): one chat per (bot, person), always open.
CREATE TABLE IF NOT EXISTS bot_sessions (
    id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL,
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    repo_id TEXT,
    open INTEGER NOT NULL DEFAULT 1,
    ended TEXT,
    tracking TEXT,
    branch TEXT,
    change_id TEXT,
    machine_id TEXT,
    thread_id TEXT,
    started_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS bot_sessions_open ON bot_sessions (bot_id, subject_kind, subject_id) WHERE open = 1;
CREATE INDEX IF NOT EXISTS bot_sessions_subject ON bot_sessions (subject_kind, subject_id);
CREATE INDEX IF NOT EXISTS bot_sessions_bot ON bot_sessions (bot_id, updated_at);
-- A turn: one message or event. `key` is its source's id, so a re-run write adds nothing.
CREATE TABLE IF NOT EXISTS bot_turns (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    key TEXT NOT NULL UNIQUE,
    origin TEXT NOT NULL,
    asked_by TEXT,
    principal TEXT NOT NULL,
    attended INTEGER NOT NULL,
    message TEXT NOT NULL,
    model TEXT,
    state TEXT NOT NULL,
    reason TEXT,
    resume_at INTEGER,
    credential TEXT,
    home TEXT,
    automation_run TEXT,
    thread_id TEXT,
    run_id TEXT,
    loaded TEXT NOT NULL DEFAULT '{}',
    usage TEXT NOT NULL DEFAULT '{}',
    reserved_usd REAL NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    started_at INTEGER,
    ended_at INTEGER,
    UNIQUE (session_id, seq)
);
-- Durable wake-ups, written in the same write as what caused them; `inbox` reads them after a
-- cursor (`bot_inbox_cursor`) on the bot owner's agents node.
CREATE TABLE IF NOT EXISTS bot_inbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    key TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS bot_inbox_owner ON bot_inbox (owner_id, id);
-- How far each owner's inbox was taken (its last `bot_inbox.id`).
CREATE TABLE IF NOT EXISTS bot_inbox_cursor (
    owner_id TEXT PRIMARY KEY,
    last_id INTEGER NOT NULL
);
-- Changesets a bot pushed or wrote (docs/code/bots.md §4.3): a change with one since its base
-- needs a person's approval (`bot_authored`).
CREATE TABLE IF NOT EXISTS bot_written (
    repo_id TEXT NOT NULL,
    changeset TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (repo_id, changeset)
);
-- Everything done to a bot, without content: ids and setting names only.
CREATE TABLE IF NOT EXISTS bot_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id TEXT NOT NULL,
    bot_id TEXT,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    detail TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS bot_audit_bot ON bot_audit (bot_id, id);
-- Tool calls through /v1/code/mcp (`mcp.call`) are kept 90 days.
CREATE INDEX IF NOT EXISTS bot_audit_action ON bot_audit (action, at);
-- The conversation on a change, and comments on an issue (work item).
CREATE TABLE IF NOT EXISTS comments (
    id TEXT PRIMARY KEY,
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    author TEXT NOT NULL,
    body TEXT NOT NULL,
    tracking INTEGER NOT NULL DEFAULT 0,
    acks TEXT NOT NULL DEFAULT '[]',
    key TEXT,
    created_at INTEGER NOT NULL,
    edited_at INTEGER,
    deleted_at INTEGER,
    -- Its author couldn't push to the repo when they wrote it (comments.rs, `outside`).
    outside INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS comments_subject ON comments (subject_kind, subject_id, created_at);
CREATE UNIQUE INDEX IF NOT EXISTS comments_key ON comments (subject_kind, subject_id, author, key) WHERE key IS NOT NULL;
-- "Needs you": something a bot needs from a person (§2.1). `payload` is {title, body, options,
-- data}; `key` is its source's id, so a re-run write opens it once.
CREATE TABLE IF NOT EXISTS bot_requests (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    turn_id TEXT,
    kind TEXT NOT NULL,
    for_user TEXT,
    payload TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'open',
    answer TEXT,
    answered_by TEXT,
    deadline INTEGER,
    on_deadline TEXT,
    key TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    answered_at INTEGER
);
CREATE INDEX IF NOT EXISTS bot_requests_session ON bot_requests (session_id, created_at);
CREATE INDEX IF NOT EXISTS bot_requests_open ON bot_requests (state, for_user);
-- A failed check on a session's change, in a row (§5.5): `head` is the last head it counted, so
-- a check that fails twice on one head counts once.
CREATE TABLE IF NOT EXISTS bot_checks (
    session_id TEXT NOT NULL,
    name TEXT NOT NULL,
    fails INTEGER NOT NULL,
    head TEXT NOT NULL,
    PRIMARY KEY (session_id, name)
);
-- Memory: the bot writes; people list, edit and delete (§7.8).
CREATE TABLE IF NOT EXISTS bot_memory (
    id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL,
    repo_id TEXT,
    text TEXT NOT NULL,
    private INTEGER NOT NULL,
    source TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    edited_by TEXT
);
CREATE INDEX IF NOT EXISTS bot_memory_bot ON bot_memory (bot_id, created_at);
-- An owner's settings for its bots (§3.1); no row means the defaults.
CREATE TABLE IF NOT EXISTS owner_bot_settings (
    owner_id TEXT PRIMARY KEY,
    default_credential TEXT NOT NULL DEFAULT 'auto',
    default_endpoint TEXT,
    unattended TEXT NOT NULL DEFAULT 'auto',
    unattended_endpoint TEXT,
    asker_fallback TEXT,
    personal_bots INTEGER NOT NULL DEFAULT 1,
    second_person INTEGER NOT NULL DEFAULT 0,
    estop INTEGER NOT NULL DEFAULT 0,
    estop_by TEXT,
    estop_at INTEGER,
    digest_hour INTEGER NOT NULL DEFAULT 9,
    tz TEXT NOT NULL DEFAULT 'UTC',
    updated_by TEXT,
    updated_at INTEGER
);
-- A member's plan for bots (§3.3): the home their turns run on and the providers they offer.
CREATE TABLE IF NOT EXISTS bot_member_homes (
    owner_id TEXT NOT NULL,
    member TEXT NOT NULL,
    home TEXT NOT NULL,
    providers TEXT NOT NULL DEFAULT '[]',
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (owner_id, member)
);
-- Money reserved before a turn on a key is dispatched (§7.4). `expires_at` is in ms.
CREATE TABLE IF NOT EXISTS bot_reservations (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    turn_id TEXT NOT NULL UNIQUE,
    goal_id TEXT,
    month TEXT NOT NULL,
    usd REAL NOT NULL,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS bot_reservations_bot ON bot_reservations (bot_id, month);
-- A bot's scheduled asks (`schedules`): what it's asked and who made it (its turns' principal).
-- When it runs is its hidden automation's (`aut_<id>`: the cron line, the switch, `next_at`).
CREATE TABLE IF NOT EXISTS bot_schedules (
    id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL,
    message TEXT NOT NULL,
    made_by TEXT NOT NULL,
    note TEXT,
    last_at INTEGER,
    last_session TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS bot_schedules_bot ON bot_schedules (bot_id, created_at);
-- The sandboxes a bot's turns made for it ("Its own sandbox"): only one of these is ever its home
-- or its own, never one that merely has its name.
CREATE TABLE IF NOT EXISTS bot_sandboxes (
    sandbox_id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
"#;

/// The columns bots add to tables: which bot and turn an owner token belongs to, and when a
/// turn's token stops working; a turn's report, the messages that steered it, who stopped it and
/// what its end said (`reason_text`); the bot a machine's git grant pushes for.
pub(crate) const COLUMNS: &[(&str, &str, &str)] = &[
    // Where a chat's things go, as its person answered a "where" card (§4.5): an owner id.
    ("bot_sessions", "space", "TEXT"),
    // Orgs: may the org's bots do members' own work, in their personal space (§4.5).
    ("owner_bot_settings", "personal_work", "INTEGER NOT NULL DEFAULT 0"),
    // A person's profile (§7.9): a bot's write pending their yes, and their secrets' project.
    ("person_profile", "pending", "INTEGER NOT NULL DEFAULT 0"),
    ("person_profile", "confirmed_at", "INTEGER"),
    // A fact's place in its person's learning order (§7.9): the lowest goes first past the cap.
    ("person_profile", "learned_seq", "INTEGER"),
    ("person_profile_settings", "secrets_project", "TEXT"),
    ("person_profile_settings", "secrets_claim", "TEXT"),
    ("person_profile_settings", "secrets_claim_at", "INTEGER"),
    // Comments from before they kept whether their author could push (comments.rs, `outside`):
    // a list still marks one whose author can't push now.
    ("comments", "outside", "INTEGER NOT NULL DEFAULT 0"),
    ("owner_tokens", "bot_id", "TEXT"),
    // A receipt's link: a resource's card on its project's canvas (§5.14).
    ("bot_actions", "link", "TEXT"),
    ("owner_tokens", "turn_id", "TEXT"),
    ("owner_tokens", "expires_at", "INTEGER"),
    ("bot_turns", "report", "TEXT"),
    ("bot_turns", "steers", "TEXT"),
    ("bot_turns", "stopped_by", "TEXT"),
    ("bot_turns", "reason_text", "TEXT"),
    // Only the person's own chat message or reply. Existing, forwarded and scheduled turns have none.
    ("bot_turns", "direct_chat", "INTEGER NOT NULL DEFAULT 0"),
    ("agent_grants", "bot_id", "TEXT"),
    // An issue's person who answers for it and the bot that does it (§5.3).
    ("work_items", "assignee", "TEXT"),
    ("work_items", "delegate", "TEXT"),
    // A credential a person picked for a turn by answering a request (§3.4, step 2).
    ("bot_turns", "choice", "TEXT"),
    // A bot's own emergency stop (§5.9).
    ("bots", "estop", "INTEGER NOT NULL DEFAULT 0"),
    // The goal an issue is part of, and its acceptance criteria (§5.7).
    ("work_items", "parent_id", "TEXT"),
    ("work_items", "acceptance", "TEXT NOT NULL DEFAULT '[]'"),
    // A chat's fresh starts (§2.1): `[{"at", "after"}]`, `after` the newest turn's seq then.
    ("bot_sessions", "fresh", "TEXT NOT NULL DEFAULT '[]'"),
    // When a chat's person last read it (Unix seconds): its `unread` counts what came after.
    ("bot_sessions", "read_at", "INTEGER"),
    ("bot_sessions", "read_seq", "INTEGER NOT NULL DEFAULT 0"),
    // The Slack or Discord thread a chat turn was asked from (`chat_bot_threads.id`): its report
    // goes back there.
    ("bot_turns", "chat_thread", "TEXT"),
    // Bots talking to each other (§5.10): the person's turn a chain started from, the bot that
    // sent a receiving turn its message, and that message's exchange (a resumed sender's too).
    ("bot_turns", "root_turn", "TEXT"),
    ("bot_turns", "relayed_by", "TEXT"),
    ("bot_turns", "exchange_id", "TEXT"),
    // Routines (§11): a one-off, the check before the model, and the default branch's head it saw.
    ("owner_bot_settings", "agents_per_turn", "INTEGER NOT NULL DEFAULT 2"),
    ("bot_schedules", "once", "INTEGER NOT NULL DEFAULT 0"),
    ("bot_schedules", "only_if", "TEXT"),
    ("bot_schedules", "seen_head", "TEXT"),
    // The lead a bot reports to (§5.11): a bot of the same owner that leads, or none.
    ("bots", "reports_to", "TEXT"),
    // Selected repositories (0) or Full access (1). Bots nobody narrowed took Full access
    // (`access::full_by_default`).
    ("bots", "full_access", "INTEGER NOT NULL DEFAULT 0"),
    // What a goal's person was last told of each issue (§5.11): `{work_id: "done" | "stuck"}`.
    ("bot_goals", "told", "TEXT NOT NULL DEFAULT '{}'"),
    // The agents a turn's run started, as they were when it ended (§5.13): `[{thread, title, state}]`.
    ("bot_turns", "agents", "TEXT"),
    // Memory a turn wrote while it held untrusted text (§7.8), until an admin confirms it; what
    // the turn held (NULL until its prompt is built).
    ("bot_memory", "untrusted", "INTEGER NOT NULL DEFAULT 0"),
    ("bot_memory", "confirmed_by", "TEXT"),
    ("bot_turns", "untrusted", "INTEGER"),
    // The machine where the turn may run threads in full_access (`bots::lower`; "Its own
    // sandbox"), written before any could; when its daemon lowered the turn after outside text.
    ("bot_turns", "full_on", "TEXT"),
    ("bot_turns", "lowered_at", "INTEGER"),
    // Routines that run unattended to the end (§5.12): the repo a routine's turns check out, its
    // standing approvals (`[Standing]`), and the routine a turn runs for (kept by its carry-ons).
    ("bot_schedules", "repo_id", "TEXT"),
    ("bot_schedules", "standing", "TEXT NOT NULL DEFAULT '[]'"),
    ("bot_turns", "routine", "TEXT"),
    // A routine an untrusted turn changed (§5.12): paused, its standing approvals off, until its
    // person confirms it in their session; what made it so.
    ("bot_schedules", "untrusted", "INTEGER NOT NULL DEFAULT 0"),
    ("bot_schedules", "untrusted_what", "TEXT"),
    // A routine's revision: every change compares it and swaps.
    ("bot_schedules", "rev", "INTEGER NOT NULL DEFAULT 0"),
    // What a declined card asked (its title is its person's): `{note, what}`, shown only while
    // the note is still that decline's, and only to whom `waiting` is.
    ("bot_schedules", "declined", "TEXT"),
    // Whether it may use its owner's GitHub connection to find and import repositories (§4.6).
    ("bots", "github_signin", "INTEGER NOT NULL DEFAULT 1"),
    // The repo a chat turn works in, when roll queued it for one (an import's next turn, §4.6).
    ("bot_turns", "repo_id", "TEXT"),
    // A follow-up of a parked turn (§5.14, "Parked steps"): no one waits on it, and it's paid as
    // the turn it follows was, attended or not.
    ("bot_turns", "pays_attended", "INTEGER NOT NULL DEFAULT 0"),
];

/// The longest instructions are (16 KiB).
pub const MAX_INSTRUCTIONS: usize = 16 << 10;
/// A turn's token works this long past the turn's end (§4.1).
pub const TURN_TOKEN_GRACE_S: i64 = 600;

/// A bot's row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotRow {
    pub id: String,
    pub owner_id: String,
    pub handle: String,
    pub display_name: String,
    pub role: String,
    /// JSON: `{"kind":"generated"}` or `{"kind":"image","key":…}`.
    pub avatar: String,
    pub visibility: String,
    pub state: String,
    pub can_lead: bool,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub credential: String,
    pub endpoint_id: Option<String>,
    pub teammates: String,
    /// JSON: `{"kind":"machine","id":…}` or `{"kind":"sandbox","size":…}`.
    pub home: String,
    /// The person, for a personal bot (`own_…`).
    pub owner_user: Option<String>,
    /// JSON list of the bots and apps whose text may start its turns.
    pub allow: String,
    pub fix_checks: bool,
    /// JSON: `{"monthly_usd":…, "session_usd":…, "turn_minutes":…}`.
    pub budget: String,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Its own emergency stop (§5.9): no turn starts while it's on.
    pub estop: bool,
    /// The lead it reports to (§5.11), a bot id.
    pub reports_to: Option<String>,
    /// Full access follows current rights, including on repositories added later.
    pub full_access: bool,
    /// It may use its owner's GitHub connection (§4.6): list what it reaches, import from it.
    pub github_signin: bool,
}

pub(crate) const BOT_COLS: &str = "id, owner_id, handle, display_name, role, avatar, visibility, state, can_lead, provider, model, effort, credential, \
     endpoint_id, teammates, home, owner_user, allow, fix_checks, budget, created_by, created_at, updated_at, estop, reports_to, full_access, github_signin";

pub(crate) fn bot_row(r: &Row<'_>) -> code_sql::Result<BotRow> {
    Ok(BotRow {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        handle: r.get(2)?,
        display_name: r.get(3)?,
        role: r.get(4)?,
        avatar: r.get(5)?,
        visibility: r.get(6)?,
        state: r.get(7)?,
        can_lead: r.get::<_, i64>(8)? != 0,
        provider: r.get(9)?,
        model: r.get(10)?,
        effort: r.get(11)?,
        credential: r.get(12)?,
        endpoint_id: r.get(13)?,
        teammates: r.get(14)?,
        home: r.get(15)?,
        owner_user: r.get(16)?,
        allow: r.get(17)?,
        fix_checks: r.get::<_, i64>(18)? != 0,
        budget: r.get(19)?,
        created_by: r.get(20)?,
        created_at: r.get(21)?,
        updated_at: r.get(22)?,
        estop: r.get::<_, i64>(23)? != 0,
        reports_to: r.get(24)?,
        full_access: r.get::<_, i64>(25)? == 1,
        github_signin: r.get::<_, i64>(26)? != 0,
    })
}

/// Whether `bot` reports to `lead` now (§5.11): its lead takes it work without an allow list,
/// while it still leads.
pub(crate) fn reports_to(bot: &BotRow, lead: &BotRow) -> bool {
    lead.can_lead && bot.owner_id == lead.owner_id && bot.reports_to.as_deref() == Some(lead.id.as_str())
}

impl BotRow {
    pub fn personal(&self) -> bool {
        self.owner_user.is_some()
    }

    fn access_mode(&self) -> &'static str {
        if self.full_access { "full" } else { "selected" }
    }
}

/// A bot's caller (§4.1): a token with a `bot_id`. It acts at the least of its own access, its
/// turn's principal's rights now and, for a personal bot, its person's, all read on the request
/// that resolved it. It owns and manages nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotCaller {
    pub bot: BotRow,
    /// The turn this token was minted for.
    pub turn: Option<String>,
    /// Only during a turn the person asked for in their signed-in chat.
    pub(crate) chat: Option<DirectChat>,
    /// Whose rights the turn acts within (`own_…`): its asker, or who set the work up.
    pub principal: Option<String>,
    /// A personal bot's person (`own_…`).
    pub owner_user: Option<String>,
    /// The bot's grants within these people's rights on this request.
    access: access::Access,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DirectChat {
    pub session: String,
    /// Whether its person manages the bot's owner on this request.
    pub manages: bool,
}

/// `[a-z0-9][a-z0-9-]{0,38}`, not ending in `-` (a mention couldn't name it).
pub fn valid_handle(h: &str) -> bool {
    let b = h.as_bytes();
    (1..=39).contains(&b.len()) && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) && !h.ends_with('-') && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// A level of `bot_access`: read or write (a bot never administers).
pub(crate) fn level(s: &str) -> Option<RepoPermission> {
    match s {
        "read" => Some(RepoPermission::Read),
        "write" => Some(RepoPermission::Write),
        _ => None,
    }
}

pub(crate) fn level_name(p: RepoPermission) -> &'static str {
    match p {
        RepoPermission::Read => "read",
        RepoPermission::Write | RepoPermission::Admin => "write",
    }
}

pub(crate) fn bot_by_handle(db: &code_sql::Db, owner_id: &str, handle: &str) -> code_sql::Result<Option<BotRow>> {
    db.query_row(&format!("SELECT {BOT_COLS} FROM bots WHERE owner_id = ? AND handle_lower = ?"), params![owner_id, handle.trim().to_ascii_lowercase()], bot_row).optional()
}

pub(crate) fn bot_by_id(db: &code_sql::Db, id: &str) -> code_sql::Result<Option<BotRow>> {
    db.query_row(&format!("SELECT {BOT_COLS} FROM bots WHERE id = ?"), [id], bot_row).optional()
}

/// Whether turn `turn` speaks for its person (docs/code/bots.md, "Its own sandbox"), from its row
/// now: attended, in that person's chat, and holding nothing untrusted (`bot_turns.untrusted`,
/// written before its token is minted; unknown counts as untrusted). An unattended turn, a
/// mention, a check's or an outside issue's is not.
pub(crate) fn trusted_turn(code: &Code, turn: &str) -> code_sql::Result<bool> {
    let trusted: Option<bool> = code
        .db
        .sql()
        .query_row(
            "SELECT t.attended = 1 AND COALESCE(t.untrusted, 1) = 0 AND s.subject_kind = 'chat' FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id WHERE t.id = ?",
            [turn],
            |r| r.get(0),
        )
        .optional()?;
    Ok(trusted.unwrap_or(false))
}

/// Whether machine `m` is bot `bot_id`'s own sandbox (docs/code/bots.md, "Its own sandbox"), read
/// from roll's records now, never from what a daemon says: the bot's home is a sandbox its turns
/// made (`turn::home` keeps its sandbox id; no route sets it), that sandbox is the bot's owner's,
/// live and running as `m`, and no other bot of the owner has `m` as its home. Its trusted turns'
/// threads there run in `full_access` (`agents::policy::full_access`).
pub(crate) fn own_sandbox(code: &Code, bot_id: &str, m: &crate::agents::store::MachineRow) -> code_sql::Result<bool> {
    let Some(bot) = bot_by_id(code.db.sql(), bot_id)? else { return Ok(false) };
    let Some(made) = parse_json(&bot.home, Value::Null)["sandbox"].as_str().map(str::to_string) else { return Ok(false) };
    // One its turns made: a sandbox someone else made (a person's, with their secrets) never counts.
    let ours: bool = code.db.sql().query_row("SELECT 1 FROM bot_sandboxes WHERE sandbox_id = ? AND bot_id = ?", params![made, bot.id], |_| Ok(())).optional()?.is_some();
    if !ours {
        return Ok(false);
    }
    let sandbox = crate::agents::sandbox::store::by_machine(code.db.sql(), &m.id)?;
    if m.revoked || m.owner_id != bot.owner_id || !sandbox.is_some_and(|s| s.id == made && s.owner_id == bot.owner_id) {
        return Ok(false);
    }
    let others: Vec<String> = code.db.sql().query("SELECT home FROM bots WHERE owner_id = ? AND id <> ?", params![bot.owner_id, bot.id], |r| r.get(0))?;
    let names_m = |h: &String| {
        let h = parse_json(h, Value::Null);
        h["machine"] == m.id.as_str() || h["kind"] == "machine" && h["id"] == m.id.as_str()
    };
    Ok(!others.iter().any(names_m))
}

/// Once, for bots' homes made before `bot_sandboxes` recorded who made a sandbox: a sandbox counts
/// as a bot's own when the earliest turn of the bot that ran on its machine (`bot_turns.home`) was
/// asked before the sandbox was made and started after: the home step runs inside a turn's
/// dispatch, so that's the sandbox that turn made, never one someone had made before it under the
/// bot's name. Turn times are seconds, a sandbox's milliseconds: compared by whole seconds. A
/// sandbox without such a turn (none recorded, never started) gets no row, and its bot runs in
/// `auto_edit` there until roll makes it a sandbox of its own (docs/code/bots.md, "Its own sandbox").
pub(crate) fn backfill_sandboxes(c: &Conn<'_>) -> code_sql::Result<()> {
    let turns: Vec<(String, String, i64, i64)> = c.query(
        "SELECT s.bot_id, t.home, t.created_at, t.started_at FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id \
         WHERE t.home IS NOT NULL AND t.started_at IS NOT NULL ORDER BY t.created_at, t.id",
        (),
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    // The earliest turn of each bot on each machine.
    let mut first: std::collections::BTreeMap<(String, String), (i64, i64)> = std::collections::BTreeMap::new();
    for (bot, home, created, started) in turns {
        if let Some(machine) = parse_json(&home, Value::Null)["id"].as_str() {
            first.entry((bot, machine.to_string())).or_insert((created, started));
        }
    }
    let sandboxes: Vec<(String, String, i64)> = c.query("SELECT id, machine_id, created_at FROM agent_sandboxes", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    for ((bot, machine), (created, started)) in first {
        let made = sandboxes.iter().find(|(_, m, at)| *m == machine && created * 1000 <= *at && *at < (started + 1) * 1000);
        if let Some((id, _, at)) = made {
            c.execute("INSERT INTO bot_sandboxes (sandbox_id, bot_id, created_at) VALUES (?, ?, ?) ON CONFLICT (sandbox_id) DO NOTHING", params![id, bot, at / 1000])?;
        }
    }
    Ok(())
}

/// One row of `bot_audit`, inside a write.
pub(crate) fn audit(c: &Conn<'_>, owner_id: &str, bot_id: Option<&str>, actor: &str, action: &str, detail: &Value) -> code_sql::Result<()> {
    c.execute("INSERT INTO bot_audit (owner_id, bot_id, actor, action, detail, at) VALUES (?, ?, ?, ?, ?, ?)", params![owner_id, bot_id, actor, action, detail.to_string(), now()])?;
    Ok(())
}

/// The 401 for a token whose bot (or turn) is gone.
pub(crate) fn bot_deleted() -> Error {
    Error::Coded(401, "bot_deleted", "This token's bot was deleted.".into())
}

impl Caller {
    /// The bot this caller is, if it's a bot's token.
    pub fn bot(&self) -> Option<&BotCaller> {
        match self {
            Caller::Owner { bot: Some(b), .. } => Some(b),
            _ => None,
        }
    }
}

impl Code {
    /// The bot caller for a token of `owner_id` naming `bot_id` (and the turn it was minted for),
    /// read now. The bot must still be the owner's, and the turn must still be the bot's.
    pub(crate) fn bot_caller(&self, owner_id: &str, bot_id: &str, turn_id: Option<&str>) -> Result<Arc<BotCaller>> {
        let sql = self.db.sql();
        let bot = bot_by_id(sql, bot_id)?.filter(|b| b.owner_id == owner_id).ok_or_else(bot_deleted)?;
        self.bot_caller_with(bot, turn_id.map(str::to_string), None)
    }

    /// [`Code::bot_caller`] for a bot acting within `principal`'s rights (`own_…`): what a turn
    /// that person starts would reach. A token bound to a turn always takes the person from
    /// that turn. A principal who's gone reaches nothing.
    pub(crate) fn bot_caller_with(&self, bot: BotRow, turn: Option<String>, principal: Option<String>) -> Result<Arc<BotCaller>> {
        let (principal, direct) = match &turn {
            None => (principal, None),
            Some(id) => {
                let (person, chat): (String, Option<String>) = self.db.sql().query_row(
                    "SELECT t.principal, CASE WHEN t.direct_chat = 1 AND t.attended = 1 AND t.origin = 'chat' AND t.asked_by = t.principal \
                     AND s.subject_kind = 'chat' AND s.subject_id = t.principal AND s.open = 1 AND t.report IS NULL \
                     AND t.state IN ('dispatching', 'held', 'running', 'waiting') AND NOT EXISTS \
                     (SELECT 1 FROM owner_bot_settings WHERE owner_id = ? AND estop = 1) THEN s.id END \
                     FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id WHERE t.id = ? AND s.bot_id = ?",
                    params![bot.owner_id, id, bot.id], |r| Ok((r.get(0)?, r.get(1)?)),
                ).optional()?.ok_or_else(bot_deleted)?;
                (Some(person), chat.filter(|_| !bot.estop && bot.state == "active"))
            }
        };
        let owner_user = bot.owner_user.clone();
        let principal_caller = principal.as_deref().map(|p| self.bot_person(p)).transpose()?.flatten();
        let person_caller = match (&owner_user, &principal) {
            (Some(u), Some(p)) if u == p => principal_caller.clone(),
            (Some(u), _) => Some(self.bot_person(u)?.ok_or_else(bot_deleted)?),
            (None, _) => None,
        };
        // The operator (`roll`, an open daemon's caller) has every right: nothing to cap by.
        let capped = principal.as_deref().is_some_and(|p| p != OPERATOR);
        let mut access = access::Access::load(self, &bot, person_caller.as_ref())?;
        if capped {
            access.limit_to(principal_caller.as_ref());
        }
        let chat = direct.map(|session| {
            let manages = |c: &Caller| Code::manages(c, &bot.owner_id);
            DirectChat {
                session,
                manages: (!capped || principal_caller.as_ref().is_some_and(manages)) && person_caller.as_ref().is_none_or(manages),
            }
        });
        Ok(Arc::new(BotCaller { bot, turn, chat, principal, owner_user, access }))
    }

    /// Who can fix a bot's settings, as server texts say it to whoever reads them (the session is
    /// seen by more than its asker): the person by name (`@ada`) for a person's own bots, `an
    /// admin` for an org's. `capital`: at the start of a sentence.
    pub(crate) fn fixer(&self, owner_id: &str, capital: bool) -> String {
        match self.db.owner_by_id(owner_id).ok().flatten() {
            Some(o) if o.kind == OwnerKind::User => format!("@{}", o.name),
            _ if capital => "An admin".into(),
            _ => "an admin".into(),
        }
    }

    /// A person as a caller of their own (`own_…`, a user owner), with what they reach of their
    /// orgs now: `None` when there's no such person.
    pub(crate) fn person_caller(&self, owner_id: &str) -> Result<Option<Caller>> {
        self.person_with(owner_id, Self::orgs_of_owner)
    }

    /// [`Code::person_caller`] as a bot's rights cap it (§4.1): roll's admin also owns roll's own
    /// orgs ([`Code::bot_orgs_of_owner`]). Only a bot's repo access reads it.
    pub(crate) fn bot_person(&self, owner_id: &str) -> Result<Option<Caller>> {
        self.person_with(owner_id, Self::bot_orgs_of_owner)
    }

    fn person_with(&self, owner_id: &str, orgs_of: fn(&Self, &str) -> Result<crate::Orgs>) -> Result<Option<Caller>> {
        let Some(o) = self.db.owner_by_id(owner_id)? else { return Ok(None) };
        if o.kind != OwnerKind::User {
            return Ok(None);
        }
        let orgs = orgs_of(self, &o.id)?;
        let repos = crate::collaborators::grants_of(self, &o.id)?;
        Ok(Some(Caller::Owner { id: o.id, name: o.name, token: crate::SESSION_TOKEN_NAME.into(), orgs, bot: None, repos }))
    }

    /// What `caller` may do in repo `r`: a bot's own worked-out rights there, else the higher of
    /// [`Code::repo_permission`] on its owner and the caller's collaboration on `r`
    /// (docs/code/collaborators.md): the one check every repo read, write and setting goes through.
    pub fn permission_on(caller: &Caller, r: &RepoRow) -> Option<RepoPermission> {
        match caller.bot() {
            Some(b) => b.permission_on(r),
            None => Self::repo_permission(caller, &r.owner_id).max(caller.repo_grant(&r.id)),
        }
    }

    /// Whether `caller` works `owner_id`'s agents (machines, threads, automations): it owns the
    /// owner, or it's one of the owner's own bots. What a bot's commands may do is narrowed by
    /// `agents::policy::agent_may`.
    pub fn acts_for(caller: &Caller, owner_id: &str) -> bool {
        Self::owns(caller, owner_id) || caller.bot().is_some_and(|b| b.bot.owner_id == owner_id)
    }

    /// Whether `caller` is one of the owner's people (§8, "member"): it owns it, it's in its org,
    /// or it's one of its bots.
    pub(crate) fn bot_member(caller: &Caller, owner_id: &str) -> bool {
        Self::acts_for(caller, owner_id) || caller.org(owner_id).is_some()
    }

    /// Mint a turn's token (§4.1): an owner token named `agent:<handle>` bound to the bot and the
    /// turn, working until `expires_at` (the turn's end plus [`TURN_TOKEN_GRACE_S`]).
    /// `bot.prepare` calls this when it dispatches a turn; the token is the bot's API and MCP
    /// credential for that turn, deleted when the turn ends.
    pub fn mint_turn_token(&self, turn_id: &str, expires_at: i64) -> Result<String> {
        let sql = self.db.sql();
        let found: Option<(String, String, String)> = sql
            .query_row("SELECT b.id, b.owner_id, b.handle FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id JOIN bots b ON b.id = s.bot_id WHERE t.id = ?", [turn_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let (bot_id, owner_id, handle) = found.ok_or_else(|| Error::NotFound(format!("turn {turn_id}")))?;
        let token = crate::new_token();
        let id = new_id("tok");
        let prefix: String = token.chars().take(8).collect();
        sql.execute(
            "INSERT INTO owner_tokens (hash, owner_id, name, created_at, id, prefix, bot_id, turn_id, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![crate::hash_token(&token), owner_id, format!("agent:{handle}"), now(), id, prefix, bot_id, turn_id, expires_at],
        )?;
        Ok(token)
    }

    /// An owner's display name for people fields: its name, or the id when it's gone.
    pub(crate) fn owner_name_of(&self, id: &str) -> String {
        match self.db.owner_by_id(id) {
            Ok(Some(o)) => o.name,
            _ => id.to_string(),
        }
    }

    /// The person behind `caller` (`own_…`), for who did what to a bot: a person's id, a bot's
    /// id, or `roll` for the admin.
    pub(crate) fn bot_actor(&self, caller: &Caller) -> String {
        if let Some(b) = caller.bot() {
            return b.bot.id.clone();
        }
        match caller {
            Caller::Owner { id, .. } => id.clone(),
            _ => OPERATOR.into(),
        }
    }
}

/// Who the operator is in a bot's records (`created_by`, a session's `started_by`).
pub(crate) const OPERATOR: &str = "roll";

/// The person a request by `caller` acts as with bots (docs/code/bots.md §5.14): whose chat it
/// is, whose turn, whose card answer, whose profile. A person's own owner; for `Caller::Admin`, a
/// signed-in admin's own owner when their session decided the caller (`mcp_flow::admin_person`),
/// else the operator (`roll`: its own token, a scoped operator token, an admin with no owner).
/// `None` for a bot, an app or anyone else. Reads and writes resolve it the same way.
pub(crate) fn acting_person(caller: &crate::Caller) -> Option<String> {
    match caller {
        crate::Caller::Owner { id, bot: None, .. } => Some(id.clone()),
        crate::Caller::Admin => Some(crate::mcp_flow::admin_person().unwrap_or_else(|| OPERATOR.to_string())),
        _ => None,
    }
}

/// The turn states that haven't ended: a session with one is busy.
pub(crate) const ACTIVE_TURNS: &str = "'queued', 'dispatching', 'running', 'waiting', 'held', 'stopping'";

/// `{"kind":"generated"}` and the like as JSON, or that default.
pub(crate) fn parse_json(s: &str, default: Value) -> Value {
    serde_json::from_str(s).unwrap_or(default)
}

pub(crate) fn json_list(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

#[cfg(test)]
mod backfill_tests {
    use super::backfill_sandboxes;

    /// A bot's sandbox made before `bot_sandboxes` counts as its own only when its first turn on
    /// that machine made it: asked before the sandbox, started after. One someone had made before
    /// (adopted by its name), and one whose turn never started, stay out.
    #[test]
    fn only_a_sandbox_the_bots_first_turn_made_is_backfilled() {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("control.db")), "backfill").unwrap();
        db.write(|c| -> code_sql::Result<()> {
            c.execute_batch(
                "CREATE TABLE bot_sessions (id TEXT PRIMARY KEY, bot_id TEXT NOT NULL);
                 CREATE TABLE bot_turns (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, home TEXT, created_at INTEGER NOT NULL, started_at INTEGER);
                 CREATE TABLE agent_sandboxes (id TEXT PRIMARY KEY, machine_id TEXT NOT NULL, created_at INTEGER NOT NULL);
                 CREATE TABLE bot_sandboxes (sandbox_id TEXT PRIMARY KEY, bot_id TEXT NOT NULL, created_at INTEGER NOT NULL);
                 INSERT INTO bot_sessions VALUES ('s_made', 'bot_made'), ('s_adopted', 'bot_adopted'), ('s_never', 'bot_never');
                 -- Made by its first turn (asked at 100 s, started at 105 s), in the same second as asked.
                 INSERT INTO agent_sandboxes VALUES ('sbx_made', 'mch_made', 100400);
                 INSERT INTO bot_turns VALUES ('t1', 's_made', '{\"kind\":\"sandbox\",\"id\":\"mch_made\"}', 100, 105);
                 INSERT INTO bot_turns VALUES ('t2', 's_made', '{\"kind\":\"sandbox\",\"id\":\"mch_made\"}', 500, 501);
                 -- Someone's sandbox named after the bot, made long before its first turn there.
                 INSERT INTO agent_sandboxes VALUES ('sbx_theirs', 'mch_theirs', 50000);
                 INSERT INTO bot_turns VALUES ('t3', 's_adopted', '{\"kind\":\"sandbox\",\"id\":\"mch_theirs\"}', 100, 105);
                 -- A turn that never started.
                 INSERT INTO agent_sandboxes VALUES ('sbx_never', 'mch_never', 100400);
                 INSERT INTO bot_turns VALUES ('t4', 's_never', '{\"kind\":\"sandbox\",\"id\":\"mch_never\"}', 100, NULL);",
            )?;
            backfill_sandboxes(c)
        })
        .unwrap();
        let rows: Vec<(String, String)> = db.query("SELECT sandbox_id, bot_id FROM bot_sandboxes ORDER BY sandbox_id", (), |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(rows, [("sbx_made".to_string(), "bot_made".to_string())]);
    }
}
