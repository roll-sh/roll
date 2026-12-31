//! The relay's tables in control.db: machines and their tokens, device logins, the entity mirror
//! and each owner's cursor. Every read-then-write is one `write` closure that only touches the
//! database; ids, tokens and codes are made before it (closures may re-run on Postgres).

use agent_proto::{DeviceLogin, Entity, LoginPoll, MachineAppearance, MachineColor, MachineId, MachineInfo, MachineKind, MachineLifetime, MachineRole, Mirrored, Scope, Stamped};
use code_sql::{Conn, OptionalExtension, Row, params};
use std::collections::HashMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS agent_machines (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    name TEXT NOT NULL,
    -- sha256 of the machine token (rlm_…); the token itself is never stored.
    token_hash TEXT NOT NULL UNIQUE,
    -- MachineInfo JSON from the daemon's last hello.
    info TEXT,
    created_at INTEGER NOT NULL,
    last_seen INTEGER,
    revoked_at INTEGER,
    -- The newest daemon seq mirrored (welcome.resume_from).
    seq INTEGER NOT NULL DEFAULT 0,
    -- The owner cursor of the machine's last change (added, renamed, online, offline, revoked).
    cursor INTEGER NOT NULL DEFAULT 0,
    -- The machine's mirrored records and their size (characters of JSON), against the quota;
    -- counted again from agent_entities at every hello.
    records INTEGER NOT NULL DEFAULT 0,
    size INTEGER NOT NULL DEFAULT 0,
    -- MachineAppearance JSON (its colour and kind, as its owner set them); NULL: unset.
    appearance TEXT
);
CREATE INDEX IF NOT EXISTS agent_machines_owner ON agent_machines (owner_id, cursor);
CREATE TABLE IF NOT EXISTS agent_logins (
    -- sha256 of the device code the CLI polls with.
    device_hash TEXT PRIMARY KEY,
    user_code TEXT NOT NULL UNIQUE,
    -- pending | approved | denied
    status TEXT NOT NULL,
    name TEXT NOT NULL,
    owner_id TEXT,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    -- What `roll agent login` said about the machine (shown before approving).
    hostname TEXT,
    os TEXT,
    -- Who started it (`ip:<address>`, an IPv6 address's /64): pending logins are capped per
    -- client, and a full table makes room from the noisiest one. An install code's is
    -- `owner:<owner id>`.
    client TEXT,
    -- An install code's machine (`mch_…`), chosen when the dashboard made the code, so it can
    -- watch for that machine; NULL for a device login (its machine's id is made at the poll).
    machine_id TEXT
);
CREATE TABLE IF NOT EXISTS agent_entities (
    owner_id TEXT NOT NULL,
    machine_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    thread TEXT,
    -- shell | detail
    scope TEXT NOT NULL,
    seq INTEGER NOT NULL,
    cursor INTEGER NOT NULL,
    json TEXT NOT NULL,
    PRIMARY KEY (machine_id, kind, id)
);
CREATE INDEX IF NOT EXISTS agent_entities_cursor ON agent_entities (owner_id, cursor);
CREATE INDEX IF NOT EXISTS agent_entities_thread ON agent_entities (owner_id, thread);
CREATE TABLE IF NOT EXISTS agent_cursors (
    owner_id TEXT PRIMARY KEY,
    cursor INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS agent_grants (
    -- sha256 of a grant token (rlg_…): git access to one repo for one command.
    token_hash TEXT PRIMARY KEY,
    machine_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    -- 1: it may push.
    can_push INTEGER NOT NULL,
    -- The one ref it may push (refs/heads/<the thread's branch>); NULL: none.
    push_ref TEXT,
    -- Unix ms.
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS agent_grants_expiry ON agent_grants (expires_at);
CREATE INDEX IF NOT EXISTS agent_grants_machine ON agent_grants (machine_id);
CREATE TABLE IF NOT EXISTS agent_repo_grants (
    -- Another owner's repo a command someone really sent granted on a machine (a clone, a pull,
    -- a publish): what lets the relay auto-pull it there (agents::pull). Cleared when the last of
    -- the machine's projects naming it is removed, or the machine is.
    machine_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    -- The repo as the command named it (a project's RepoRef).
    repo_owner TEXT NOT NULL,
    repo_name TEXT NOT NULL,
    -- Whose rights the command's grant stood on (agent_grants.via).
    via TEXT NOT NULL,
    -- Unix ms.
    at INTEGER NOT NULL,
    PRIMARY KEY (machine_id, repo_id)
);
CREATE TABLE IF NOT EXISTS agent_links (
    -- What roll code knows about a thread: the change it was published as and the work item it
    -- took. Merged into the thread's mirrored record (Thread.change, Thread.work).
    owner_id TEXT NOT NULL,
    machine_id TEXT NOT NULL,
    thread TEXT NOT NULL,
    change_id TEXT,
    work_id TEXT,
    -- ThreadChange / WorkRef JSON, as last merged into the thread's record.
    change_json TEXT,
    work_json TEXT,
    -- 1 once the change landed or closed: nothing more to follow.
    settled INTEGER NOT NULL DEFAULT 0,
    -- Who holds the claim on the work item that the relay keeps alive while the thread works
    -- (work_items.claimed_by); NULL once there's nothing to keep.
    claimant TEXT,
    PRIMARY KEY (machine_id, thread)
);
CREATE INDEX IF NOT EXISTS agent_links_unsettled ON agent_links (settled, owner_id);
"#;

/// How long a device login's codes live (seconds).
pub const LOGIN_TTL_S: i64 = 15 * 60;
/// How often the CLI polls (seconds).
pub const LOGIN_INTERVAL_S: u32 = 5;
/// Device logins waiting at once, for everyone: `POST login` needs no token.
pub const MAX_PENDING_LOGINS: i64 = 10_000;
/// Device logins one client (address) may have waiting at once.
pub const MAX_PENDING_PER_CLIENT: i64 = 20;
/// Install codes one owner may have live at once: a new one past this replaces the oldest.
pub const MAX_INSTALL_CODES: i64 = 20;
/// How long an approved login stays exchangeable at least, however near its expiry it was
/// approved (ms): the CLI polls every [`LOGIN_INTERVAL_S`].
const APPROVED_GRACE_MS: i64 = 60_000;
/// Machines one owner may have.
pub const MAX_MACHINES: i64 = 200;
/// Rows one catch-up query reads.
pub const PAGE: i64 = 1000;

#[derive(Clone, Debug)]
pub struct MachineRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub info: Option<MachineInfo>,
    pub created_at: i64,
    pub last_seen: Option<i64>,
    pub revoked: bool,
    pub seq: u64,
    pub cursor: u64,
    /// Set for a roll-hosted sandbox (`sandbox::store` keeps it in step).
    pub sandbox: Option<agent_proto::SandboxInfo>,
    /// Its colour, kind, role and tags, as its owner set them.
    pub appearance: MachineAppearance,
    /// Set when it's temporary (`agents::roles`).
    pub temporary: Option<TemporaryRow>,
}

/// A temporary machine's lifetime and where its expiry is (the `agent_machines` columns
/// `lifetime`, `used_at`, `expiry_warned`, `expiry_waiting` and `expired_at`).
#[derive(Clone, Debug)]
pub struct TemporaryRow {
    pub lifetime: MachineLifetime,
    /// When it was last used (a command sent to it, or the lifetime set), unix ms.
    pub used_at: i64,
    /// The `ends()` its owner was told about ahead.
    pub warned: Option<i64>,
    /// Why it's past its time and still here.
    pub waiting: Option<String>,
    /// When its expiry was claimed: it's being deleted (a sandbox) or unlinked.
    pub expired_at: Option<i64>,
}

impl TemporaryRow {
    pub fn ends(&self) -> i64 {
        self.lifetime.ends(self.used_at.max(0) as u64).min(i64::MAX as u64) as i64
    }
}

const MACHINE_COLS: &str = "id, owner_id, name, info, created_at, last_seen, revoked_at, seq, cursor, sandbox, appearance, lifetime, used_at, expiry_warned, expiry_waiting, expired_at";

fn machine_row(r: &Row<'_>) -> code_sql::Result<MachineRow> {
    Ok(MachineRow {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        name: r.get(2)?,
        info: r.get::<_, Option<String>>(3)?.and_then(|s| serde_json::from_str(&s).ok()),
        created_at: r.get(4)?,
        last_seen: r.get(5)?,
        revoked: r.get::<_, Option<i64>>(6)?.is_some(),
        seq: r.get::<_, i64>(7)?.max(0) as u64,
        cursor: r.get::<_, i64>(8)?.max(0) as u64,
        sandbox: r.get::<_, Option<String>>(9)?.and_then(|s| serde_json::from_str(&s).ok()),
        appearance: r.get::<_, Option<String>>(10)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        temporary: match r.get::<_, Option<String>>(11)?.and_then(|s| serde_json::from_str::<MachineLifetime>(&s).ok()) {
            Some(lifetime) => Some(TemporaryRow {
                lifetime,
                used_at: r.get::<_, Option<i64>>(12)?.unwrap_or_else(|| r.get::<_, i64>(4).unwrap_or(0)),
                warned: r.get(13)?,
                waiting: r.get(14)?,
                expired_at: r.get(15)?,
            }),
            None => None,
        },
    })
}

/// Take `n` cursors of an owner; returns the first.
pub(crate) fn take_cursors(c: &Conn<'_>, owner_id: &str, n: u64) -> code_sql::Result<u64> {
    c.execute("INSERT INTO agent_cursors (owner_id, cursor) VALUES (?, 0) ON CONFLICT (owner_id) DO NOTHING", [owner_id])?;
    c.execute("UPDATE agent_cursors SET cursor = cursor + ? WHERE owner_id = ?", params![n as i64, owner_id])?;
    let end: i64 = c.query_row("SELECT cursor FROM agent_cursors WHERE owner_id = ?", [owner_id], |r| r.get(0))?;
    Ok(end as u64 + 1 - n)
}

pub fn owner_name(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Option<String>> {
    db.query_row("SELECT name FROM owners WHERE id = ?", [owner_id], |r| r.get(0)).optional()
}

pub fn owner_cursor(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<u64> {
    let c: Option<i64> = db.query_row("SELECT cursor FROM agent_cursors WHERE owner_id = ?", [owner_id], |r| r.get(0)).optional()?;
    Ok(c.unwrap_or(0).max(0) as u64)
}

// ── machines ──

pub fn machine(db: &code_sql::Db, id: &str) -> code_sql::Result<Option<MachineRow>> {
    db.query_row(&format!("SELECT {MACHINE_COLS} FROM agent_machines WHERE id = ?"), [id], machine_row).optional()
}

pub(crate) fn machine_on(c: &Conn<'_>, id: &str) -> code_sql::Result<Option<MachineRow>> {
    c.query_row(&format!("SELECT {MACHINE_COLS} FROM agent_machines WHERE id = ?"), [id], machine_row).optional()
}

/// The live machine a token opens.
pub fn machine_by_token(db: &code_sql::Db, hash: &str) -> code_sql::Result<Option<MachineRow>> {
    db.query_row(&format!("SELECT {MACHINE_COLS} FROM agent_machines WHERE token_hash = ? AND revoked_at IS NULL"), [hash], machine_row).optional()
}

pub fn machines(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Vec<MachineRow>> {
    db.query(&format!("SELECT {MACHINE_COLS} FROM agent_machines WHERE owner_id = ? AND revoked_at IS NULL ORDER BY created_at, id"), [owner_id], machine_row)
}

/// Machines (revoked ones too) that changed after `cursor`, oldest change first.
pub fn machines_after(db: &code_sql::Db, owner_id: &str, cursor: u64) -> code_sql::Result<Vec<MachineRow>> {
    db.query(
        &format!("SELECT {MACHINE_COLS} FROM agent_machines WHERE owner_id = ? AND cursor > ? ORDER BY cursor LIMIT ?"),
        params![owner_id, cursor as i64, PAGE],
        machine_row,
    )
}

pub(crate) fn insert_machine(c: &Conn<'_>, id: &str, owner_id: &str, name: &str, token_hash: &str, now: i64) -> code_sql::Result<Option<MachineRow>> {
    let n: i64 = c.query_row("SELECT COUNT(*) FROM agent_machines WHERE owner_id = ? AND revoked_at IS NULL", [owner_id], |r| r.get(0))?;
    if n >= MAX_MACHINES {
        return Ok(None);
    }
    let cursor = take_cursors(c, owner_id, 1)?;
    c.execute(
        "INSERT INTO agent_machines (id, owner_id, name, token_hash, created_at, cursor) VALUES (?, ?, ?, ?, ?, ?)",
        params![id, owner_id, name, token_hash, now, cursor as i64],
    )?;
    let row = MachineRow { id: id.into(), owner_id: owner_id.into(), name: name.into(), info: None, created_at: now, last_seen: None, revoked: false, seq: 0, cursor, sandbox: None, appearance: MachineAppearance::default(), temporary: None };
    Ok(Some(row))
}

pub fn add_machine(db: &code_sql::Db, id: &str, owner_id: &str, name: &str, token_hash: &str) -> code_sql::Result<Option<MachineRow>> {
    let now = code_sql::now_ms();
    db.write(|c| insert_machine(c, id, owner_id, name, token_hash, now))
}

/// A change to a machine's record by its owner: each field `None` leaves it as it is; inside
/// `color`, `kind`, `role` and `lifetime`, `Some(None)` clears it (a cleared lifetime is Keep).
#[derive(Clone, Debug, Default)]
pub struct MachinePatch {
    pub name: Option<String>,
    pub color: Option<Option<MachineColor>>,
    pub kind: Option<Option<MachineKind>>,
    pub role: Option<Option<MachineRole>>,
    pub tags: Option<Vec<String>>,
    pub lifetime: Option<Option<MachineLifetime>>,
}

/// What [`update_machine`] did.
pub enum Updated {
    Machine(Box<MachineRow>),
    /// The owner has no such live machine.
    NotFound,
    /// Its lifetime ended and it's being deleted: too late to keep it.
    Expiring,
}

/// Change a machine's record, under one new cursor. A lifetime set starts its clock now.
pub fn update_machine(db: &code_sql::Db, owner_id: &str, id: &str, patch: &MachinePatch) -> code_sql::Result<Updated> {
    let now = code_sql::now_ms();
    db.write(|c| {
        let Some(mut m) = machine_on(c, id)?.filter(|m| m.owner_id == owner_id && !m.revoked) else {
            return Ok(Updated::NotFound);
        };
        if patch.lifetime.is_some() && m.temporary.as_ref().is_some_and(|t| t.expired_at.is_some()) {
            return Ok(Updated::Expiring);
        }
        if let Some(name) = &patch.name {
            m.name = name.clone();
        }
        if let Some(color) = patch.color {
            m.appearance.color = color;
        }
        if let Some(kind) = patch.kind {
            m.appearance.kind = kind;
        }
        if let Some(role) = &patch.role {
            m.appearance.role = role.clone();
        }
        if let Some(tags) = &patch.tags {
            m.appearance.tags = tags.clone();
        }
        let appearance = (!m.appearance.is_empty()).then(|| serde_json::to_string(&m.appearance).unwrap_or_default());
        let cursor = take_cursors(c, owner_id, 1)?;
        c.execute(
            "UPDATE agent_machines SET name = ?, appearance = ?, cursor = ? WHERE id = ?",
            params![m.name, appearance, cursor as i64, id],
        )?;
        if let Some(lifetime) = patch.lifetime {
            let json = lifetime.map(|l| serde_json::to_string(&l).unwrap_or_default());
            c.execute(
                "UPDATE agent_machines SET lifetime = ?, used_at = ?, expiry_warned = NULL, expiry_waiting = NULL, expired_at = NULL WHERE id = ?",
                params![json, now, id],
            )?;
        }
        Ok(c.query_row(&format!("SELECT {MACHINE_COLS} FROM agent_machines WHERE id = ?"), [id], machine_row).optional()?.map_or(Updated::NotFound, |m| Updated::Machine(Box::new(m))))
    })
}

/// A temporary machine was used now (a command sent to it): its idle clock starts again. At most
/// once a minute; the machine as it is now when its record changed (under a new cursor), so its
/// countdown moves on every device.
pub fn used(db: &code_sql::Db, id: &str) -> code_sql::Result<Option<MachineRow>> {
    let now = code_sql::now_ms();
    db.write(|c| {
        let Some(m) = machine_on(c, id)?.filter(|m| !m.revoked) else { return Ok(None) };
        let Some(t) = &m.temporary else { return Ok(None) };
        if matches!(t.lifetime, MachineLifetime::At(_)) || t.expired_at.is_some() || now - t.used_at < 60_000 {
            return Ok(None);
        }
        let cursor = take_cursors(c, &m.owner_id, 1)?;
        c.execute("UPDATE agent_machines SET used_at = ?, expiry_waiting = NULL, cursor = ? WHERE id = ?", params![now, cursor as i64, id])?;
        c.query_row(&format!("SELECT {MACHINE_COLS} FROM agent_machines WHERE id = ?"), [id], machine_row).optional()
    })
}

/// A sandbox went to sleep: one that lives while it's in use (`IdleMinutes`) is at its end now.
/// Whether it is.
pub fn idled(db: &code_sql::Db, id: &str) -> code_sql::Result<bool> {
    let now = code_sql::now_ms();
    db.write(|c| {
        let Some(MachineLifetime::IdleMinutes(m)) = machine_on(c, id)?.filter(|m| !m.revoked).and_then(|m| m.temporary).map(|t| t.lifetime) else { return Ok(false) };
        c.execute("UPDATE agent_machines SET used_at = ? WHERE id = ?", params![now - i64::from(m) * 60_000, id])?;
        Ok(true)
    })
}

/// Owners with a temporary machine, for the expiry sweep.
pub fn owners_with_lifetimes(db: &code_sql::Db) -> code_sql::Result<Vec<String>> {
    db.query("SELECT DISTINCT owner_id FROM agent_machines WHERE lifetime IS NOT NULL AND revoked_at IS NULL", params![], |r| r.get(0))
}

/// An owner's temporary machines.
pub fn temporary_machines(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Vec<MachineRow>> {
    db.query(
        &format!("SELECT {MACHINE_COLS} FROM agent_machines WHERE owner_id = ? AND lifetime IS NOT NULL AND revoked_at IS NULL ORDER BY created_at, id"),
        [owner_id],
        machine_row,
    )
}

/// What the sweep claims of a temporary machine in one write, on its record as it is then.
pub enum Claim {
    /// Nothing to do (kept, used again, gone, or already done).
    Nothing,
    /// Tell its owner it goes soon (once per end).
    Warn(MachineRow),
    /// It waits for `why`: tell its owner (once per reason).
    Wait(MachineRow),
    /// Its expiry is claimed: delete or unlink it (again after a restart: both are idempotent).
    Expire(MachineRow),
}

/// Claim the next step of a temporary machine's expiry: `warn_ms` says how long ahead its owner is
/// told (`None`: never), and `blocked` says why it can't go now
/// (read inside the write, on the record as it is). A warning is claimed once per end, a wait
/// once per reason, an expiry once, and a claimed expiry is handed out again until the machine is
/// gone, so a crash between the claim and the act repeats the act.
pub fn claim_expiry(db: &code_sql::Db, id: &str, now: i64, warn_ms: &dyn Fn(agent_proto::MachineLifetime) -> Option<i64>, blocked: &dyn Fn(&Conn<'_>, &MachineRow) -> code_sql::Result<Option<String>>) -> code_sql::Result<Claim> {
    db.write(|c| {
        let Some(m) = machine_on(c, id)?.filter(|m| !m.revoked) else { return Ok(Claim::Nothing) };
        let Some(t) = m.temporary.clone() else { return Ok(Claim::Nothing) };
        if t.expired_at.is_some() {
            return Ok(Claim::Expire(m));
        }
        let ends = t.ends();
        if now < ends {
            if warn_ms(t.lifetime).is_some_and(|ahead| now >= ends - ahead) && t.warned != Some(ends) {
                c.execute("UPDATE agent_machines SET expiry_warned = ? WHERE id = ?", params![ends, id])?;
                return Ok(Claim::Warn(m));
            }
            return Ok(Claim::Nothing);
        }
        if let Some(why) = blocked(c, &m)? {
            if t.waiting.as_deref() == Some(why.as_str()) {
                return Ok(Claim::Nothing);
            }
            let cursor = take_cursors(c, &m.owner_id, 1)?;
            c.execute("UPDATE agent_machines SET expiry_waiting = ?, cursor = ? WHERE id = ?", params![why, cursor as i64, id])?;
            return Ok(machine_on(c, id)?.map_or(Claim::Nothing, Claim::Wait));
        }
        let cursor = take_cursors(c, &m.owner_id, 1)?;
        c.execute("UPDATE agent_machines SET expired_at = ?, expiry_waiting = NULL, cursor = ? WHERE id = ?", params![now, cursor as i64, id])?;
        Ok(machine_on(c, id)?.map_or(Claim::Nothing, Claim::Expire))
    })
}

/// Set `role` on `to` and take it off every other machine of the owner that had it (the
/// gateway's role follows the gateway). Each machine changed, under new cursors.
pub fn move_role(db: &code_sql::Db, owner_id: &str, role: &MachineRole, to: &str) -> code_sql::Result<Vec<MachineRow>> {
    db.write(|c| {
        let mut changed = Vec::new();
        let rows: Vec<MachineRow> = c.query(&format!("SELECT {MACHINE_COLS} FROM agent_machines WHERE owner_id = ? AND revoked_at IS NULL"), [owner_id], machine_row)?;
        for mut m in rows {
            let want = if m.id == to { Some(role.clone()) } else if m.appearance.role.as_ref() == Some(role) { None } else { continue };
            if m.appearance.role == want {
                continue;
            }
            m.appearance.role = want;
            let appearance = (!m.appearance.is_empty()).then(|| serde_json::to_string(&m.appearance).unwrap_or_default());
            let cursor = take_cursors(c, owner_id, 1)?;
            c.execute("UPDATE agent_machines SET appearance = ?, cursor = ? WHERE id = ?", params![appearance, cursor as i64, m.id])?;
            if let Some(row) = machine_on(c, &m.id)? {
                changed.push(row);
            }
        }
        Ok(changed)
    })
}

fn live(c: &Conn<'_>, owner_id: &str, id: &str) -> code_sql::Result<bool> {
    Ok(c.query_row("SELECT 1 FROM agent_machines WHERE id = ? AND owner_id = ? AND revoked_at IS NULL", [id, owner_id], |_| Ok(())).optional()?.is_some())
}

/// Revoke a machine and drop its mirrored records: the cursor of the removal, or `None` if the
/// owner has no such live machine.
pub fn revoke_machine(db: &code_sql::Db, owner_id: &str, id: &str) -> code_sql::Result<Option<u64>> {
    let now = code_sql::now_ms();
    db.write(|c| {
        if !live(c, owner_id, id)? {
            return Ok(None);
        }
        let cursor = take_cursors(c, owner_id, 1)?;
        c.execute("UPDATE agent_machines SET revoked_at = ?, cursor = ? WHERE id = ?", params![now, cursor as i64, id])?;
        c.execute("DELETE FROM agent_entities WHERE machine_id = ?", [id])?;
        c.execute("DELETE FROM agent_links WHERE machine_id = ?", [id])?;
        c.execute("DELETE FROM agent_grants WHERE machine_id = ?", [id])?;
        c.execute("DELETE FROM agent_repo_grants WHERE machine_id = ?", [id])?;
        Ok(Some(cursor))
    })
}

/// A machine connected, said hello again, or went away: store what it said and when, under a
/// new cursor. `None` if it was revoked meanwhile.
pub fn touch_machine(db: &code_sql::Db, id: &str, info: Option<&MachineInfo>) -> code_sql::Result<Option<MachineRow>> {
    let now = code_sql::now_ms();
    let info = info.map(|i| serde_json::to_string(i).unwrap_or_default());
    db.write(|c| {
        let Some(owner_id) = c.query_row("SELECT owner_id FROM agent_machines WHERE id = ? AND revoked_at IS NULL", [id], |r| r.get::<_, String>(0)).optional()? else {
            return Ok(None);
        };
        let cursor = take_cursors(c, &owner_id, 1)?;
        if info.is_some() {
            // A hello: the quota's counts from the records themselves.
            c.execute(
                "UPDATE agent_machines SET records = (SELECT COUNT(*) FROM agent_entities WHERE machine_id = ?), \
                 size = (SELECT COALESCE(SUM(LENGTH(json)), 0) FROM agent_entities WHERE machine_id = ?) WHERE id = ?",
                [id, id, id],
            )?;
        }
        match &info {
            Some(i) => c.execute("UPDATE agent_machines SET info = ?, last_seen = ?, cursor = ? WHERE id = ?", params![i, now, cursor as i64, id])?,
            None => c.execute("UPDATE agent_machines SET last_seen = ?, cursor = ? WHERE id = ?", params![now, cursor as i64, id])?,
        };
        c.query_row(&format!("SELECT {MACHINE_COLS} FROM agent_machines WHERE id = ?"), [id], machine_row).optional()
    })
}

// ── device logins ──

pub enum NewLogin {
    Created,
    /// The user code is taken: make another.
    CodeTaken,
    /// This client has [`LoginCaps::per_client`] logins waiting.
    Busy,
}

/// How many device logins may wait: per client, and in all. A full table never refuses a new
/// login: the oldest pending one of the client with the most waiting makes room, so one noisy
/// client (or many) can't lock everyone else out.
#[derive(Clone, Copy, Debug)]
pub struct LoginCaps {
    pub per_client: i64,
    pub total: i64,
}

pub const LOGIN_CAPS: LoginCaps = LoginCaps { per_client: MAX_PENDING_PER_CLIENT, total: MAX_PENDING_LOGINS };

/// What a machine says about itself when it starts a login.
pub struct LoginMachine<'a> {
    pub name: &'a str,
    pub hostname: Option<&'a str>,
    pub os: Option<&'a str>,
}

/// Start a device login for `client` (who asked: [`super::api`]'s client key), within `caps`.
pub fn create_login(db: &code_sql::Db, device_hash: &str, user_code: &str, m: &LoginMachine<'_>, client: &str, caps: LoginCaps) -> code_sql::Result<NewLogin> {
    let now = code_sql::now_ms();
    db.write(|c| {
        // Expired logins go here (anyone may start one, so they're bounded and swept).
        c.execute("DELETE FROM agent_logins WHERE expires_at < ?", [now])?;
        let mine: i64 = c.query_row("SELECT COUNT(*) FROM agent_logins WHERE status = 'pending' AND client = ?", [client], |r| r.get(0))?;
        if mine >= caps.per_client {
            return Ok(NewLogin::Busy);
        }
        let n: i64 = c.query_row("SELECT COUNT(*) FROM agent_logins", (), |r| r.get(0))?;
        if n >= caps.total {
            // Room from the client with the most logins waiting: its oldest one goes.
            let noisiest: Option<String> = c
                .query_row(
                    "SELECT COALESCE(client, '') FROM agent_logins WHERE status = 'pending' GROUP BY COALESCE(client, '') ORDER BY COUNT(*) DESC, MIN(created_at) LIMIT 1",
                    (),
                    |r| r.get(0),
                )
                .optional()?;
            let oldest = |sql: &str, p: Vec<code_sql::Value>| c.query_row(sql, p, |r| r.get::<_, String>(0)).optional();
            let victim = match noisiest {
                Some(k) => oldest(
                    "SELECT device_hash FROM agent_logins WHERE status = 'pending' AND COALESCE(client, '') = ? ORDER BY created_at, device_hash LIMIT 1",
                    vec![code_sql::Value::Text(k)],
                )?,
                // Nothing pending: decided logins the CLI hasn't picked up yet.
                None => oldest("SELECT device_hash FROM agent_logins ORDER BY created_at, device_hash LIMIT 1", vec![])?,
            };
            if let Some(v) = victim {
                c.execute("DELETE FROM agent_logins WHERE device_hash = ?", [v])?;
            }
        }
        let added = c.execute(
            "INSERT INTO agent_logins (device_hash, user_code, status, name, created_at, expires_at, hostname, os, client) VALUES (?, ?, 'pending', ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
            params![device_hash, user_code, m.name, now, now + LOGIN_TTL_S * 1000, m.hostname, m.os, client],
        )?;
        Ok(if added == 1 { NewLogin::Created } else { NewLogin::CodeTaken })
    })
}

/// A login still waiting for approval, by its user code.
pub fn pending_login(db: &code_sql::Db, user_code: &str) -> code_sql::Result<Option<agent_proto::PendingLogin>> {
    let now = code_sql::now_ms();
    db.query_row(
        "SELECT user_code, name, hostname, os, created_at, expires_at FROM agent_logins WHERE user_code = ? AND status = 'pending' AND expires_at >= ?",
        params![user_code, now],
        |r| {
            Ok(agent_proto::PendingLogin {
                user_code: r.get(0)?,
                name: r.get(1)?,
                hostname: r.get(2)?,
                os: r.get(3)?,
                created_at: r.get::<_, i64>(4)?.max(0) as u64,
                expires_at: r.get::<_, i64>(5)?.max(0) as u64,
            })
        },
    )
    .optional()
}

/// Approve (`owner_id` set) or deny a pending login by its user code. False if there's no such
/// pending login.
pub fn decide_login(db: &code_sql::Db, user_code: &str, owner_id: &str, approve: bool, name: Option<&str>) -> code_sql::Result<bool> {
    let now = code_sql::now_ms();
    db.write(|c| {
        let n = if approve {
            c.execute(
                "UPDATE agent_logins SET status = 'approved', owner_id = ?, name = COALESCE(?, name), expires_at = CASE WHEN expires_at < ? THEN ? ELSE expires_at END WHERE user_code = ? AND status = 'pending' AND expires_at >= ?",
                params![owner_id, name, now + APPROVED_GRACE_MS, now + APPROVED_GRACE_MS, user_code, now],
            )?
        } else {
            c.execute(
                "UPDATE agent_logins SET status = 'denied', owner_id = ? WHERE user_code = ? AND status = 'pending' AND expires_at >= ?",
                params![owner_id, user_code, now],
            )?
        };
        Ok(n == 1)
    })
}

/// An install code (docs/code/agents.md, "Connect your computer"): a device login the owner made
/// already approved, for machine `machine_id`, which one exchange (`poll_login`) turns into that
/// machine and its token within [`LOGIN_TTL_S`]. False if `user_code` is taken (make another).
/// Past [`MAX_INSTALL_CODES`] live ones, the owner's oldest goes.
pub fn create_install_code(db: &code_sql::Db, device_hash: &str, user_code: &str, owner_id: &str, machine_id: &str) -> code_sql::Result<bool> {
    let now = code_sql::now_ms();
    let client = format!("owner:{owner_id}");
    db.write(|c| {
        c.execute("DELETE FROM agent_logins WHERE expires_at < ?", [now])?;
        let live: i64 = c.query_row("SELECT COUNT(*) FROM agent_logins WHERE client = ?", [&client], |r| r.get(0))?;
        if live >= MAX_INSTALL_CODES {
            c.execute(
                "DELETE FROM agent_logins WHERE device_hash IN (SELECT device_hash FROM agent_logins WHERE client = ? ORDER BY created_at, device_hash LIMIT ?)",
                params![client, live + 1 - MAX_INSTALL_CODES],
            )?;
        }
        let added = c.execute(
            "INSERT INTO agent_logins (device_hash, user_code, status, name, owner_id, created_at, expires_at, client, machine_id) VALUES (?, ?, 'approved', '', ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
            params![device_hash, user_code, owner_id, now, now + LOGIN_TTL_S * 1000, client, machine_id],
        )?;
        Ok(added == 1)
    })
}

/// A login's row as a poll reads it: status, name, owner, expiry and an install code's machine.
type PolledLogin = (String, String, Option<String>, i64, Option<String>);

/// What a poll finds. An approved login becomes a machine with `machine_id` and `token_hash`
/// (made by the caller; an install code's own machine id wins) and is gone after: the token is
/// handed out once. `name` is what the machine calls itself, for an install code (made before
/// anyone knew the machine); a device login keeps the name it was approved with.
pub fn poll_login(db: &code_sql::Db, device_hash: &str, machine_id: &str, token_hash: &str, name: &str) -> code_sql::Result<(LoginPoll, Option<MachineRow>)> {
    let now = code_sql::now_ms();
    db.write(|c| {
        let found: Option<PolledLogin> = c
            .query_row("SELECT status, name, owner_id, expires_at, machine_id FROM agent_logins WHERE device_hash = ?", [device_hash], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .optional()?;
        let Some((status, stored_name, owner_id, expires_at, chosen)) = found else { return Ok((LoginPoll::Expired, None)) };
        if expires_at < now {
            c.execute("DELETE FROM agent_logins WHERE device_hash = ?", [device_hash])?;
            return Ok((LoginPoll::Expired, None));
        }
        match status.as_str() {
            "approved" => {
                let owner_id = owner_id.unwrap_or_default();
                c.execute("DELETE FROM agent_logins WHERE device_hash = ?", [device_hash])?;
                let Some(owner) = c.query_row("SELECT name FROM owners WHERE id = ?", [&owner_id], |r| r.get::<_, String>(0)).optional()? else {
                    return Ok((LoginPoll::Expired, None));
                };
                let machine_id = chosen.as_deref().unwrap_or(machine_id);
                let name = if stored_name.is_empty() { name } else { &stored_name };
                match insert_machine(c, machine_id, &owner_id, name, token_hash, now)? {
                    Some(m) => Ok((LoginPoll::Approved { token: String::new(), machine: MachineId(machine_id.into()), owner }, Some(m))),
                    None => Ok((LoginPoll::Denied, None)),
                }
            }
            "denied" => {
                c.execute("DELETE FROM agent_logins WHERE device_hash = ?", [device_hash])?;
                Ok((LoginPoll::Denied, None))
            }
            _ => Ok((LoginPoll::Pending, None)),
        }
    })
}

pub fn login_response(device_code: String, user_code: String, web_url: &str) -> DeviceLogin {
    let verification_uri = format!("{}/dashboard/agents/connect?code={user_code}", web_url.trim_end_matches('/'));
    DeviceLogin { device_code, user_code, verification_uri, interval: LOGIN_INTERVAL_S, expires_in: LOGIN_TTL_S as u32 }
}

// ── the mirror ──

fn kind_str(e: &Entity) -> &'static str {
    kind_str_of(e.kind())
}

/// What a batch of upserts did.
pub struct Mirroring {
    /// The newest seq of the batch (what to ack).
    pub ack: u64,
    /// The records that were newer than what the relay held, with their cursors.
    pub changed: Vec<Mirrored>,
    /// Records not kept because the machine (or its owner) is over [`Quota`].
    pub refused: u32,
    /// Agent events went into the owner's automation inbox, or runs waiting on a thread were
    /// woken: wake the engine.
    pub automated: bool,
}

/// How much of a machine's records the relay keeps: records and their size (characters of
/// JSON) per machine, and the size over all of an owner's machines. A record that would go past
/// any of them isn't kept (updates that don't grow and tombstones always are); the link says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quota {
    pub records: i64,
    pub size: i64,
    pub owner_size: i64,
}

pub const QUOTA: Quota = Quota { records: 250_000, size: 512 << 20, owner_size: 2 << 30 };

/// Store a batch of a machine's records, keeping the newest `seq` of each, within `quota`.
/// `None` if the machine was revoked meanwhile.
/// `turns`: roll lowers bots' turns (full access on), so an agent's or a fork's thread is recorded as
/// its root's turn's (`bots::lower::follows_root`); off, nothing more is written than ever was.
pub fn mirror(db: &code_sql::Db, owner_id: &str, machine_id: &str, items: &[Stamped], quota: Quota, turns: bool) -> code_sql::Result<Option<Mirroring>> {
    let now = code_sql::now_ms();
    // The newest of each record within the batch.
    let mut newest: HashMap<(&'static str, &str), &Stamped> = HashMap::new();
    for s in items {
        let k = (kind_str(&s.entity), s.entity.id());
        if newest.get(&k).is_none_or(|o| o.seq < s.seq) {
            newest.insert(k, s);
        }
    }
    let mut batch: Vec<&Stamped> = newest.into_values().collect();
    batch.sort_by_key(|s| s.seq);
    let ack = batch.last().map_or(0, |s| s.seq);
    db.write(|c| {
        if !live(c, owner_id, machine_id)? {
            return Ok(None);
        }
        let (mut records, mut size): (i64, i64) = c.query_row("SELECT records, size FROM agent_machines WHERE id = ?", [machine_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut owner_size: i64 = c.query_row("SELECT COALESCE(SUM(size), 0) FROM agent_machines WHERE owner_id = ? AND revoked_at IS NULL", [owner_id], |r| r.get(0))?;
        // Automations listening for agent events, or runs waiting on threads (automations).
        let listening = super::automations::triggers::agents_listen(c, owner_id)?;
        let mut automated = false;
        // What goes in: (record, the record to store, its JSON).
        let mut keep: Vec<(&Stamped, Entity, String)> = Vec::new();
        let mut refused = 0;
        for s in &batch {
            let held: Option<(i64, i64)> = c
                .query_row(
                    "SELECT seq, LENGTH(json) FROM agent_entities WHERE machine_id = ? AND kind = ? AND id = ?",
                    [machine_id, kind_str(&s.entity), s.entity.id()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if held.is_some_and(|(h, _)| (h.max(0) as u64) >= s.seq) {
                continue;
            }
            if listening {
                let old: Option<Entity> = match held {
                    Some(_) => c
                        .query_row("SELECT json FROM agent_entities WHERE machine_id = ? AND kind = ? AND id = ?", [machine_id, kind_str(&s.entity), s.entity.id()], |r| r.get::<_, String>(0))
                        .optional()?
                        .and_then(|j| serde_json::from_str(&j).ok()),
                    None => None,
                };
                automated |= super::automations::triggers::record_agent_events(c, owner_id, machine_id, old.as_ref(), &s.entity, s.seq, &batch)?;
            }
            // What roll code knows about a thread is the relay's: it goes over the daemon's.
            let mut entity = s.entity.clone();
            if let Entity::Thread(t) = &mut entity {
                overlay(c, machine_id, t)?;
            }
            // Who may see it: a private thread's person, for the thread and all that's in it.
            let json = serde_json::to_string(&entity).unwrap_or_default();
            let (more, grows) = match held {
                None => (1, json.chars().count() as i64),
                Some((_, len)) => (0, json.chars().count() as i64 - len),
            };
            let over = records + more > quota.records || size + grows > quota.size || owner_size + grows > quota.owner_size;
            if (more > 0 || grows > 0) && over && !matches!(entity, Entity::Removed(_)) {
                refused += 1;
                continue;
            }
            (records, size, owner_size) = (records + more, size + grows, owner_size + grows);
            keep.push((s, entity, json));
        }
        let mut changed = Vec::with_capacity(keep.len());
        if !keep.is_empty() {
            let first = take_cursors(c, owner_id, keep.len() as u64)?;
            for (n, (s, entity, json)) in keep.into_iter().enumerate() {
                let cursor = first + n as u64;
                let scope = match s.entity.scope() {
                    Scope::Shell => "shell",
                    Scope::Detail => "detail",
                };
                if let Entity::Removed(r) = &entity
                    && r.entity == agent_proto::EntityKind::Thread
                {
                    c.execute("DELETE FROM agent_links WHERE machine_id = ? AND thread = ?", [machine_id, r.id.as_str()])?;
                }
                // A removed project's repo stops auto-pulling there once no other project names it.
                let removed_repo = match &entity {
                    Entity::Removed(r) if r.entity == agent_proto::EntityKind::Project => project_repo(c, machine_id, r.id.as_str())?,
                    _ => None,
                };
                let private_to = private_of(c, machine_id, &entity)?;
                c.execute(
                    "INSERT INTO agent_entities (owner_id, machine_id, kind, id, thread, scope, seq, cursor, json, private_to, cut_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (machine_id, kind, id) DO UPDATE SET thread = excluded.thread, scope = excluded.scope, seq = excluded.seq, \
                     cursor = excluded.cursor, json = excluded.json, private_to = excluded.private_to, cut_at = excluded.cut_at",
                    params![owner_id, machine_id, kind_str(&s.entity), s.entity.id(), s.entity.thread().map(|t| t.as_str()), scope, s.seq as i64, cursor as i64, json, private_to, long_output(&entity).map(|_| now + CUT_AFTER_MS)],
                )?;
                // An agent delegated to, or a fork, is its root's bot turn's too (`bots::lower::turn_of`).
                if turns
                    && let Entity::Thread(t) = &entity
                    && let Some(l) = &t.lineage
                    && l.root != t.id
                {
                    crate::bots::lower::follows_root(c, t.id.as_str(), l.root.as_str())?;
                }
                if let Some(gone) = removed_repo
                    && !project_repos(c, machine_id)?.contains(&gone)
                {
                    c.execute("DELETE FROM agent_repo_grants WHERE machine_id = ? AND repo_owner = ? AND repo_name = ?", [machine_id, gone.owner.as_str(), gone.repo.as_str()])?;
                }
                changed.push(Mirrored { cursor, machine: MachineId(machine_id.into()), entity, private_to });
            }
        }
        c.execute(
            "UPDATE agent_machines SET seq = CASE WHEN seq < ? THEN ? ELSE seq END, last_seen = ?, records = ?, size = ? WHERE id = ?",
            params![ack as i64, ack as i64, now, records.max(0), size.max(0), machine_id],
        )?;
        Ok(Some(Mirroring { ack, changed, refused, automated }))
    })
}

/// How long the mirror keeps all of a step's output. The machine keeps it for good.
pub const CUT_AFTER_MS: i64 = 30 * 86_400_000;
/// What stays of it then: its end, this many characters.
const CUT_TO: usize = 2_000;
/// Output shorter than this (in bytes) is never cut.
const CUT_FROM: usize = 4 << 10;
/// Records one write looks at.
const CUT_BATCH: i64 = 100;

/// A finished step's output, when it's long enough to cut.
fn long_output(entity: &Entity) -> Option<&str> {
    use agent_proto::{NodeBody, NodeStatus};
    match entity {
        Entity::Node(n) if !matches!(n.status, NodeStatus::Running | NodeStatus::Waiting) => match &n.body {
            NodeBody::Tool(t) => t.output.as_deref().filter(|o| o.len() > CUT_FROM),
            _ => None,
        },
        _ => None,
    }
}

/// Cuts a batch of the outputs that are due to their end; whether there may be more. The record
/// keeps its `seq` and cursor: it isn't a change, so no client is told and the machine isn't asked
/// for it again.
pub fn cut_old_output(db: &code_sql::Db, now: i64) -> code_sql::Result<bool> {
    db.write(|c| {
        let due: Vec<(String, String, i64, String)> = c.query(
            "SELECT machine_id, id, cut_at, json FROM agent_entities WHERE kind = 'node' AND cut_at IS NOT NULL AND cut_at <= ? ORDER BY cut_at LIMIT ?",
            params![now, CUT_BATCH],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let mut freed: std::collections::BTreeMap<&str, i64> = Default::default();
        for (machine, id, cut_at, json) in &due {
            let mut entity = serde_json::from_str::<Entity>(json).ok();
            let Some((output, Entity::Node(n))) = entity.as_ref().and_then(|e| Some((long_output(e)?.to_string(), e))) else {
                c.execute("UPDATE agent_entities SET cut_at = NULL WHERE machine_id = ? AND kind = 'node' AND id = ?", [machine, id])?;
                continue;
            };
            // From before the column: its time is the step's own.
            let ends = i64::try_from(n.completed_at.unwrap_or(n.started_at)).unwrap_or(now).min(now) + CUT_AFTER_MS;
            if *cut_at == 0 && ends > now {
                c.execute("UPDATE agent_entities SET cut_at = ? WHERE machine_id = ? AND kind = 'node' AND id = ?", params![ends, machine, id])?;
                continue;
            }
            let from = output.char_indices().rev().nth(CUT_TO - 1).map_or(0, |(i, _)| i);
            if let Some(Entity::Node(n)) = &mut entity
                && let agent_proto::NodeBody::Tool(t) = &mut n.body
            {
                t.output = Some(format!("… [{from} bytes cut after 30 days: the machine has all of it] …\n{}", &output[from..]));
            }
            let short = serde_json::to_string(&entity).unwrap_or_default();
            *freed.entry(machine).or_default() += json.chars().count() as i64 - short.chars().count() as i64;
            c.execute("UPDATE agent_entities SET json = ?, cut_at = NULL WHERE machine_id = ? AND kind = 'node' AND id = ?", [&short, machine, id])?;
        }
        for (machine, freed) in freed {
            c.execute("UPDATE agent_machines SET size = CASE WHEN size > ? THEN size - ? ELSE 0 END WHERE id = ?", params![freed, freed, machine])?;
        }
        Ok(due.len() as i64 == CUT_BATCH)
    })
}

/// The person a record is private to (docs/code/bots.md, "Agents a bot starts"): a thread's own
/// `private_to`, and for anything in a thread, its thread's.
fn private_of(c: &code_sql::Conn<'_>, machine_id: &str, entity: &Entity) -> code_sql::Result<Option<String>> {
    if let Entity::Thread(t) = entity {
        return Ok(t.private_to.clone());
    }
    let (kind, id) = match (entity, entity.thread()) {
        (Entity::Removed(r), _) if r.entity == agent_proto::EntityKind::Thread => ("thread", r.id.clone()),
        (_, Some(t)) => ("thread", t.as_str().to_string()),
        _ => return Ok(None),
    };
    Ok(c.query_row("SELECT private_to FROM agent_entities WHERE machine_id = ? AND kind = ? AND id = ?", [machine_id, kind, id.as_str()], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .flatten())
}

fn mirrored_row(r: &Row<'_>) -> code_sql::Result<Option<Mirrored>> {
    let machine: String = r.get(0)?;
    let cursor: i64 = r.get(1)?;
    let json: String = r.get(2)?;
    let private_to: Option<String> = r.get(3)?;
    // A record this relay can't read (written by a newer version) is skipped, not fatal.
    Ok(serde_json::from_str::<Entity>(&json).ok().map(|entity| Mirrored { cursor: cursor.max(0) as u64, machine: MachineId(machine), entity, private_to }))
}

/// Which records a client wants: always the shell; detail only for these threads. Never a
/// thread private to someone else, or what's in it.
pub struct Filter {
    pub threads: Vec<String>,
    /// Who's reading: a person's (or a token's) owner id, or `None` for the operator, who sees
    /// every record.
    pub viewer: Option<String>,
}

impl Filter {
    pub fn wants(&self, m: &Mirrored) -> bool {
        if !self.sees(m.private_to.as_deref()) {
            return false;
        }
        match m.entity.scope() {
            Scope::Shell => true,
            Scope::Detail => m.entity.thread().is_some_and(|t| self.threads.iter().any(|x| x == t.as_str())),
        }
    }

    /// May the viewer see a record private to `to`?
    pub fn sees(&self, to: Option<&str>) -> bool {
        match (to, &self.viewer) {
            (None, _) | (_, None) => true,
            (Some(to), Some(me)) => to == me,
        }
    }

    fn sql(&self) -> (String, Vec<code_sql::Value>) {
        let (private, mut params) = match &self.viewer {
            None => ("1 = 1".to_string(), Vec::new()),
            Some(me) => ("(private_to IS NULL OR private_to = ?)".to_string(), vec![code_sql::Value::Text(me.clone())]),
        };
        if self.threads.is_empty() {
            return (format!("scope = 'shell' AND {private}"), params);
        }
        let marks = vec!["?"; self.threads.len()].join(", ");
        params.extend(self.threads.iter().map(|t| code_sql::Value::Text(t.clone())));
        (format!("{private} AND (scope = 'shell' OR thread IN ({marks}))"), params)
    }
}

/// The current records (no tombstones) an owner's client sees.
pub fn snapshot(db: &code_sql::Db, owner_id: &str, filter: &Filter) -> code_sql::Result<Vec<Mirrored>> {
    let (cond, extra) = filter.sql();
    let mut params = vec![code_sql::Value::Text(owner_id.into())];
    params.extend(extra);
    let rows = db.query(&format!("SELECT machine_id, cursor, json, private_to FROM agent_entities WHERE owner_id = ? AND {cond} ORDER BY cursor"), params, mirrored_row)?;
    Ok(rows.into_iter().flatten().filter(|m| !matches!(m.entity, Entity::Removed(_))).collect())
}

/// Records (tombstones too) changed after `cursor`, a page at a time, oldest first.
pub fn entities_after(db: &code_sql::Db, owner_id: &str, cursor: u64, filter: &Filter) -> code_sql::Result<(Vec<Mirrored>, Option<u64>)> {
    let (cond, extra) = filter.sql();
    let mut params = vec![code_sql::Value::Text(owner_id.into()), code_sql::Value::Int(cursor as i64)];
    params.extend(extra);
    params.push(code_sql::Value::Int(PAGE));
    // The last cursor read, even of a row skipped as unreadable, so paging moves on.
    let rows = db.query(
        &format!("SELECT machine_id, cursor, json, private_to FROM agent_entities WHERE owner_id = ? AND cursor > ? AND {cond} ORDER BY cursor LIMIT ?"),
        params,
        |r| Ok((r.get::<_, i64>(1)?, mirrored_row(r)?)),
    )?;
    let full = rows.len() as i64 == PAGE;
    let last = rows.last().map(|(c, _)| c.max(&0).to_owned() as u64);
    Ok((rows.into_iter().filter_map(|(_, m)| m).collect(), if full { last } else { None }))
}

/// One record a machine mirrored, as the daemon last sent it (with the relay's overlay).
pub fn mirrored(db: &code_sql::Db, machine_id: &str, kind: agent_proto::EntityKind, id: &str) -> code_sql::Result<Option<Entity>> {
    let kind = kind_str_of(kind);
    let json: Option<String> =
        db.query_row("SELECT json FROM agent_entities WHERE machine_id = ? AND kind = ? AND id = ?", [machine_id, kind, id], |r| r.get(0)).optional()?;
    Ok(json.and_then(|j| serde_json::from_str(&j).ok()))
}

/// The machine of one of an owner's threads, and the thread.
pub fn thread_of(db: &code_sql::Db, owner_id: &str, thread: &str) -> code_sql::Result<Option<(String, agent_proto::Thread)>> {
    let row: Option<(String, String)> = db
        .query_row("SELECT machine_id, json FROM agent_entities WHERE owner_id = ? AND kind = 'thread' AND id = ?", [owner_id, thread], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(row.and_then(|(m, j)| match serde_json::from_str(&j) {
        Ok(Entity::Thread(t)) => Some((m, t)),
        _ => None,
    }))
}

/// Whom a thread is private to now, by its record from `machine`. Machines choose their ids, so any
/// of an owner's may say it has a thread another one has: without a `machine`, what each of them
/// says. Empty: roll has no such thread.
pub(crate) fn private_to(db: &code_sql::Db, owner_id: &str, machine: Option<&str>, thread: &str) -> code_sql::Result<Vec<Option<String>>> {
    match machine {
        Some(m) => db.query("SELECT private_to FROM agent_entities WHERE machine_id = ? AND kind = 'thread' AND id = ? AND owner_id = ?", [m, thread, owner_id], |r| r.get(0)),
        None => db.query("SELECT private_to FROM agent_entities WHERE owner_id = ? AND kind = 'thread' AND id = ?", [owner_id, thread], |r| r.get(0)),
    }
}

/// The thread one of `machine`'s terminals was opened in, if in one, or one of its requests asks in
/// (`kind`). `None`: the machine has no such record.
pub(crate) fn thread_with(db: &code_sql::Db, owner_id: &str, machine: &str, kind: agent_proto::EntityKind, id: &str) -> code_sql::Result<Option<Option<String>>> {
    db.query_row("SELECT thread FROM agent_entities WHERE machine_id = ? AND kind = ? AND id = ? AND owner_id = ?", [machine, kind_str_of(kind), id, owner_id], |r| r.get(0)).optional()
}

/// Whether a thread of the machine is starting or running, as the mirror has it. A thread that
/// only waits on its user doesn't count, nor does a parent waiting on its delegated children (the
/// children are threads of their own, running). The LIKEs only narrow what's read: a match in a
/// message's text is escaped (`\"status\"`), and every candidate is parsed.
pub fn machine_busy(db: &code_sql::Db, machine_id: &str) -> code_sql::Result<bool> {
    let rows: Vec<String> = db.query(
        "SELECT json FROM agent_entities WHERE machine_id = ? AND kind = 'thread' AND (json LIKE ? OR json LIKE ?)",
        params![machine_id, "%\"status\":\"running\"%", "%\"status\":\"starting\"%"],
        |r| r.get(0),
    )?;
    Ok(rows.iter().any(|j| {
        matches!(serde_json::from_str::<Entity>(j), Ok(Entity::Thread(t)) if matches!(t.status, agent_proto::ThreadStatus::Starting | agent_proto::ThreadStatus::Running))
    }))
}

/// Whether a terminal is open on the machine, as the mirror has it (an asleep one's is in its saved
/// memory). Candidates are narrowed as in [`machine_busy`].
pub fn terminal_open(db: &code_sql::Db, machine_id: &str) -> code_sql::Result<bool> {
    let rows: Vec<String> = db.query(
        "SELECT json FROM agent_entities WHERE machine_id = ? AND kind = 'terminal' AND json LIKE ?",
        [machine_id, "%\"status\":\"running\"%"],
        |r| r.get(0),
    )?;
    Ok(rows.iter().any(|j| matches!(serde_json::from_str::<Entity>(j), Ok(Entity::Terminal(t)) if t.status == agent_proto::TerminalStatus::Running)))
}

/// Whether an asleep machine's saved memory holds something a person would miss: a thread under way
/// or waiting on them, or an open terminal, as the mirror has them. An idle thread's session is on
/// disk. Candidates are narrowed as in [`machine_busy`].
pub fn machine_memory_matters(db: &code_sql::Db, machine_id: &str) -> code_sql::Result<bool> {
    let rows: Vec<String> = db.query(
        "SELECT json FROM agent_entities WHERE machine_id = ? AND kind IN ('thread', 'terminal') AND (json LIKE ? OR json LIKE ? OR json LIKE ?)",
        params![machine_id, "%\"status\":\"running\"%", "%\"status\":\"starting\"%", "%\"status\":\"waiting\"%"],
        |r| r.get(0),
    )?;
    Ok(rows.iter().any(|j| match serde_json::from_str::<Entity>(j) {
        Ok(Entity::Thread(t)) => t.status.is_busy(),
        Ok(Entity::Terminal(t)) => t.status == agent_proto::TerminalStatus::Running,
        _ => false,
    }))
}

fn kind_str_of(kind: agent_proto::EntityKind) -> &'static str {
    use agent_proto::EntityKind as K;
    match kind {
        K::Project => "project",
        K::Thread => "thread",
        K::Run => "run",
        K::Node => "node",
        K::Request => "request",
        K::Checkpoint => "checkpoint",
        K::Terminal => "terminal",
    }
}

// ── grants ──

/// A live grant: which machine it's for (and that machine's name and owner), the repo, push.
#[derive(Clone, Debug)]
pub struct GrantRow {
    pub machine_id: String,
    pub machine_name: String,
    pub owner_id: String,
    pub repo_id: String,
    pub push: bool,
    /// The one ref it may push to (create or update, never delete).
    pub push_ref: Option<String>,
    /// The bot whose turn asked for it (docs/code/bots.md §4.3).
    pub bot_id: Option<String>,
    /// Whose rights it stands on, checked again on every use (`agents::code::grant`): on a repo
    /// that isn't the machine's owner's, the machine's person (`own_…`); for a bot's turn, its
    /// asker; `operator` for the operator's command. `None`: the machine's owner's own repo.
    pub via: Option<String>,
}

/// Store a grant (made by the caller); expired ones go here. `push_ref` is the one ref it may
/// push; without one it only fetches.
#[allow(clippy::too_many_arguments)]
pub fn insert_grant(db: &code_sql::Db, hash: &str, machine_id: &str, repo_id: &str, push_ref: Option<&str>, expires_at: i64, bot_id: Option<&str>, via: Option<&str>) -> code_sql::Result<()> {
    let now = code_sql::now_ms();
    db.write(|c| {
        c.execute("DELETE FROM agent_grants WHERE expires_at < ?", [now])?;
        c.execute(
            "INSERT INTO agent_grants (token_hash, machine_id, repo_id, can_push, push_ref, expires_at, bot_id, via) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (token_hash) DO NOTHING",
            params![hash, machine_id, repo_id, push_ref.is_some(), push_ref, expires_at, bot_id, via],
        )?;
        Ok(())
    })
}

/// The repo a mirrored project names, if it's a project that names one.
fn project_repo(c: &Conn<'_>, machine_id: &str, project: &str) -> code_sql::Result<Option<agent_proto::RepoRef>> {
    let json: Option<String> = c.query_row("SELECT json FROM agent_entities WHERE machine_id = ? AND kind = 'project' AND id = ?", [machine_id, project], |r| r.get(0)).optional()?;
    Ok(match json.and_then(|j| serde_json::from_str(&j).ok()) {
        Some(Entity::Project(p)) => p.repo,
        _ => None,
    })
}

/// The repos the machine's mirrored projects name.
fn project_repos(c: &Conn<'_>, machine_id: &str) -> code_sql::Result<Vec<agent_proto::RepoRef>> {
    let rows: Vec<String> = c.query("SELECT json FROM agent_entities WHERE machine_id = ? AND kind = 'project'", [machine_id], |r| r.get(0))?;
    Ok(rows
        .into_iter()
        .filter_map(|j| match serde_json::from_str(&j) {
            Ok(Entity::Project(p)) => p.repo,
            _ => None,
        })
        .collect())
}

/// Record that a command someone sent granted another owner's repo (`repo_id`, named `asked`) on
/// a machine, standing on `via` (`agent_repo_grants`).
pub fn record_repo_grant(db: &code_sql::Db, machine_id: &str, repo_id: &str, asked: &agent_proto::RepoRef, via: &str) -> code_sql::Result<()> {
    let now = code_sql::now_ms();
    db.write(|c| {
        c.execute(
            "INSERT INTO agent_repo_grants (machine_id, repo_id, repo_owner, repo_name, via, at) VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (machine_id, repo_id) DO UPDATE SET repo_owner = excluded.repo_owner, repo_name = excluded.repo_name, via = excluded.via, at = excluded.at",
            params![machine_id, repo_id, asked.owner, asked.repo, via, now],
        )?;
        Ok(())
    })
}

/// Whose rights the last command that granted another owner's repo on a machine stood on, if one did.
pub fn repo_grant(db: &code_sql::Db, machine_id: &str, repo_id: &str) -> code_sql::Result<Option<String>> {
    db.query_row("SELECT via FROM agent_repo_grants WHERE machine_id = ? AND repo_id = ?", [machine_id, repo_id], |r| r.get(0)).optional()
}

/// The grant a token is, while it hasn't expired and its machine isn't revoked.
pub fn grant_by_token(db: &code_sql::Db, hash: &str) -> code_sql::Result<Option<GrantRow>> {
    db.query_row(
        "SELECT g.machine_id, m.name, m.owner_id, g.repo_id, g.push_ref, g.bot_id, g.via FROM agent_grants g JOIN agent_machines m ON m.id = g.machine_id \
         WHERE g.token_hash = ? AND g.expires_at >= ? AND m.revoked_at IS NULL",
        params![hash, code_sql::now_ms()],
        |r| {
            // A grant from before grants named their ref pushes nothing.
            let push_ref: Option<String> = r.get(4)?;
            Ok(GrantRow { machine_id: r.get(0)?, machine_name: r.get(1)?, owner_id: r.get(2)?, repo_id: r.get(3)?, push: push_ref.is_some(), push_ref, bot_id: r.get(5)?, via: r.get(6)? })
        },
    )
    .optional()
}

// ── links: what roll code knows about a thread ──

#[derive(Clone, Debug, Default)]
pub struct LinkRow {
    pub machine_id: String,
    pub thread: String,
    pub change_id: Option<String>,
    pub work_id: Option<String>,
    pub change: Option<agent_proto::ThreadChange>,
    pub work: Option<agent_proto::WorkRef>,
    pub claimant: Option<String>,
}

const LINK_COLS: &str = "machine_id, thread, change_id, work_id, change_json, work_json, claimant";

fn link_row(r: &Row<'_>) -> code_sql::Result<LinkRow> {
    Ok(LinkRow {
        machine_id: r.get(0)?,
        thread: r.get(1)?,
        change_id: r.get(2)?,
        work_id: r.get(3)?,
        change: r.get::<_, Option<String>>(4)?.and_then(|s| serde_json::from_str(&s).ok()),
        work: r.get::<_, Option<String>>(5)?.and_then(|s| serde_json::from_str(&s).ok()),
        claimant: r.get(6)?,
    })
}

/// Put what roll code knows about a thread over the daemon's record.
fn overlay(c: &Conn<'_>, machine_id: &str, t: &mut agent_proto::Thread) -> code_sql::Result<()> {
    let link = c.query_row(&format!("SELECT {LINK_COLS} FROM agent_links WHERE machine_id = ? AND thread = ?"), [machine_id, t.id.as_str()], link_row).optional()?;
    let link = link.unwrap_or_default();
    t.change = link.change.map(Box::new);
    t.work = link.work.map(Box::new);
    Ok(())
}

/// Links whose change may still move (not landed or closed), oldest first.
pub fn unsettled_links(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Vec<LinkRow>> {
    db.query(
        &format!("SELECT {LINK_COLS} FROM agent_links WHERE settled = 0 AND owner_id = ? AND change_id IS NOT NULL ORDER BY machine_id, thread LIMIT ?"),
        params![owner_id, PAGE],
        link_row,
    )
}

/// Links whose work item claim the relay keeps alive while their thread works.
pub fn claimed_links(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Vec<LinkRow>> {
    db.query(
        &format!("SELECT {LINK_COLS} FROM agent_links WHERE owner_id = ? AND claimant IS NOT NULL AND work_id IS NOT NULL ORDER BY machine_id, thread LIMIT ?"),
        params![owner_id, PAGE],
        link_row,
    )
}

/// Stop keeping a link's claim alive (the claim isn't `claimant`'s any more).
pub fn forget_claimant(db: &code_sql::Db, machine_id: &str, thread: &str, claimant: &str) -> code_sql::Result<()> {
    db.execute("UPDATE agent_links SET claimant = NULL WHERE machine_id = ? AND thread = ? AND claimant = ?", [machine_id, thread, claimant])?;
    Ok(())
}

/// Owners with a linked change that may still move, or a claim to keep alive.
pub fn following_owners(db: &code_sql::Db) -> code_sql::Result<Vec<String>> {
    db.query(
        "SELECT owner_id FROM agent_links WHERE settled = 0 AND change_id IS NOT NULL UNION SELECT owner_id FROM agent_links WHERE claimant IS NOT NULL",
        (),
        |r| r.get(0),
    )
}

/// What to change about a thread's link.
pub enum LinkUpdate<'a> {
    /// The change it was published as (a new one replaces the old), and how it is now.
    Change { id: &'a str, view: &'a agent_proto::ThreadChange },
    /// The work item it took (and who holds the claim the relay keeps alive), or none.
    Work { item: Option<&'a agent_proto::WorkRef>, claimant: Option<&'a str> },
}

/// Update a thread's link and merge it into the thread's record under a new cursor. The record
/// as streams should see it, or `None` when it didn't change (or the relay has no record of the
/// thread yet: the link is merged in when it comes).
pub fn update_link(db: &code_sql::Db, owner_id: &str, machine_id: &str, thread: &str, update: LinkUpdate<'_>) -> code_sql::Result<Option<Mirrored>> {
    let (sql, value, extra) = match &update {
        LinkUpdate::Change { id, view } => (
            "UPDATE agent_links SET change_id = ?, change_json = ?, settled = ? WHERE machine_id = ? AND thread = ?",
            Some(id.to_string()),
            (Some(serde_json::to_string(view).unwrap_or_default()), view.status.is_settled()),
        ),
        LinkUpdate::Work { item, .. } => (
            "UPDATE agent_links SET work_id = ?, work_json = ?, claimant = ? WHERE machine_id = ? AND thread = ?",
            item.map(|w| w.id.clone()),
            (item.map(|w| serde_json::to_string(w).unwrap_or_default()), false),
        ),
    };
    db.write(|c| {
        if !live(c, owner_id, machine_id)? {
            return Ok(None);
        }
        c.wake("roll_agent_links");
        c.execute("INSERT INTO agent_links (owner_id, machine_id, thread) VALUES (?, ?, ?) ON CONFLICT (machine_id, thread) DO NOTHING", [owner_id, machine_id, thread])?;
        match update {
            LinkUpdate::Change { .. } => c.execute(sql, params![value, extra.0, extra.1, machine_id, thread])?,
            LinkUpdate::Work { claimant, .. } => c.execute(sql, params![value, extra.0, claimant, machine_id, thread])?,
        };
        let json: Option<String> =
            c.query_row("SELECT json FROM agent_entities WHERE machine_id = ? AND kind = 'thread' AND id = ?", [machine_id, thread], |r| r.get(0)).optional()?;
        let Some(Ok(Entity::Thread(mut t))) = json.as_deref().map(serde_json::from_str::<Entity>) else { return Ok(None) };
        let private_to = t.private_to.clone();
        overlay(c, machine_id, &mut t)?;
        let entity = Entity::Thread(t);
        let merged = serde_json::to_string(&entity).unwrap_or_default();
        if json.as_deref() == Some(merged.as_str()) {
            return Ok(None);
        }
        let cursor = take_cursors(c, owner_id, 1)?;
        c.execute(
            "UPDATE agent_entities SET cursor = ?, json = ? WHERE machine_id = ? AND kind = 'thread' AND id = ?",
            params![cursor as i64, merged, machine_id, thread],
        )?;
        Ok(Some(Mirrored { cursor, machine: MachineId(machine_id.into()), entity, private_to }))
    })
}
