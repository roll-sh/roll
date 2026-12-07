//! CI runners' tables in control.db: runners and their tokens, which repos enabled which runner
//! (and the secrets environments it may receive there), each repo's fallback, the jobs leased to
//! runners, and the passes runners' runs kept. Every read-then-write is one `write` closure that
//! only touches the database (closures may re-run on Postgres); ids and tokens are made before.

use crate::ci::store::Pass;
use code_sql::{Conn, OptionalExtension, Row, params};
use serde_json::Value;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ci_runners (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    name TEXT NOT NULL,
    -- sha256 of the runner token (rlci_…); the token itself is never stored.
    token_hash TEXT NOT NULL UNIQUE,
    -- Who registered it (their identity, never their token).
    registered_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    -- The runner's last hello (RunnerHello JSON) and when its link was last heard (Unix ms).
    info TEXT,
    slots INTEGER NOT NULL DEFAULT 1,
    seen_until INTEGER NOT NULL DEFAULT 0,
    -- The link its newest process opened (whichever node holds it): an older link sees another
    -- id at its next ping and closes (4409), so one process per runner holds, across nodes.
    link_id TEXT,
    -- When its link was last heard (Unix ms; kept after it goes offline, for "last seen").
    last_seen INTEGER,
    revoked_at INTEGER,
    -- Who revoked it (their identity; `roll` for a leaked token), never their token.
    revoked_by TEXT
);
CREATE INDEX IF NOT EXISTS ci_runners_owner ON ci_runners (owner_id);
CREATE TABLE IF NOT EXISTS ci_runner_repos (
    repo_id TEXT NOT NULL,
    runner_id TEXT NOT NULL,
    -- The secrets environments (JSON list) this runner may receive for the repo's checks.
    environments TEXT NOT NULL,
    enabled_by TEXT NOT NULL,
    enabled_at INTEGER NOT NULL,
    PRIMARY KEY (repo_id, runner_id)
);
CREATE INDEX IF NOT EXISTS ci_runner_repos_runner ON ci_runner_repos (runner_id);
CREATE TABLE IF NOT EXISTS ci_runner_fallback (
    repo_id TEXT PRIMARY KEY,
    fallback INTEGER NOT NULL,
    set_by TEXT NOT NULL,
    set_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS ci_runner_jobs (
    id TEXT PRIMARY KEY,
    repo_id TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    run INTEGER NOT NULL,
    check_name TEXT NOT NULL,
    changeset TEXT NOT NULL,
    environment TEXT,
    -- The runners (JSON list of ids) it may go to.
    runners TEXT NOT NULL,
    image TEXT NOT NULL,
    cpus REAL NOT NULL,
    memory_mb INTEGER NOT NULL,
    -- The live attempt (0 before the first claim), who holds it and until when (Unix ms).
    attempt INTEGER NOT NULL DEFAULT 0,
    runner_id TEXT,
    lease_until INTEGER,
    -- waiting | claimed | running | stopping (a person stopped it) | ended | lost | cancelled
    state TEXT NOT NULL,
    -- sha256 of the live attempt's grant (rlg_…): it opens that attempt's tree, nothing else.
    grant_hash TEXT,
    -- The attempt's deadline (Unix ms): past it and a lease, it's given up whatever the runner says.
    deadline INTEGER NOT NULL,
    -- How the attempt ended (the runner's `ended` without its words, which are masked only where
    -- the run is), once taken.
    ended_json TEXT,
    -- How many times the live attempt's tree was fetched (bounded: `MAX_TREE_FETCHES`).
    tree_fetches INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS ci_runner_jobs_owner ON ci_runner_jobs (owner_id, state);
CREATE INDEX IF NOT EXISTS ci_runner_jobs_runner ON ci_runner_jobs (runner_id, state);
CREATE INDEX IF NOT EXISTS ci_runner_jobs_age ON ci_runner_jobs (created_at);
-- The runners a job may go to (what decides offers and claims; `runners` above is the record).
-- A runner disabled for the job's repo, or revoked, loses its rows in that same write.
CREATE TABLE IF NOT EXISTS ci_runner_job_runners (
    job_id TEXT NOT NULL,
    runner_id TEXT NOT NULL,
    PRIMARY KEY (job_id, runner_id)
);
CREATE INDEX IF NOT EXISTS ci_runner_job_runners_runner ON ci_runner_job_runners (runner_id, job_id);
CREATE TABLE IF NOT EXISTS ci_runner_results (
    repo_id TEXT NOT NULL,
    check_name TEXT NOT NULL,
    landing INTEGER NOT NULL,
    inputs TEXT NOT NULL,
    runner_id TEXT NOT NULL,
    tree TEXT NOT NULL,
    changeset TEXT NOT NULL,
    stage TEXT NOT NULL,
    at INTEGER NOT NULL,
    run INTEGER,
    PRIMARY KEY (repo_id, check_name, landing, inputs, runner_id)
);
CREATE INDEX IF NOT EXISTS ci_runner_results_runner ON ci_runner_results (runner_id, repo_id);
-- A runner's last pass of a check on the default branch (what the "nothing changed since its last
-- pass" skip reads for runs that go to that runner). Kept apart from `ci_history`, which a node of
-- an older release reads as roll's own.
CREATE TABLE IF NOT EXISTS ci_runner_main (
    repo_id TEXT NOT NULL,
    check_name TEXT NOT NULL,
    runner_id TEXT NOT NULL,
    inputs TEXT NOT NULL,
    changeset TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (repo_id, check_name, runner_id)
);
"#;

/// How many times one attempt's tree may be fetched: once, and once more after a transfer that
/// failed. A runner can't make roll build a tree for an attempt any more often than that.
pub const MAX_TREE_FETCHES: i64 = 2;

/// Runners one owner may have.
pub const MAX_RUNNERS: i64 = 100;
/// Leases one runner may hold at once, whatever it says its slots are.
pub const MAX_LEASES: i64 = 16;
/// Revoked runners an owner's list still shows: revoked within this many days, the newest this many.
pub const REVOKED_LISTED_DAYS: i64 = 7;
pub const REVOKED_LISTED: i64 = 20;

#[derive(Clone, Debug)]
pub struct RunnerRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub registered_by: String,
    pub created_at: i64,
    pub info: Option<Value>,
    pub slots: i64,
    pub seen_until: i64,
    pub link_id: Option<String>,
    pub last_seen: Option<i64>,
    pub revoked_at: Option<i64>,
    pub revoked_by: Option<String>,
}

const RUNNER: &str = "id, owner_id, name, registered_by, created_at, info, slots, seen_until, link_id, last_seen, revoked_at, revoked_by";
/// The first column after [`RUNNER`]'s in a query that selects more.
const AFTER_RUNNER: usize = 12;

fn runner_row(r: &Row<'_>) -> code_sql::Result<RunnerRow> {
    Ok(RunnerRow {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        name: r.get(2)?,
        registered_by: r.get(3)?,
        created_at: r.get(4)?,
        info: r.get::<_, Option<String>>(5)?.and_then(|s| serde_json::from_str(&s).ok()),
        slots: r.get(6)?,
        seen_until: r.get(7)?,
        link_id: r.get(8)?,
        last_seen: r.get(9)?,
        revoked_at: r.get(10)?,
        revoked_by: r.get(11)?,
    })
}

/// Register a runner: `Err("limit")` when the owner has [`MAX_RUNNERS`], `Err("taken")` when the
/// name is.
pub fn insert_runner(db: &code_sql::Db, id: &str, owner_id: &str, name: &str, token_hash: &str, by: &str) -> code_sql::Result<Result<RunnerRow, &'static str>> {
    db.write(|c| insert_runner_in(c, id, owner_id, name, token_hash, by))
}

/// [`insert_runner`], in the caller's write (a device login's poll takes the login and registers
/// its runner in one transaction).
pub(crate) fn insert_runner_in(c: &Conn<'_>, id: &str, owner_id: &str, name: &str, token_hash: &str, by: &str) -> code_sql::Result<Result<RunnerRow, &'static str>> {
    let now = code_sql::now_ms();
    let n: i64 = c.query_row("SELECT COUNT(*) FROM ci_runners WHERE owner_id = ? AND revoked_at IS NULL", [owner_id], |r| r.get(0))?;
    if n >= MAX_RUNNERS {
        return Ok(Err("limit"));
    }
    let taken: Option<String> = c.query_row("SELECT id FROM ci_runners WHERE owner_id = ? AND name = ? AND revoked_at IS NULL", params![owner_id, name], |r| r.get(0)).optional()?;
    if taken.is_some() {
        return Ok(Err("taken"));
    }
    c.execute(
        "INSERT INTO ci_runners (id, owner_id, name, token_hash, registered_by, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        params![id, owner_id, name, token_hash, by, now],
    )?;
    Ok(Ok(RunnerRow { id: id.into(), owner_id: owner_id.into(), name: name.into(), registered_by: by.into(), created_at: now, info: None, slots: 1, seen_until: 0, link_id: None, last_seen: None, revoked_at: None, revoked_by: None }))
}

/// How many live runners an owner has.
pub fn count(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<i64> {
    db.query_row("SELECT COUNT(*) FROM ci_runners WHERE owner_id = ? AND revoked_at IS NULL", [owner_id], |r| r.get(0))
}

/// The live runner a token belongs to (looked up on every use, never cached).
pub fn runner_by_token(db: &code_sql::Db, hash: &str) -> code_sql::Result<Option<RunnerRow>> {
    db.query_row(&format!("SELECT {RUNNER} FROM ci_runners WHERE token_hash = ? AND revoked_at IS NULL"), [hash], runner_row).optional()
}

/// An owner's live runner by its id or its name.
pub fn runner(db: &code_sql::Db, owner_id: &str, id_or_name: &str) -> code_sql::Result<Option<RunnerRow>> {
    db.query_row(
        &format!("SELECT {RUNNER} FROM ci_runners WHERE owner_id = ? AND (id = ? OR name = ?) AND revoked_at IS NULL ORDER BY id = ? DESC LIMIT 1"),
        params![owner_id, id_or_name, id_or_name, id_or_name],
        runner_row,
    )
    .optional()
}

pub fn runners(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Vec<RunnerRow>> {
    db.query(&format!("SELECT {RUNNER} FROM ci_runners WHERE owner_id = ? AND revoked_at IS NULL ORDER BY created_at, id"), [owner_id], runner_row)
}

/// The owner's runners revoked lately ([`REVOKED_LISTED_DAYS`], the newest [`REVOKED_LISTED`]),
/// newest first: its list shows them a while after.
pub fn revoked_lately(db: &code_sql::Db, owner_id: &str) -> code_sql::Result<Vec<RunnerRow>> {
    let since = code_sql::now_ms() - REVOKED_LISTED_DAYS * 86_400_000;
    db.query(
        &format!("SELECT {RUNNER} FROM ci_runners WHERE owner_id = ? AND revoked_at IS NOT NULL AND revoked_at >= ? ORDER BY revoked_at DESC, id LIMIT ?"),
        params![owner_id, since, REVOKED_LISTED],
        runner_row,
    )
}

/// The runner's link was heard: its hello (when given: what it said, its slots and the new link's
/// id, which makes it the runner's one link) and until when it counts as online. The link writes
/// this at most every few seconds.
pub fn seen(db: &code_sql::Db, id: &str, hello: Option<(&Value, i64, &str)>, until: i64) -> code_sql::Result<()> {
    let now = code_sql::now_ms();
    match hello {
        Some((info, slots, link)) => db.execute(
            "UPDATE ci_runners SET info = ?, slots = ?, link_id = ?, seen_until = ?, last_seen = ? WHERE id = ? AND revoked_at IS NULL",
            params![info.to_string(), slots, link, until, now, id],
        )?,
        None => db.execute("UPDATE ci_runners SET seen_until = ?, last_seen = ? WHERE id = ? AND revoked_at IS NULL", params![until, now, id])?,
    };
    Ok(())
}

/// The runner's link `link_id` went away (last seen now): offline, unless a newer link holds it.
pub fn offline(db: &code_sql::Db, id: &str, link_id: &str) -> code_sql::Result<()> {
    db.execute("UPDATE ci_runners SET seen_until = 0, last_seen = ? WHERE id = ? AND link_id = ?", params![code_sql::now_ms(), id, link_id])?;
    Ok(())
}

/// A runner's passes in `repo` (every repo with `None`) stop counting: its kept passes and its
/// default-branch passes go.
fn void_passes(c: &Conn<'_>, runner: &str, repo: Option<&str>) -> code_sql::Result<()> {
    for t in ["ci_runner_results", "ci_runner_main"] {
        match repo {
            Some(r) => c.execute(&format!("DELETE FROM {t} WHERE runner_id = ? AND repo_id = ?"), params![runner, r])?,
            None => c.execute(&format!("DELETE FROM {t} WHERE runner_id = ?"), [runner])?,
        };
    }
    Ok(())
}

/// Everything of runners' about one repo goes, in the caller's write: its enablements and
/// fallback, every runner's passes there, and its jobs (given up, their grants with them). A repo
/// moving to another owner, or deleted: no runner of the old owner's counts, is offered or shows
/// there afterwards.
pub(crate) fn forget_repo(c: &Conn<'_>, repo_id: &str) -> code_sql::Result<()> {
    for t in ["ci_runner_repos", "ci_runner_fallback", "ci_runner_results", "ci_runner_main"] {
        c.execute(&format!("DELETE FROM {t} WHERE repo_id = ?"), [repo_id])?;
    }
    c.execute("UPDATE ci_runner_jobs SET state = 'lost', grant_hash = NULL WHERE repo_id = ? AND state IN ('waiting', 'claimed', 'running', 'stopping')", [repo_id])?;
    c.execute("DELETE FROM ci_runner_job_runners WHERE job_id IN (SELECT id FROM ci_runner_jobs WHERE repo_id = ?)", [repo_id])?;
    Ok(())
}

/// A runner leaves the jobs still waiting for it (of `repo`, or all), in the caller's write: a job
/// left with no runner is given up at once (its run stops waiting and is roll's failure).
fn leave_waiting(c: &Conn<'_>, runner: &str, repo: Option<&str>) -> code_sql::Result<()> {
    // Only the jobs that waited for this runner are looked at (by the relation's index), never
    // every waiting job: the ones it alone could take are lost, then it leaves them all.
    const ALONE: &str = "UPDATE ci_runner_jobs SET state = 'lost' WHERE state = 'waiting' \
                         AND id IN (SELECT job_id FROM ci_runner_job_runners WHERE runner_id = ?) \
                         AND NOT EXISTS (SELECT 1 FROM ci_runner_job_runners r WHERE r.job_id = ci_runner_jobs.id AND r.runner_id <> ?)";
    match repo {
        Some(r) => {
            c.execute(&format!("{ALONE} AND repo_id = ?"), params![runner, runner, r])?;
            c.execute("DELETE FROM ci_runner_job_runners WHERE runner_id = ? AND job_id IN (SELECT id FROM ci_runner_jobs WHERE repo_id = ?)", params![runner, r])?;
        }
        None => {
            c.execute(ALONE, params![runner, runner])?;
            c.execute("DELETE FROM ci_runner_job_runners WHERE runner_id = ?", [runner])?;
        }
    }
    Ok(())
}

/// An owner going: its runners are revoked, in the caller's write.
pub(crate) fn forget_owner(c: &Conn<'_>, owner_id: &str) -> code_sql::Result<()> {
    let ids: Vec<String> = c.query("SELECT id FROM ci_runners WHERE owner_id = ? AND revoked_at IS NULL", [owner_id], |r| r.get(0))?;
    for id in ids {
        void_passes(c, &id, None)?;
        leave_waiting(c, &id, None)?;
        c.execute("DELETE FROM ci_runner_repos WHERE runner_id = ?", [&id])?;
        c.execute("UPDATE ci_runner_jobs SET state = 'lost', grant_hash = NULL WHERE runner_id = ? AND state IN ('claimed', 'running', 'stopping')", [&id])?;
    }
    c.execute("UPDATE ci_runners SET revoked_at = ?, token_hash = 'revoked:' || id, seen_until = 0 WHERE owner_id = ? AND revoked_at IS NULL", params![code_sql::now_ms(), owner_id])?;
    Ok(())
}

/// Revoke a runner, as `by`: its token stops working, its enablements and passes go, and every
/// attempt it holds is lost (its grants with them), in one transaction. Which repos it was
/// enabled for.
pub fn revoke_runner(db: &code_sql::Db, owner_id: &str, id: &str, by: &str) -> code_sql::Result<Option<Vec<String>>> {
    let now = code_sql::now_ms();
    db.write(|c| {
        let found: Option<String> = c.query_row("SELECT id FROM ci_runners WHERE owner_id = ? AND id = ? AND revoked_at IS NULL", params![owner_id, id], |r| r.get(0)).optional()?;
        if found.is_none() {
            return Ok(None);
        }
        let repos: Vec<String> = c.query("SELECT repo_id FROM ci_runner_repos WHERE runner_id = ?", [id], |r| r.get(0))?;
        void_passes(c, id, None)?;
        leave_waiting(c, id, None)?;
        c.execute("DELETE FROM ci_runner_repos WHERE runner_id = ?", [id])?;
        // The token's hash is replaced: nothing can look the runner up by it any more.
        c.execute("UPDATE ci_runners SET revoked_at = ?, revoked_by = ?, token_hash = 'revoked:' || id, seen_until = 0 WHERE id = ?", params![now, by, id])?;
        c.execute("UPDATE ci_runner_jobs SET state = 'lost', grant_hash = NULL WHERE runner_id = ? AND state IN ('claimed', 'running', 'stopping')", [id])?;
        Ok(Some(repos))
    })
}

/// One repo's enabled runner, with the environments it may receive.
#[derive(Clone, Debug)]
pub struct Enabled {
    pub runner: RunnerRow,
    pub environments: Vec<String>,
    pub enabled_by: String,
    pub enabled_at: i64,
}

/// The live runners `repo` enabled, only ever its own owner's (a second guard behind
/// [`forget_repo`]: a runner of another owner never counts).
pub fn enabled(db: &code_sql::Db, repo_id: &str) -> code_sql::Result<Vec<Enabled>> {
    let cols = RUNNER.split(", ").map(|c| format!("r.{c}")).collect::<Vec<_>>().join(", ");
    db.query(
        &format!(
            "SELECT {cols}, e.environments, e.enabled_by, e.enabled_at FROM ci_runner_repos e JOIN ci_runners r ON r.id = e.runner_id \
             JOIN repos p ON p.id = e.repo_id AND p.owner_id = r.owner_id WHERE e.repo_id = ? AND r.revoked_at IS NULL ORDER BY e.enabled_at, r.id"
        ),
        [repo_id],
        |r| {
            Ok(Enabled {
                runner: runner_row(r)?,
                environments: serde_json::from_str(&r.get::<_, String>(AFTER_RUNNER)?).unwrap_or_default(),
                enabled_by: r.get(AFTER_RUNNER + 1)?,
                enabled_at: r.get(AFTER_RUNNER + 2)?,
            })
        },
    )
}

/// Enable (or change what it may receive) a runner for a repo. A change of environments keeps
/// its passes: what it ran is no less its own.
pub fn enable(db: &code_sql::Db, repo_id: &str, runner_id: &str, environments: &[String], by: &str) -> code_sql::Result<()> {
    let now = code_sql::now_ms();
    let envs = serde_json::to_string(environments).unwrap_or_else(|_| "[]".into());
    db.execute(
        "INSERT INTO ci_runner_repos (repo_id, runner_id, environments, enabled_by, enabled_at) VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT (repo_id, runner_id) DO UPDATE SET environments = excluded.environments, enabled_by = excluded.enabled_by, enabled_at = excluded.enabled_at",
        params![repo_id, runner_id, envs, by, now],
    )?;
    Ok(())
}

/// Disable a runner for a repo: its passes there are void and every attempt it holds of the
/// repo's is lost, in the same transaction. Whether it was enabled.
pub fn disable(db: &code_sql::Db, repo_id: &str, runner_id: &str) -> code_sql::Result<bool> {
    db.write(|c| {
        let n = c.execute("DELETE FROM ci_runner_repos WHERE repo_id = ? AND runner_id = ?", params![repo_id, runner_id])?;
        if n == 0 {
            return Ok(false);
        }
        void_passes(c, runner_id, Some(repo_id))?;
        leave_waiting(c, runner_id, Some(repo_id))?;
        c.execute("UPDATE ci_runner_jobs SET state = 'lost', grant_hash = NULL WHERE runner_id = ? AND repo_id = ? AND state IN ('claimed', 'running', 'stopping')", params![runner_id, repo_id])?;
        Ok(true)
    })
}

/// Whether a repo's checks may run on roll's own runner when none of its runners can.
pub fn fallback(db: &code_sql::Db, repo_id: &str) -> code_sql::Result<bool> {
    Ok(db.query_row("SELECT fallback FROM ci_runner_fallback WHERE repo_id = ?", [repo_id], |r| r.get::<_, i64>(0)).optional()?.unwrap_or(0) != 0)
}

pub fn set_fallback(db: &code_sql::Db, repo_id: &str, on: bool, by: &str) -> code_sql::Result<()> {
    db.execute(
        "INSERT INTO ci_runner_fallback (repo_id, fallback, set_by, set_at) VALUES (?, ?, ?, ?) \
         ON CONFLICT (repo_id) DO UPDATE SET fallback = excluded.fallback, set_by = excluded.set_by, set_at = excluded.set_at",
        params![repo_id, on as i64, by, code_sql::now_ms()],
    )?;
    Ok(())
}

// ── jobs ──

#[derive(Clone, Debug)]
pub struct JobRow {
    pub id: String,
    pub repo_id: String,
    pub owner_id: String,
    pub run: i64,
    pub check: String,
    pub changeset: String,
    pub environment: Option<String>,
    pub runners: Vec<String>,
    pub image: String,
    pub cpus: f64,
    pub memory_mb: i64,
    pub attempt: i64,
    pub runner_id: Option<String>,
    pub lease_until: Option<i64>,
    pub state: String,
    pub grant_hash: Option<String>,
    pub deadline: i64,
    pub end: Option<String>,
}

const JOB: &str = "id, repo_id, owner_id, run, check_name, changeset, environment, runners, image, cpus, memory_mb, attempt, runner_id, lease_until, state, grant_hash, deadline, ended_json";

fn job_row(r: &Row<'_>) -> code_sql::Result<JobRow> {
    Ok(JobRow {
        id: r.get(0)?,
        repo_id: r.get(1)?,
        owner_id: r.get(2)?,
        run: r.get(3)?,
        check: r.get(4)?,
        changeset: r.get(5)?,
        environment: r.get(6)?,
        runners: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
        image: r.get(8)?,
        cpus: r.get(9)?,
        memory_mb: r.get(10)?,
        attempt: r.get(11)?,
        runner_id: r.get(12)?,
        lease_until: r.get(13)?,
        state: r.get(14)?,
        grant_hash: r.get(15)?,
        deadline: r.get(16)?,
        end: r.get(17)?,
    })
}

/// A job waiting for its first claim, for those of `j.runners` that are, in this same write, still
/// enabled for its repo, live, and its owner's: `None` (nothing written) when the repo moved to
/// another owner since the route was read, or none of them still may take it. Jobs that ended long
/// ago go here too (bounded, swept).
pub fn insert_job(db: &code_sql::Db, j: &JobRow) -> code_sql::Result<Option<Vec<String>>> {
    let now = code_sql::now_ms();
    db.write(|c| {
        let old: Vec<String> = c.query("SELECT id FROM ci_runner_jobs WHERE created_at < ? AND state IN ('ended', 'lost', 'cancelled')", [now - 7 * 86_400_000], |r| r.get(0))?;
        for id in old {
            c.execute("DELETE FROM ci_runner_job_runners WHERE job_id = ?", [&id])?;
            c.execute("DELETE FROM ci_runner_jobs WHERE id = ?", [&id])?;
        }
        let owner: Option<String> = c.query_row("SELECT owner_id FROM repos WHERE id = ?", [&j.repo_id], |r| r.get(0)).optional()?;
        if owner.as_deref() != Some(j.owner_id.as_str()) {
            return Ok(None);
        }
        let mut runners = Vec::new();
        for r in &j.runners {
            let ok: Option<String> = c
                .query_row(
                    "SELECT e.runner_id FROM ci_runner_repos e JOIN ci_runners r ON r.id = e.runner_id WHERE e.repo_id = ? AND e.runner_id = ? AND r.owner_id = ? AND r.revoked_at IS NULL",
                    params![j.repo_id, r, j.owner_id],
                    |row| row.get(0),
                )
                .optional()?;
            if ok.is_some() {
                runners.push(r.clone());
            }
        }
        if runners.is_empty() {
            return Ok(None);
        }
        c.execute(
            "INSERT INTO ci_runner_jobs (id, repo_id, owner_id, run, check_name, changeset, environment, runners, image, cpus, memory_mb, state, deadline, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'waiting', ?, ?)",
            params![j.id, j.repo_id, j.owner_id, j.run, j.check, j.changeset, j.environment, serde_json::to_string(&runners).unwrap_or_default(), j.image, j.cpus, j.memory_mb, j.deadline, now],
        )?;
        for r in &runners {
            c.execute("INSERT INTO ci_runner_job_runners (job_id, runner_id) VALUES (?, ?)", params![j.id, r])?;
        }
        Ok(Some(runners))
    })
}

/// Whether `runner` may take `job` (the relation decides, not the record's list).
pub fn may_take(db: &code_sql::Db, job: &str, runner: &str) -> code_sql::Result<bool> {
    Ok(db.query_row("SELECT 1 FROM ci_runner_job_runners WHERE job_id = ? AND runner_id = ?", params![job, runner], |r| r.get::<_, i64>(0)).optional()?.is_some())
}

pub fn job(db: &code_sql::Db, id: &str) -> code_sql::Result<Option<JobRow>> {
    db.query_row(&format!("SELECT {JOB} FROM ci_runner_jobs WHERE id = ?"), [id], job_row).optional()
}

/// The jobs waiting for `runner` (oldest first, `limit` at most): its rows of the job-runner
/// relation (indexed by runner), joined to the jobs still waiting.
pub fn waiting_for(db: &code_sql::Db, owner_id: &str, runner: &str, limit: i64) -> code_sql::Result<Vec<JobRow>> {
    let cols = JOB.split(", ").map(|c| format!("j.{c}")).collect::<Vec<_>>().join(", ");
    db.query(
        &format!(
            "SELECT {cols} FROM ci_runner_job_runners x JOIN ci_runner_jobs j ON j.id = x.job_id \
             WHERE x.runner_id = ? AND j.owner_id = ? AND j.state = 'waiting' ORDER BY j.created_at, j.id LIMIT ?"
        ),
        params![runner, owner_id, limit],
        job_row,
    )
}

/// What a claim did.
#[derive(Debug, PartialEq, Eq)]
pub enum Claimed {
    Claimed,
    /// It isn't waiting for this attempt, isn't the runner's to take, or the runner holds as many
    /// leases as it may.
    Declined(&'static str),
}

/// Take attempt `attempt` of a waiting job for `runner`, fenced: the job is waiting at the
/// attempt before it, the runner is one it may go to and is still enabled for its repo, and the
/// runner holds fewer than `max_leases`.
pub fn claim(db: &code_sql::Db, id: &str, attempt: i64, runner: &RunnerRow, lease_until: i64) -> code_sql::Result<Claimed> {
    let max = runner.slots.clamp(1, MAX_LEASES);
    db.write(|c| {
        let Some(j) = c.query_row(&format!("SELECT {JOB} FROM ci_runner_jobs WHERE id = ?"), [id], job_row).optional()? else { return Ok(Claimed::Declined("no such job")) };
        let listed: Option<i64> = c.query_row("SELECT 1 FROM ci_runner_job_runners WHERE job_id = ? AND runner_id = ?", params![id, runner.id], |r| r.get(0)).optional()?;
        if j.owner_id != runner.owner_id || listed.is_none() {
            return Ok(Claimed::Declined("no such job"));
        }
        if j.state != "waiting" || j.attempt + 1 != attempt {
            return Ok(Claimed::Declined("it isn't waiting for that attempt"));
        }
        let enabled: Option<String> = c.query_row("SELECT runner_id FROM ci_runner_repos WHERE repo_id = ? AND runner_id = ?", params![j.repo_id, runner.id], |r| r.get(0)).optional()?;
        let live: Option<String> = c.query_row("SELECT id FROM ci_runners WHERE id = ? AND revoked_at IS NULL", [&runner.id], |r| r.get(0)).optional()?;
        if enabled.is_none() || live.is_none() {
            return Ok(Claimed::Declined("no such job"));
        }
        let held: i64 = c.query_row("SELECT COUNT(*) FROM ci_runner_jobs WHERE runner_id = ? AND state IN ('claimed', 'running', 'stopping')", [&runner.id], |r| r.get(0))?;
        if held >= max {
            return Ok(Claimed::Declined("the runner holds as many jobs as it may"));
        }
        let n = c.execute(
            "UPDATE ci_runner_jobs SET attempt = ?, runner_id = ?, state = 'claimed', lease_until = ?, grant_hash = NULL WHERE id = ? AND state = 'waiting' AND attempt = ?",
            params![attempt, runner.id, lease_until, id, attempt - 1],
        )?;
        Ok(if n == 1 { Claimed::Claimed } else { Claimed::Declined("it isn't waiting for that attempt") })
    })
}

/// A claimed attempt starts: its grant is set, and its deadline (its timeout and preparing, from
/// now). Fenced on the attempt, its holder and `claimed`.
pub fn start(db: &code_sql::Db, id: &str, attempt: i64, runner: &str, grant_hash: &str, lease_until: i64, deadline: i64) -> code_sql::Result<bool> {
    let n = db.execute(
        "UPDATE ci_runner_jobs SET state = 'running', grant_hash = ?, lease_until = ?, deadline = ? WHERE id = ? AND attempt = ? AND runner_id = ? AND state = 'claimed'",
        params![grant_hash, lease_until, deadline, id, attempt, runner],
    )?;
    Ok(n == 1)
}

/// A claimed attempt goes back to waiting (it can't go to that runner after all), fenced.
pub fn unclaim(db: &code_sql::Db, id: &str, attempt: i64, runner: &str) -> code_sql::Result<bool> {
    let n = db.execute(
        "UPDATE ci_runner_jobs SET state = 'waiting', runner_id = NULL, lease_until = NULL WHERE id = ? AND attempt = ? AND runner_id = ? AND state = 'claimed'",
        params![id, attempt, runner],
    )?;
    Ok(n == 1)
}

/// What a renewal found.
#[derive(Debug, PartialEq, Eq)]
pub enum Renewal {
    Renewed,
    /// roll stopped it (a cancel): the runner tears the job down.
    Cancelled,
    /// Not this runner's live attempt (lost, ended, another's).
    Gone,
}

pub fn renew(db: &code_sql::Db, id: &str, attempt: i64, runner: &str, lease_until: i64) -> code_sql::Result<Renewal> {
    db.write(|c| {
        let n = c.execute(
            "UPDATE ci_runner_jobs SET lease_until = ? WHERE id = ? AND attempt = ? AND runner_id = ? AND state IN ('claimed', 'running', 'stopping') AND deadline + ? > ?",
            params![lease_until, id, attempt, runner, lease_until - code_sql::now_ms(), code_sql::now_ms()],
        )?;
        let state: Option<(String, i64, Option<String>)> =
            c.query_row("SELECT state, attempt, runner_id FROM ci_runner_jobs WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        Ok(match state {
            // A person stopped it: the runner stops the job and sends what it printed, then its end.
            Some((s, a, Some(r))) if (s == "cancelled" || s == "stopping") && a == attempt && r == runner => Renewal::Cancelled,
            _ if n == 1 => Renewal::Renewed,
            _ => Renewal::Gone,
        })
    })
}

/// What an `ended` did.
#[derive(Debug, PartialEq, Eq)]
pub enum Ending {
    /// Taken: the run's result.
    Ended,
    /// The same attempt's end, already taken: answered, never counted again.
    Already,
    /// Not this runner's live attempt (lost to its lease, cancelled, another's): refused.
    Refused,
}

pub fn end(db: &code_sql::Db, id: &str, attempt: i64, runner: &str, end: &str) -> code_sql::Result<Ending> {
    db.write(|c| {
        let n = c.execute(
            "UPDATE ci_runner_jobs SET state = 'ended', ended_json = ?, grant_hash = NULL WHERE id = ? AND attempt = ? AND runner_id = ? AND state IN ('running', 'stopping')",
            params![end, id, attempt, runner],
        )?;
        if n == 1 {
            return Ok(Ending::Ended);
        }
        let state: Option<(String, i64, Option<String>)> =
            c.query_row("SELECT state, attempt, runner_id FROM ci_runner_jobs WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        Ok(match state {
            Some((s, a, Some(r))) if s == "ended" && a == attempt && r == runner => Ending::Already,
            _ => Ending::Refused,
        })
    })
}

/// Whether `grant_hash` opens attempt `attempt`'s tree now, read only (nothing spent): the attempt
/// is running, before its deadline, with fetches left. The job, when it does.
pub fn tree_grant(db: &code_sql::Db, id: &str, attempt: i64, grant_hash: &str) -> code_sql::Result<Option<JobRow>> {
    let Some(j) = job(db, id)? else { return Ok(None) };
    let fetches: i64 = db.query_row("SELECT tree_fetches FROM ci_runner_jobs WHERE id = ?", [id], |r| r.get(0))?;
    let live = j.state == "running" && j.attempt == attempt && j.grant_hash.as_deref() == Some(grant_hash) && code_sql::now_ms() < j.deadline && fetches < MAX_TREE_FETCHES;
    Ok(live.then_some(j))
}

/// Give up a claimed or started attempt this runner holds (its start failed): only that attempt,
/// never another's. Whether it was still this runner's to give up.
pub fn give_up(db: &code_sql::Db, id: &str, attempt: i64, runner: &str) -> code_sql::Result<bool> {
    let n = db.execute(
        "UPDATE ci_runner_jobs SET state = 'lost', grant_hash = NULL WHERE id = ? AND attempt = ? AND runner_id = ? AND state IN ('claimed', 'running')",
        params![id, attempt, runner],
    )?;
    Ok(n == 1)
}

/// One fetch of a live attempt's tree, taken in the same statement that checks its grant: the
/// attempt is running, before its deadline, and fetched fewer than [`MAX_TREE_FETCHES`] times.
/// The job, when it may be fetched now.
pub fn take_tree(db: &code_sql::Db, id: &str, attempt: i64, grant_hash: &str) -> code_sql::Result<Option<JobRow>> {
    let now = code_sql::now_ms();
    db.write(|c| {
        let n = c.execute(
            "UPDATE ci_runner_jobs SET tree_fetches = tree_fetches + 1 WHERE id = ? AND attempt = ? AND grant_hash = ? AND state = 'running' AND deadline > ? AND tree_fetches < ?",
            params![id, attempt, grant_hash, now, MAX_TREE_FETCHES],
        )?;
        if n != 1 {
            return Ok(None);
        }
        c.query_row(&format!("SELECT {JOB} FROM ci_runner_jobs WHERE id = ?"), [id], job_row).optional()
    })
}

/// Whether a job is still waiting for a claim (or being claimed).
pub fn still_waiting(db: &code_sql::Db, id: &str) -> code_sql::Result<bool> {
    Ok(db.query_row("SELECT state FROM ci_runner_jobs WHERE id = ?", [id], |r| r.get::<_, String>(0)).optional()?.is_some_and(|s| s == "waiting" || s == "claimed"))
}

/// Give an attempt up, fenced: only while it's still that attempt, live, and its lease (or its
/// deadline and a lease) has passed. Whether it was given up here.
pub fn lose(db: &code_sql::Db, id: &str, attempt: i64, now: i64, lease_ms: i64) -> code_sql::Result<bool> {
    let n = db.execute(
        "UPDATE ci_runner_jobs SET state = 'lost', grant_hash = NULL WHERE id = ? AND attempt = ? AND state IN ('claimed', 'running', 'stopping') AND (lease_until < ? OR deadline + ? < ?)",
        params![id, attempt, now, lease_ms, now],
    )?;
    Ok(n == 1)
}

/// Stop a job that hasn't ended (its run was dropped: a cancel, the queue's timeout). Waiting:
/// never offered again; running: its runner hears it at its next call.
pub fn cancel(db: &code_sql::Db, id: &str) -> code_sql::Result<()> {
    db.execute("UPDATE ci_runner_jobs SET state = 'cancelled', grant_hash = NULL WHERE id = ? AND state IN ('waiting', 'claimed', 'running', 'stopping')", [id])?;
    Ok(())
}

/// A runner's pass of a check on the default branch, kept only while the runner is still
/// enabled for the repo (one write: a disable in between voided it).
pub fn put_main(db: &code_sql::Db, repo: &str, check: &str, runner: &str, inputs: &str, changeset: &str) -> code_sql::Result<()> {
    db.write(|c| {
        let enabled: Option<String> = c.query_row("SELECT runner_id FROM ci_runner_repos WHERE repo_id = ? AND runner_id = ?", params![repo, runner], |r| r.get(0)).optional()?;
        if enabled.is_none() {
            return Ok(());
        }
        c.execute(
            "INSERT INTO ci_runner_main (repo_id, check_name, runner_id, inputs, changeset, at) VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (repo_id, check_name, runner_id) DO UPDATE SET inputs = excluded.inputs, changeset = excluded.changeset, at = excluded.at",
            params![repo, check, runner, inputs, changeset, code_sql::now_ms()],
        )?;
        Ok(())
    })
}

/// A runner's last pass of a check on the default branch: (inputs, changeset).
pub fn main_pass(db: &code_sql::Db, repo: &str, check: &str, runner: &str) -> code_sql::Result<Option<(String, String)>> {
    db.query_row("SELECT inputs, changeset FROM ci_runner_main WHERE repo_id = ? AND check_name = ? AND runner_id = ?", params![repo, check, runner], |r| Ok((r.get(0)?, r.get(1)?))).optional()
}

/// A person stopped a running attempt: its runner hears it at its next call, stops the job, and
/// may still send what it printed up to then and its end. Whether it was running.
pub fn stop(db: &code_sql::Db, id: &str, attempt: i64) -> code_sql::Result<bool> {
    Ok(db.execute("UPDATE ci_runner_jobs SET state = 'stopping' WHERE id = ? AND attempt = ? AND state = 'running'", params![id, attempt])? == 1)
}

/// Stop a job only while it still waits (a fallback to roll's own runner). Whether it did.
pub fn cancel_waiting(db: &code_sql::Db, id: &str) -> code_sql::Result<bool> {
    Ok(db.execute("UPDATE ci_runner_jobs SET state = 'cancelled' WHERE id = ? AND state = 'waiting'", [id])? == 1)
}

// ── passes ──

/// The newest pass `runner` kept on these inputs since `newer_than` (with `landing_only`, a
/// landing's).
pub fn pass(db: &code_sql::Db, repo: &str, check: &str, inputs: &str, newer_than: i64, landing_only: bool, runner: &str) -> code_sql::Result<Option<Pass>> {
    db.query_row(
        "SELECT tree, changeset, stage, at, landing, run FROM ci_runner_results WHERE repo_id = ? AND check_name = ? AND inputs = ? AND runner_id = ? AND at >= ? AND landing >= ? \
         ORDER BY landing DESC, at DESC LIMIT 1",
        params![repo, check, inputs, runner, newer_than, landing_only as i64],
        |r| Ok(Pass { tree: r.get(0)?, changeset: r.get(1)?, stage: r.get(2)?, at: r.get(3)?, landing: r.get::<_, i64>(4)? != 0, run: r.get(5)? }),
    )
    .optional()
}

/// Keep a pass of `runner`'s, only while the runner is still enabled for the repo (a disable in
/// between voided its passes; one kept after would undo that).
pub fn put_pass(db: &code_sql::Db, repo: &str, check: &str, inputs: &str, runner: &str, p: &Pass) -> code_sql::Result<()> {
    db.write(|c| {
        let enabled: Option<String> = c.query_row("SELECT runner_id FROM ci_runner_repos WHERE repo_id = ? AND runner_id = ?", params![repo, runner], |r| r.get(0)).optional()?;
        if enabled.is_none() {
            return Ok(());
        }
        c.execute(
            "INSERT INTO ci_runner_results (repo_id, check_name, landing, inputs, runner_id, tree, changeset, stage, at, run) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (repo_id, check_name, landing, inputs, runner_id) DO UPDATE SET tree = excluded.tree, changeset = excluded.changeset, stage = excluded.stage, at = excluded.at, run = excluded.run",
            params![repo, check, p.landing as i64, inputs, runner, p.tree, p.changeset, p.stage, p.at, p.run],
        )?;
        // Each runner keeps its newest few hundred per check and class, as roll's passes do.
        c.execute(
            "DELETE FROM ci_runner_results WHERE repo_id = ?1 AND check_name = ?2 AND landing = ?3 AND runner_id = ?4 AND inputs NOT IN \
             (SELECT inputs FROM ci_runner_results WHERE repo_id = ?1 AND check_name = ?2 AND landing = ?3 AND runner_id = ?4 ORDER BY at DESC LIMIT 256)",
            params![repo, check, p.landing as i64, runner],
        )?;
        Ok(())
    })
}
