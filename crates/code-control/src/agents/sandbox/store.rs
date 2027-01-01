//! Sandboxes in control.db: one row per sandbox (what the owner asked for, what the backend last
//! said, what's sealed until the backend has it) and what it was charged per month. A change that
//! the canvas shows also rewrites the machine's `sandbox` column under a new owner cursor, in the
//! same transaction, so the `machine` event and the record never disagree.

use super::{Desired, HourlyCost, PlanLimit, SandboxRates, Size, Tier};
use crate::pricing::{Amount, Markup};
use crate::agents::store::{self as machines, MachineRow};
use agent_proto::{SandboxInfo, SandboxStatus, StopReason};
use code_sql::{Conn, OptionalExtension, Row, params};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS agent_sandboxes (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    machine_id TEXT NOT NULL,
    name TEXT NOT NULL,
    -- machines | docker | fargate (the one it was made on)
    backend TEXT NOT NULL,
    -- The backend's id (a machine's id, a container's name) once it made one.
    backend_id TEXT,
    size TEXT NOT NULL,
    cpu INTEGER NOT NULL,
    memory_gb INTEGER NOT NULL,
    disk_gb INTEGER NOT NULL,
    -- What its provider charges an hour running and stopped (nano-dollars) and roll's markup (%),
    -- as of the last look: the time to the next look is charged at these. NULL until the first
    -- look of a sandbox from before prices followed the provider.
    running_cost_nanos INTEGER,
    stopped_cost_nanos INTEGER,
    markup_percent INTEGER,
    -- creating | starting | running | stopped | failed | deleting (agent_proto::SandboxStatus)
    status TEXT NOT NULL,
    -- running | stopped | asleep | deleted: what the owner asked for (asleep: the reconciler
    -- stopped it while idle).
    desired TEXT NOT NULL,
    -- The machine token and the owner's env, sealed (ROLL_SECRET_KEY) until the backend has them.
    sealed TEXT,
    error TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    -- Time is metered up to here; set while the sandbox runs or is stopped (asleep).
    metered_at INTEGER,
    deleted_at INTEGER,
    -- When its machine last did something (a thread running, a command, terminal traffic, a
    -- wake): it sleeps a window after.
    last_active_at INTEGER,
    -- Who copied a roll secrets environment's values into its env (roll secrets' maker:
    -- usr_…, token:…, operator); NULL without one.
    secrets_by TEXT,
    -- Where they came from, never the values: {"project", "environment", "keys"} (JSON). Before
    -- each start roll secrets is asked whether secrets_by still may reveal it.
    secrets_from TEXT,
    -- Why the copied values were taken out of it (secrets_by may no longer reveal them).
    secrets_dropped TEXT,
    -- Which copied variables it last started without, as they don't resolve for secrets_by, and
    -- why (names only); NULL while they all do.
    secrets_unset TEXT,
    -- shared | vm: what its size runs as (NULL: shared, from before tiers).
    tier TEXT,
    -- The billing account its machine is in on roll's machines (org_…, usr_…, roll), as last
    -- made or moved; NULL until then (or from before accounts: the next look moves it).
    account TEXT,
    -- The workspace project it was made for (prj_…): its namespace pays while it's there.
    project TEXT,
    -- The plan limit that refused its last create, start or move, with its error (JSON:
    -- {code, limit, account, retry_after}).
    plan_limit TEXT,
    -- Last image reported by the backend. NULL until first observed.
    image TEXT,
    -- Digest requested while pending. Retained on fallback until a successful boot or retry.
    image_target TEXT,
    -- 1: its backend may still hold names an older roll let into its env that make programs load
    -- code (agent_proto::SANDBOX_ENV_INJECTION): its next start takes them out, then it's 0. Set
    -- once for sandboxes whose copied secrets named one (db.rs, `agent_sandboxes_env_scrub`).
    env_scrub INTEGER NOT NULL DEFAULT 0,
    -- The sandbox (sbx_…) it was made as a copy of.
    copy_of TEXT,
    -- How large its disk gets by itself, as its backend last said (disk_gb is what it is now).
    -- NULL where it can't change.
    disk_max_gb INTEGER,
    -- Ports anyone with their address may open (a JSON array; `ports.rs`). NULL: none.
    public_ports TEXT,
    -- Its backend was asked to make it, and may still be at it, until then ([`being_made`]).
    being_made_until INTEGER
);
CREATE INDEX IF NOT EXISTS agent_sandboxes_owner ON agent_sandboxes (owner_id, deleted_at);
CREATE INDEX IF NOT EXISTS agent_sandboxes_machine ON agent_sandboxes (machine_id);
CREATE TABLE IF NOT EXISTS agent_sandbox_usage (
    sandbox_id TEXT NOT NULL,
    -- YYYY-MM (UTC)
    month TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    size TEXT NOT NULL,
    running_ms INTEGER NOT NULL,
    stopped_ms INTEGER NOT NULL DEFAULT 0,
    -- What the provider charged roll and what roll charges, in nano-dollars, each look's time at
    -- the rate of that look. cost_nanos is NULL for a month part of which was charged at roll's
    -- own price list, from before prices followed the provider (its cost isn't known).
    cost_nanos INTEGER,
    price_nanos INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (sandbox_id, month)
);
CREATE INDEX IF NOT EXISTS agent_sandbox_usage_owner ON agent_sandbox_usage (owner_id, month);
"#;

#[derive(Clone, Debug)]
pub struct SandboxRow {
    pub id: String,
    pub owner_id: String,
    pub machine_id: String,
    pub name: String,
    pub backend: String,
    pub backend_id: Option<String>,
    pub image: Option<String>,
    pub image_target: Option<String>,
    /// Its backend may still hold names that make programs load code: the next start takes them
    /// out (`EnvChange::scrub`), and only then is this cleared ([`env_scrubbed`]).
    pub env_scrub: bool,
    pub size: Size,
    /// What it's charged an hour, as of the last look.
    pub rates: Option<SandboxRates>,
    pub status: SandboxStatus,
    pub desired: Desired,
    pub sealed: Option<String>,
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub metered_at: Option<i64>,
    pub deleted_at: Option<i64>,
    pub last_active_at: Option<i64>,
    pub secrets_by: Option<String>,
    pub secrets_from: Option<SecretsFrom>,
    pub secrets_dropped: Option<String>,
    pub secrets_unset: Option<String>,
    /// The billing account its machine is in (roll's machines), as last made or moved.
    pub account: Option<String>,
    /// The workspace project it was made for.
    pub project: Option<String>,
    /// The plan limit behind `error`, when it was one.
    pub plan_limit: Option<PlanLimit>,
    /// The sandbox it was made as a copy of.
    pub copy_of: Option<String>,
    /// How large its disk gets by itself (`size.disk_gb` is what it is now); `None`: it can't change.
    pub disk_max_gb: Option<u32>,
    /// Ports anyone with their address may open.
    pub public_ports: Vec<u16>,
    /// Minutes with nothing going on after which it goes to sleep; `None`: the server's.
    pub idle_minutes: Option<u32>,
}

/// The roll secrets environment a sandbox's env has values of, and which of its variables they
/// are (names only).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SecretsFrom {
    pub project: String,
    pub environment: String,
    pub keys: Vec<String>,
}

impl SandboxRow {
    /// A failed pull clears image_pending and restores the old image in the same fleet
    /// transaction as image_failed. This survives restarts and gaps in the tenant event feed.
    pub fn observe_image(&mut self, image: super::BackendImage) {
        if image.pending {
            self.image_target = Some(image.name.clone());
        } else if self.image_target.as_ref() == Some(&image.name) {
            self.image_target = None;
        }
        self.image = Some(image.name);
    }

    pub fn image_pending(&self) -> bool {
        self.image_target.is_some() && self.image_target == self.image
    }

    pub fn update_available(&self, backend: &dyn super::SandboxBackend) -> bool {
        self.backend == backend.name() && self.image.as_deref().zip(backend.image()).is_some_and(|(image, current)| image != current)
    }

    pub fn spec(&self) -> super::SandboxSpec {
        super::SandboxSpec { id: self.id.clone(), name: self.name.clone(), size: self.size.clone(), env: Default::default(), account: self.account.clone().unwrap_or_default(), copy_of: None, unset: Vec::new() }
    }

    pub fn info(&self) -> SandboxInfo {
        SandboxInfo {
            local: self.backend == "docker",
            size: self.size.name.clone(),
            tier: self.size.tier,
            status: self.status,
            hourly: self.rates.map(|r| r.info()),
            stopped_reason: self.stopped_reason(),
            disk: self.disk_max_gb.map(|max_gb| super::Disk { gb: self.size.disk_gb, max_gb }),
            // Where it opens is this server's to say, as it answers (`Code::machine_json`).
            preview: None,
            public_ports: self.public_ports.clone(),
        }
    }

    /// Why it's stopped, when it is: asleep, or the owner's stop.
    pub fn stopped_reason(&self) -> Option<StopReason> {
        match (self.status, self.desired) {
            (SandboxStatus::Stopped, Desired::Asleep) => Some(StopReason::Idle),
            (SandboxStatus::Stopped, Desired::Stopped) => Some(StopReason::Owner),
            _ => None,
        }
    }
}

const COLS: &str = "id, owner_id, machine_id, name, backend, backend_id, size, cpu, memory_gb, disk_gb, status, desired, sealed, error, \
                    created_at, updated_at, metered_at, deleted_at, last_active_at, secrets_by, secrets_from, secrets_dropped, secrets_unset, \
                    running_cost_nanos, stopped_cost_nanos, markup_percent, tier, account, project, plan_limit, image, image_target, env_scrub, copy_of, disk_max_gb, public_ports, idle_minutes";

pub(crate) fn status_str(s: SandboxStatus) -> &'static str {
    match s {
        SandboxStatus::Creating => "creating",
        SandboxStatus::Starting => "starting",
        SandboxStatus::Running => "running",
        SandboxStatus::Stopped => "stopped",
        SandboxStatus::Failed => "failed",
        SandboxStatus::Deleting => "deleting",
    }
}

fn parse_status(s: &str) -> SandboxStatus {
    match s {
        "creating" => SandboxStatus::Creating,
        "starting" => SandboxStatus::Starting,
        "running" => SandboxStatus::Running,
        "stopped" => SandboxStatus::Stopped,
        "deleting" => SandboxStatus::Deleting,
        _ => SandboxStatus::Failed,
    }
}

fn row(r: &Row<'_>) -> code_sql::Result<SandboxRow> {
    let u = |i: usize| -> code_sql::Result<u32> { Ok(r.get::<_, i64>(i)?.clamp(0, u32::MAX as i64) as u32) };
    Ok(SandboxRow {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        machine_id: r.get(2)?,
        name: r.get(3)?,
        backend: r.get(4)?,
        backend_id: r.get(5)?,
        size: Size { tier: if r.get::<_, Option<String>>(26)?.as_deref() == Some("vm") { Tier::Vm } else { Tier::Shared }, ..Size::new(&r.get::<_, String>(6)?, u(7)?, u(8)?, u(9)?) },
        status: parse_status(&r.get::<_, String>(10)?),
        desired: Desired::parse(&r.get::<_, String>(11)?),
        sealed: r.get(12)?,
        error: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
        metered_at: r.get(16)?,
        deleted_at: r.get(17)?,
        last_active_at: r.get(18)?,
        secrets_by: r.get(19)?,
        secrets_from: r.get::<_, Option<String>>(20)?.and_then(|j| serde_json::from_str(&j).ok()),
        secrets_dropped: r.get(21)?,
        secrets_unset: r.get(22)?,
        rates: match (r.get::<_, Option<i64>>(23)?, r.get::<_, Option<i64>>(24)?, r.get::<_, Option<i64>>(25)?) {
            (Some(running), Some(stopped), Some(markup)) => Some(SandboxRates { cost: HourlyCost { running, stopped }, markup: Markup(markup.clamp(0, u32::MAX as i64) as u32) }),
            _ => None,
        },
        image: r.get(30)?,
        image_target: r.get(31)?,
        env_scrub: r.get::<_, i64>(32)? != 0,
        copy_of: r.get(33)?,
        disk_max_gb: r.get::<_, Option<i64>>(34)?.and_then(|n| u32::try_from(n).ok()),
        public_ports: r.get::<_, Option<String>>(35)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
        idle_minutes: r.get::<_, Option<i64>>(36)?.and_then(|n| u32::try_from(n).ok()),
        account: r.get(27)?,
        project: r.get(28)?,
        plan_limit: r.get::<_, Option<String>>(29)?.and_then(|j| serde_json::from_str(&j).ok()),
    })
}

fn get(c: &Conn<'_>, id: &str) -> code_sql::Result<Option<SandboxRow>> {
    c.query_row(&format!("SELECT {COLS} FROM agent_sandboxes WHERE id = ?"), [id], row).optional()
}

pub fn sandbox(db: &code_sql::Db, id: &str) -> code_sql::Result<Option<SandboxRow>> {
    db.query_row(&format!("SELECT {COLS} FROM agent_sandboxes WHERE id = ?"), [id], row).optional()
}

/// Its backend is asked to make it from `now` on, and nobody else may before `until`: false if somebody did already, or it's made.
/// (By the database's clock: two nodes may ask.)
pub fn make(db: &code_sql::Db, id: &str, now: i64, until: i64) -> code_sql::Result<bool> {
    let one = "UPDATE agent_sandboxes SET being_made_until = ? WHERE id = ? AND backend_id IS NULL AND deleted_at IS NULL AND (being_made_until IS NULL OR being_made_until <= ?)";
    Ok(db.execute(one, params![until, id, now])? == 1)
}

/// Its backend is still at it.
pub fn making(db: &code_sql::Db, id: &str, until: i64) -> code_sql::Result<()> {
    db.execute("UPDATE agent_sandboxes SET being_made_until = ? WHERE id = ? AND being_made_until IS NOT NULL", params![until, id]).map(drop)
}

/// Its backend answered: the backend's id for it, if it made it. That has its secrets now.
pub fn made(db: &code_sql::Db, id: &str, backend_id: Option<&str>) -> code_sql::Result<()> {
    db.execute("UPDATE agent_sandboxes SET being_made_until = NULL, backend_id = COALESCE(backend_id, ?), sealed = CASE WHEN ? THEN NULL ELSE sealed END WHERE id = ?", params![backend_id, backend_id.is_some(), id]).map(drop)
}

/// Whether its backend may still be making it.
pub fn being_made(db: &code_sql::Db, id: &str) -> code_sql::Result<bool> {
    let now = db.now_ms()?;
    Ok(db.query_row("SELECT 1 FROM agent_sandboxes WHERE id = ? AND backend_id IS NULL AND being_made_until > ?", params![id, now], |r| r.get::<_, i64>(0)).optional()?.is_some())
}

/// An owner's sandboxes that aren't deleted yet, oldest first.
pub fn live(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Vec<SandboxRow>> {
    db.query(&format!("SELECT {COLS} FROM agent_sandboxes WHERE owner_id = ? AND deleted_at IS NULL ORDER BY created_at, id"), [owner_id], row)
}

pub fn live_count(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<i64> {
    db.query_row("SELECT COUNT(*) FROM agent_sandboxes WHERE owner_id = ? AND deleted_at IS NULL", [owner_id], |r| r.get(0))
}

/// Sandboxes that aren't deleted and still hold values copied from roll secrets' `project` (roll
/// secrets' reach lists them). Names and where they came from only.
pub fn holding_secrets_of(db: &code_sql::Db, project: &str) -> code_sql::Result<Vec<SandboxRow>> {
    let rows = db.query(&format!("SELECT {COLS} FROM agent_sandboxes WHERE deleted_at IS NULL AND secrets_from IS NOT NULL AND secrets_dropped IS NULL ORDER BY created_at, id"), (), row)?;
    Ok(rows.into_iter().filter(|r| r.secrets_from.as_ref().is_some_and(|f| f.project == project)).collect())
}

/// Sandboxes asked to run that still hold values copied from roll secrets (their copier's say
/// is checked when one is offboarded).
pub fn running_with_copies(db: &code_sql::Db) -> code_sql::Result<Vec<SandboxRow>> {
    db.query(&format!("SELECT {COLS} FROM agent_sandboxes WHERE secrets_by IS NOT NULL AND secrets_dropped IS NULL AND deleted_at IS NULL AND desired = 'running' ORDER BY created_at, id"), (), row)
}

/// Owners with a sandbox that isn't deleted (a single node resumes their reconcilers at start).
pub fn owners_with_live(db: &code_sql::Db) -> code_sql::Result<Vec<String>> {
    db.query("SELECT DISTINCT owner_id FROM agent_sandboxes WHERE deleted_at IS NULL", (), |r| r.get(0))
}

/// Owners with a sandbox that isn't deleted made for workspace project `project`.
pub fn owners_on_project(db: &code_sql::Db, project: &str) -> code_sql::Result<Vec<String>> {
    db.query("SELECT DISTINCT owner_id FROM agent_sandboxes WHERE deleted_at IS NULL AND project = ?", [project], |r| r.get(0))
}

/// Its machine is in `account` now (made or moved there).
pub fn set_account(db: &code_sql::Db, id: &str, account: &str) -> code_sql::Result<()> {
    db.execute("UPDATE agent_sandboxes SET account = ? WHERE id = ?", [account, id])?;
    Ok(())
}

/// Record acceptance before starting the machine. A boot can fail before the next look.
pub fn set_image(db: &code_sql::Db, s: &SandboxRow) -> code_sql::Result<Option<MachineRow>> {
    db.write(|c| {
        c.execute("UPDATE agent_sandboxes SET image = ?, image_target = ?, updated_at = ? WHERE id = ?", params![s.image, s.image_target, code_sql::now_ms(), s.id])?;
        let Some(row) = get(c, &s.id)? else { return Ok(None) };
        sync_machine(c, &row)
    })
}

/// Record a disk its owner just changed.
pub fn set_disk(db: &code_sql::Db, id: &str, disk: super::Disk) -> code_sql::Result<Option<MachineRow>> {
    db.write(|c| {
        c.execute("UPDATE agent_sandboxes SET disk_gb = ?, disk_max_gb = ?, updated_at = ? WHERE id = ?", params![disk.gb as i64, disk.max_gb as i64, code_sql::now_ms(), id])?;
        let Some(row) = get(c, id)? else { return Ok(None) };
        sync_machine(c, &row)
    })
}

/// Whether a set of ports changed ([`set_public_port`]).
pub enum Shared {
    Changed(Option<Box<MachineRow>>),
    Same,
    /// It shares as many as it may.
    TooMany,
}

/// Let anyone with its address open `port`, or only the owner's people again.
pub fn set_public_port(db: &code_sql::Db, id: &str, port: u16, public: bool, max: usize) -> code_sql::Result<Shared> {
    db.write(|c| {
        let Some(mut row) = get(c, id)? else { return Ok(Shared::Same) };
        if row.public_ports.contains(&port) == public {
            return Ok(Shared::Same);
        }
        if public && row.public_ports.len() >= max {
            return Ok(Shared::TooMany);
        }
        row.public_ports.retain(|p| *p != port);
        if public {
            row.public_ports.push(port);
            row.public_ports.sort_unstable();
        }
        let ports = serde_json::to_string(&row.public_ports).unwrap_or_default();
        c.execute("UPDATE agent_sandboxes SET public_ports = ?, updated_at = ? WHERE id = ?", params![ports, code_sql::now_ms(), id])?;
        Ok(Shared::Changed(sync_machine(c, &row)?.map(Box::new)))
    })
}

/// Point the machine's `sandbox` column at the sandbox's state under a new cursor.
fn sync_machine(c: &Conn<'_>, s: &SandboxRow) -> code_sql::Result<Option<MachineRow>> {
    let cursor = machines::take_cursors(c, &s.owner_id, 1)?;
    let info = serde_json::to_string(&s.info()).unwrap_or_default();
    let n = c.execute("UPDATE agent_machines SET sandbox = ?, cursor = ? WHERE id = ? AND revoked_at IS NULL", params![info, cursor as i64, s.machine_id])?;
    if n == 0 {
        return Ok(None);
    }
    machines::machine_on(c, &s.machine_id)
}

pub enum Created {
    Ok(Box<SandboxRow>, Box<MachineRow>),
    /// The owner has as many sandboxes as it may.
    TooMany,
    /// The owner has as many machines as it may.
    TooManyMachines,
}

pub struct NewSandbox<'a> {
    pub id: &'a str,
    pub owner_id: &'a str,
    pub machine_id: &'a str,
    pub name: &'a str,
    pub backend: &'a str,
    pub size: &'a Size,
    pub rates: SandboxRates,
    pub token_hash: &'a str,
    pub sealed: &'a str,
    pub max: u32,
    pub secrets_by: Option<&'a str>,
    pub secrets_from: Option<&'a SecretsFrom>,
    pub project: Option<&'a str>,
    pub copy_of: Option<&'a str>,
    /// A bot's turn's own name for it ([`by_nonce`]), never shown.
    pub nonce: Option<&'a str>,
    pub idle_minutes: Option<u32>,
}

/// The live sandbox of `owner_id` made with `nonce` (a bot's turn that asked for it before a crash).
pub fn by_nonce(db: &code_sql::Db, owner_id: &str, nonce: &str) -> code_sql::Result<Option<(String, String)>> {
    db.read(|c| c.query_row("SELECT id, machine_id FROM agent_sandboxes WHERE owner_id = ? AND nonce = ? AND deleted_at IS NULL", [owner_id, nonce], |r| Ok((r.get(0)?, r.get(1)?))).optional())
}

/// Its backend took out the names that make programs load code ([`SandboxRow::env_scrub`]): and
/// they're no longer among its copied variables, so no later start unsets them again (each such
/// start drops a sleeping machine's memory checkpoint).
pub fn env_scrubbed(db: &code_sql::Db, id: &str) -> code_sql::Result<()> {
    db.write(|c| {
        let from: Option<String> = c.query_row("SELECT secrets_from FROM agent_sandboxes WHERE id = ?", [id], |r| r.get(0)).optional()?.flatten();
        let kept = from.and_then(|j| serde_json::from_str::<SecretsFrom>(&j).ok()).map(|mut f| {
            f.keys.retain(|k| !agent_proto::sandbox_env_injects(k));
            serde_json::to_string(&f).unwrap_or_default()
        });
        c.execute("UPDATE agent_sandboxes SET env_scrub = 0, secrets_from = COALESCE(?, secrets_from) WHERE id = ?", params![kept, id]).map(drop)
    })
}

/// A sandbox and its machine, at once.
pub fn create(db: &code_sql::Db, n: &NewSandbox<'_>) -> code_sql::Result<Created> {
    let now = code_sql::now_ms();
    db.write(|c| {
        let count: i64 = c.query_row("SELECT COUNT(*) FROM agent_sandboxes WHERE owner_id = ? AND deleted_at IS NULL", [n.owner_id], |r| r.get(0))?;
        if count >= n.max as i64 {
            return Ok(Created::TooMany);
        }
        if machines::insert_machine(c, n.machine_id, n.owner_id, n.name, n.token_hash, now)?.is_none() {
            return Ok(Created::TooManyMachines);
        }
        c.execute(
            &format!("INSERT INTO agent_sandboxes ({COLS}) VALUES (?, ?, ?, ?, ?, NULL, ?, ?, ?, ?, 'creating', 'running', ?, NULL, ?, ?, NULL, NULL, ?, ?, ?, NULL, NULL, ?, ?, ?, ?, NULL, ?, NULL, NULL, NULL, 0, ?, NULL, NULL, ?)"),
            params![
                n.id,
                n.owner_id,
                n.machine_id,
                n.name,
                n.backend,
                n.size.name.as_str(),
                n.size.cpu as i64,
                n.size.memory_gb as i64,
                n.size.disk_gb as i64,
                n.sealed,
                now,
                now,
                now,
                n.secrets_by,
                n.secrets_from.map(|f| serde_json::to_string(f).unwrap_or_default()),
                n.rates.cost.running,
                n.rates.cost.stopped,
                n.rates.markup.0 as i64,
                n.size.tier.as_str(),
                n.project,
                n.copy_of,
                n.idle_minutes.map(i64::from)
            ],
        )?;
        if let Some(nonce) = n.nonce {
            c.execute("UPDATE agent_sandboxes SET nonce = ? WHERE id = ?", [nonce, n.id])?;
        }
        let s = get(c, n.id)?.expect("just inserted");
        let m = sync_machine(c, &s)?.expect("just inserted");
        Ok(Created::Ok(Box::new(s), Box::new(m)))
    })
}

/// Charge `[from, to)` to the sandbox's months as what the last look found it doing (running, or
/// stopped: the provider's charge for its disk), at the rates of that look (`now`'s for a sandbox
/// that had none; with neither, nothing). Only once its daemon has connected: a sandbox that never reached roll was of no
/// use, so it isn't billed (the caller still moves `metered_at` on, so the wait isn't billed when
/// it connects later).
fn meter(c: &Conn<'_>, s: &SandboxRow, now: Option<SandboxRates>, from: i64, to: i64) -> code_sql::Result<()> {
    let Some(rates) = s.rates.or(now) else { return Ok(()) };
    let (rate, running) = match s.status {
        SandboxStatus::Running => (rates.running(), true),
        SandboxStatus::Stopped => (rates.stopped(), false),
        _ => return Ok(()),
    };
    let connected = c.query_row("SELECT 1 FROM agent_machines WHERE id = ? AND last_seen IS NOT NULL", [&s.machine_id], |_| Ok(())).optional()?.is_some();
    if !connected {
        return Ok(());
    }
    for (month, ms) in super::split_by_month(from, to) {
        let Amount { cost, price } = rate.over(ms);
        let (running_ms, stopped_ms) = if running { (ms, 0) } else { (0, ms) };
        c.execute(
            "INSERT INTO agent_sandbox_usage (sandbox_id, month, owner_id, size, running_ms, stopped_ms, cost_nanos, price_nanos) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (sandbox_id, month) DO UPDATE SET running_ms = agent_sandbox_usage.running_ms + excluded.running_ms, \
             stopped_ms = agent_sandbox_usage.stopped_ms + excluded.stopped_ms, cost_nanos = agent_sandbox_usage.cost_nanos + excluded.cost_nanos, \
             price_nanos = agent_sandbox_usage.price_nanos + excluded.price_nanos",
            params![s.id, month, s.owner_id, s.size.name.as_str(), running_ms, stopped_ms, cost, price],
        )?;
    }
    Ok(())
}

/// What one look at the backend found.
pub struct Observed<'a> {
    pub status: SandboxStatus,
    pub error: Option<&'a str>,
    /// The plan limit behind `error`, when it was one.
    pub plan_limit: Option<&'a PlanLimit>,
    /// The backend's id, when it was just learned.
    pub backend_id: Option<&'a str>,
    pub image: Option<&'a str>,
    pub image_target: Option<&'a str>,
    pub disk_gb: u32,
    pub disk_max_gb: Option<u32>,
    /// The sealed secrets went to the backend (or never will): drop them.
    pub unseal: bool,
}

/// Record what the backend says, meter its time up to `now`, take `rates` as what it's charged from
/// now on, and sync the machine when what the canvas shows changed: the sandbox, and the machine
/// to publish (if it changed).
pub fn observe(db: &code_sql::Db, id: &str, o: &Observed<'_>, rates: SandboxRates, now: i64) -> code_sql::Result<Option<(SandboxRow, Option<MachineRow>)>> {
    db.write(|c| {
        let Some(s) = get(c, id)? else { return Ok(None) };
        if s.deleted_at.is_some() {
            return Ok(None);
        }
        // Deleting stays deleting until the backend confirms (or the owner asks otherwise).
        let status = if s.desired == Desired::Deleted { SandboxStatus::Deleting } else { o.status };
        if let Some(from) = s.metered_at
            && from < now
        {
            meter(c, &s, Some(rates), from, now)?;
        }
        let metered_at = matches!(status, SandboxStatus::Running | SandboxStatus::Stopped).then_some(now.max(s.metered_at.unwrap_or(0)));
        let changed = (o.disk_gb, o.disk_max_gb) != (s.size.disk_gb, s.disk_max_gb) || o.image != s.image.as_deref() || o.image_target != s.image_target.as_deref() || status != s.status || o.error != s.error.as_deref() || o.plan_limit != s.plan_limit.as_ref() || s.rates != Some(rates);
        let plan_limit = o.plan_limit.map(|l| serde_json::to_string(l).unwrap_or_default());
        // Coming up is activity: its idle window starts once it runs, however long it took.
        let active = if status == SandboxStatus::Running && s.status != SandboxStatus::Running { Some(now.max(s.last_active_at.unwrap_or(0))) } else { s.last_active_at };
        c.execute(
            "UPDATE agent_sandboxes SET status = ?, error = ?, metered_at = ?, updated_at = ?, backend_id = COALESCE(?, backend_id), \
             sealed = CASE WHEN ? THEN NULL ELSE sealed END, last_active_at = ?, running_cost_nanos = ?, stopped_cost_nanos = ?, markup_percent = ?, plan_limit = ?, image = ?, image_target = ?, disk_gb = ?, disk_max_gb = ? WHERE id = ?",
            params![
                status_str(status),
                o.error,
                metered_at,
                if changed { now } else { s.updated_at },
                o.backend_id,
                o.unseal,
                active,
                rates.cost.running,
                rates.cost.stopped,
                rates.markup.0 as i64,
                plan_limit,
                o.image,
                o.image_target,
                o.disk_gb as i64,
                o.disk_max_gb.map(i64::from),
                id
            ],
        )?;
        let s = get(c, id)?.expect("still there");
        let m = if changed { sync_machine(c, &s)? } else { None };
        Ok(Some((s, m)))
    })
}

/// Ask for `desired`: the owner's start, stop or delete, or a command waking it (running). A
/// stopped sandbox asked to run is `starting`, and active now: it gets a whole idle window. `None`
/// if the owner has no such live sandbox.
pub fn set_desired(db: &code_sql::Db, owner_id: &str, id: &str, desired: Desired) -> code_sql::Result<Option<(SandboxRow, Option<MachineRow>)>> {
    let now = code_sql::now_ms();
    db.write(|c| {
        let Some(s) = get(c, id)? else { return Ok(None) };
        if s.owner_id != owner_id || s.deleted_at.is_some() {
            return Ok(None);
        }
        let status = match desired {
            Desired::Deleted => SandboxStatus::Deleting,
            Desired::Running if s.status == SandboxStatus::Stopped => SandboxStatus::Starting,
            _ => s.status,
        };
        let active = if desired == Desired::Running { Some(now) } else { s.last_active_at };
        // Leaving the state the last look found (deleting, or starting from stopped): its time so
        // far is charged as that, and none after until a look sees it again.
        let mut metered_at = s.metered_at;
        if status != s.status
            && let Some(from) = metered_at.take()
            && from < now
        {
            meter(c, &s, None, from, now)?;
        }
        c.execute(
            "UPDATE agent_sandboxes SET desired = ?, status = ?, updated_at = ?, last_active_at = ?, metered_at = ? WHERE id = ?",
            params![desired.as_str(), status_str(status), now, active, metered_at, id],
        )?;
        let was = s.info();
        let s = get(c, id)?.expect("still there");
        let m = if s.info() != was { sync_machine(c, &s)? } else { None };
        Ok(Some((s, m)))
    })
}

/// Its copied secrets were taken out (`why`, which never holds a value): recorded once, with the
/// machine synced.
pub fn secrets_dropped(db: &code_sql::Db, id: &str, why: &str) -> code_sql::Result<Option<SandboxRow>> {
    db.write(|c| {
        c.execute("UPDATE agent_sandboxes SET secrets_dropped = ?, updated_at = ? WHERE id = ? AND secrets_dropped IS NULL", params![why, code_sql::now_ms(), id])?;
        get(c, id)
    })
}

/// Which copied variables it started without, as they don't resolve, and why (never a value);
/// `None` once they all do.
pub fn secrets_unset(db: &code_sql::Db, id: &str, why: Option<&str>) -> code_sql::Result<()> {
    db.write(|c| {
        c.execute("UPDATE agent_sandboxes SET secrets_unset = ?, updated_at = ? WHERE id = ?", params![why, code_sql::now_ms(), id])?;
        Ok(())
    })
}

/// The live sandbox a machine is, if it is one.
pub fn by_machine(db: &code_sql::Db, machine_id: &str) -> code_sql::Result<Option<SandboxRow>> {
    db.query_row(&format!("SELECT {COLS} FROM agent_sandboxes WHERE machine_id = ? AND deleted_at IS NULL"), [machine_id], row).optional()
}

/// Its machine did something at `at` (only ever moves forward).
pub fn active(db: &code_sql::Db, id: &str, at: i64) -> code_sql::Result<()> {
    db.execute("UPDATE agent_sandboxes SET last_active_at = ? WHERE id = ? AND (last_active_at IS NULL OR last_active_at < ?)", params![at, id, at])?;
    Ok(())
}

/// Put a running sandbox to sleep, unless something woke it or it was active after `idle_since`
/// meanwhile. Whether it now sleeps.
pub fn sleep(db: &code_sql::Db, id: &str, idle_since: i64) -> code_sql::Result<bool> {
    let n = db.execute(
        "UPDATE agent_sandboxes SET desired = 'asleep', updated_at = ? WHERE id = ? AND desired = 'running' AND deleted_at IS NULL \
         AND COALESCE(last_active_at, 0) <= ?",
        params![code_sql::now_ms(), id, idle_since],
    )?;
    Ok(n == 1)
}

/// Something came in just as it was put to sleep: it stays up.
pub fn unsleep(db: &code_sql::Db, id: &str) -> code_sql::Result<()> {
    db.execute("UPDATE agent_sandboxes SET desired = 'running' WHERE id = ? AND desired = 'asleep'", [id])?;
    Ok(())
}

/// The backend deleted it: meter the last of its time, mark it deleted and revoke its machine. The
/// cursor of the machine's removal, if it was still live.
pub fn deleted(db: &code_sql::Db, id: &str, rates: SandboxRates, now: i64) -> code_sql::Result<Option<u64>> {
    db.write(|c| {
        let Some(s) = get(c, id)? else { return Ok(None) };
        if s.deleted_at.is_some() {
            return Ok(None);
        }
        if let Some(from) = s.metered_at
            && from < now
        {
            meter(c, &s, Some(rates), from, now)?;
        }
        c.execute(
            "UPDATE agent_sandboxes SET deleted_at = ?, updated_at = ?, metered_at = NULL, sealed = NULL, status = 'deleting' WHERE id = ?",
            params![now, now, id],
        )?;
        let live: bool = c.query_row("SELECT 1 FROM agent_machines WHERE id = ? AND revoked_at IS NULL", [&s.machine_id], |_| Ok(())).optional()?.is_some();
        if !live {
            return Ok(None);
        }
        let cursor = machines::take_cursors(c, &s.owner_id, 1)?;
        c.execute("UPDATE agent_machines SET revoked_at = ?, cursor = ? WHERE id = ?", params![now, cursor as i64, s.machine_id])?;
        c.execute("DELETE FROM agent_entities WHERE machine_id = ?", [&s.machine_id])?;
        Ok(Some(cursor))
    })
}

/// Whether the sandbox's machine was revoked (from the machines list, or `roll agent logout`
/// inside it).
pub fn machine_revoked(db: &code_sql::Db, machine_id: &str) -> code_sql::Result<bool> {
    Ok(db.query_row("SELECT 1 FROM agent_machines WHERE id = ? AND revoked_at IS NULL", [machine_id], |_| Ok(())).optional()?.is_none())
}

/// One sandbox's month: its time, what the provider charged roll for it (`None` when part of the
/// month was charged at roll's own old prices) and what it's charged (nano-dollars).
#[derive(Clone, Debug)]
pub struct UsageRow {
    pub sandbox_id: String,
    pub name: Option<String>,
    pub size: String,
    /// Its disk now (it may have been smaller earlier that month).
    pub disk_gb: Option<u32>,
    pub running_ms: i64,
    pub stopped_ms: i64,
    pub cost_nanos: Option<i64>,
    pub price_nanos: i64,
}

pub fn usage(db: &code_sql::Db, owner_id: &str, month: &str) -> code_sql::Result<Vec<UsageRow>> {
    db.query(
        "SELECT u.sandbox_id, s.name, u.size, u.running_ms, u.stopped_ms, u.cost_nanos, u.price_nanos, s.disk_gb FROM agent_sandbox_usage u \
         LEFT JOIN agent_sandboxes s ON s.id = u.sandbox_id WHERE u.owner_id = ? AND u.month = ? ORDER BY u.sandbox_id",
        [owner_id, month],
        |r| {
            Ok(UsageRow {
                sandbox_id: r.get(0)?,
                name: r.get(1)?,
                size: r.get(2)?,
                running_ms: r.get(3)?,
                stopped_ms: r.get(4)?,
                cost_nanos: r.get(5)?,
                price_nanos: r.get(6)?,
                disk_gb: r.get::<_, Option<i64>>(7)?.and_then(|n| u32::try_from(n).ok()),
            })
        },
    )
}
