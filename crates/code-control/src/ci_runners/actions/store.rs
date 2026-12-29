//! GitHub Actions on roll's machines, in control.db: whose GitHub organisations use it, and one
//! row per job's machine, from when it's asked for until it's deleted. Not one per call: a job
//! writes its row four times or so in its life.

use crate::ci_runners::share::{self, Asks, Turn};
use code_sql::{Conn, Db, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS gh_actions (
    installation_id INTEGER PRIMARY KEY,
    owner_id TEXT NOT NULL,
    turned_on_by TEXT NOT NULL,
    turned_on_at INTEGER NOT NULL,
    -- Turned off: what GitHub and roll have for it is being taken away, then the row goes.
    going INTEGER NOT NULL DEFAULT 0,
    -- What GitHub last refused, in words; NULL while it works.
    problem TEXT
);
CREATE INDEX IF NOT EXISTS gh_actions_owner ON gh_actions (owner_id);
CREATE TABLE IF NOT EXISTS gh_runners (
    id TEXT PRIMARY KEY,
    -- '' and 0 of a machine that waits booted for whoever has a job next.
    installation_id INTEGER NOT NULL,
    owner_id TEXT NOT NULL,
    -- The billing account whose plan it counts against.
    account TEXT NOT NULL,
    label TEXT NOT NULL,
    vcpus INTEGER NOT NULL,
    -- sha256 of its token (rlca_…); the token itself is never stored.
    token_hash TEXT NOT NULL,
    -- The machines service's id, once it answered.
    backend_id TEXT,
    -- spare, making (a job's, until it takes one), busy, going (to be deleted)
    state TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    state_at INTEGER NOT NULL,
    -- What GitHub calls its runner, and that runner's config, sealed, until the job started.
    name TEXT,
    jit TEXT,
    -- Its job.
    repo TEXT,
    run_id INTEGER,
    started_at INTEGER,
    -- What it may read and write in the cache, once GitHub said what its run is.
    scope TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS gh_runners_name ON gh_runners (name) WHERE name IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS gh_runners_token ON gh_runners (token_hash);
CREATE INDEX IF NOT EXISTS gh_runners_set ON gh_runners (installation_id, label);
CREATE INDEX IF NOT EXISTS gh_runners_account ON gh_runners (account);
CREATE INDEX IF NOT EXISTS gh_runners_state ON gh_runners (state, state_at);
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Spare,
    Making,
    Busy,
    Going,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Spare => "spare",
            State::Making => "making",
            State::Busy => "busy",
            State::Going => "going",
        }
    }

    fn parse(s: &str) -> State {
        match s {
            "spare" => State::Spare,
            "making" => State::Making,
            "busy" => State::Busy,
            _ => State::Going,
        }
    }
}

/// An organisation on GitHub whose jobs run here.
#[derive(Clone, Debug)]
pub struct On {
    pub installation: u64,
    pub owner_id: String,
    /// Its name on GitHub; `None` once roll's App left it, or it's another roll owner's now.
    pub account: Option<String>,
    pub going: bool,
    pub problem: Option<String>,
}

/// The cache as a job may use it (`ci_cache::Scope`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reach {
    pub write: String,
    pub read: Vec<String>,
    pub trusted: bool,
}

#[derive(Clone, Debug)]
pub struct Runner {
    pub id: String,
    pub installation: u64,
    pub owner_id: String,
    pub account: String,
    pub label: String,
    pub vcpus: u32,
    pub token_hash: String,
    pub backend_id: Option<String>,
    pub state: State,
    pub created_at: i64,
    pub state_at: i64,
    pub name: Option<String>,
    pub jit: Option<String>,
    pub repo: Option<String>,
    pub run_id: Option<i64>,
    pub started_at: Option<i64>,
    pub scope: Option<String>,
}

const COLS: &str = "id, installation_id, owner_id, account, label, vcpus, token_hash, backend_id, state, created_at, state_at, name, jit, repo, run_id, started_at, scope";

fn row(r: &Row<'_>) -> code_sql::Result<Runner> {
    Ok(Runner {
        id: r.get(0)?,
        installation: r.get::<_, i64>(1)? as u64,
        owner_id: r.get(2)?,
        account: r.get(3)?,
        label: r.get(4)?,
        vcpus: r.get::<_, i64>(5)?.max(0) as u32,
        token_hash: r.get(6)?,
        backend_id: r.get(7)?,
        state: State::parse(&r.get::<_, String>(8)?),
        created_at: r.get(9)?,
        state_at: r.get(10)?,
        name: r.get(11)?,
        jit: r.get(12)?,
        repo: r.get(13)?,
        run_id: r.get(14)?,
        started_at: r.get(15)?,
        scope: r.get(16)?,
    })
}

// ── whose ──

const ON: &str = "SELECT a.installation_id, a.owner_id, b.account, a.going, a.problem FROM gh_actions a \
                  LEFT JOIN github_bindings b ON b.installation_id = a.installation_id AND b.owner_id = a.owner_id";

fn on_row(r: &Row<'_>) -> code_sql::Result<On> {
    Ok(On { installation: r.get::<_, i64>(0)? as u64, owner_id: r.get(1)?, account: r.get(2)?, going: r.get::<_, i64>(3)? != 0, problem: r.get(4)? })
}

pub fn all_on(db: &Db) -> code_sql::Result<Vec<On>> {
    db.query(ON, (), on_row)
}

pub fn on_of_owner(db: &Db, owner_id: &str) -> code_sql::Result<Vec<On>> {
    db.query(&format!("{ON} WHERE a.owner_id = ?"), [owner_id], on_row)
}

/// A GitHub account an owner is connected to, and whether its jobs run here.
pub struct Account {
    pub owner_id: String,
    pub account: String,
    pub on: bool,
}

/// Every one there is, an owner's together.
pub fn accounts(db: &Db) -> code_sql::Result<Vec<Account>> {
    db.query(
        "SELECT b.owner_id, b.account, a.owner_id IS NOT NULL FROM github_bindings b \
         LEFT JOIN gh_actions a ON a.installation_id = b.installation_id AND a.owner_id = b.owner_id AND a.going = 0 ORDER BY b.owner_id, b.account",
        (),
        |r| Ok(Account { owner_id: r.get(0)?, account: r.get(1)?, on: r.get(2)? }),
    )
}

/// In the caller's write.
pub fn turn_on(c: &Conn<'_>, installation: u64, owner_id: &str, by: &str) -> code_sql::Result<()> {
    c.execute(
        "INSERT INTO gh_actions (installation_id, owner_id, turned_on_by, turned_on_at) VALUES (?, ?, ?, ?) \
         ON CONFLICT (installation_id) DO UPDATE SET owner_id = excluded.owner_id, turned_on_by = excluded.turned_on_by, turned_on_at = excluded.turned_on_at, going = 0, problem = NULL",
        params![installation as i64, owner_id, by, code_sql::now_ms()],
    )?;
    Ok(())
}

pub fn turn_off(c: &Conn<'_>, installation: u64, owner_id: &str) -> code_sql::Result<bool> {
    Ok(c.execute("UPDATE gh_actions SET going = 1 WHERE installation_id = ? AND owner_id = ? AND going = 0", params![installation as i64, owner_id])? == 1)
}

/// Everything of a turned off one is taken away.
pub fn gone(db: &Db, installation: u64) -> code_sql::Result<()> {
    db.execute("DELETE FROM gh_actions WHERE installation_id = ? AND (going = 1 OR NOT EXISTS (SELECT 1 FROM github_bindings b WHERE b.installation_id = gh_actions.installation_id AND b.owner_id = gh_actions.owner_id))", [installation as i64])?;
    Ok(())
}

pub fn problem(db: &Db, installation: u64, what: Option<&str>) -> code_sql::Result<()> {
    db.execute("UPDATE gh_actions SET problem = ? WHERE installation_id = ?", params![what, installation as i64])?;
    Ok(())
}

// ── machines ──

pub fn by_id(db: &Db, id: &str) -> code_sql::Result<Option<Runner>> {
    db.query_row(&format!("SELECT {COLS} FROM gh_runners WHERE id = ?"), [id], row).optional()
}

pub fn by_token(db: &Db, hash: &str, id: &str) -> code_sql::Result<Option<Runner>> {
    Ok(by_id(db, id)?.filter(|r| r.token_hash == hash && r.state != State::Going))
}

pub fn by_hash(db: &Db, hash: &str) -> code_sql::Result<Option<Runner>> {
    db.query_row(&format!("SELECT {COLS} FROM gh_runners WHERE token_hash = ? AND state <> 'going'"), [hash], row).optional()
}

pub fn by_name(db: &Db, name: &str) -> code_sql::Result<Option<Runner>> {
    db.query_row(&format!("SELECT {COLS} FROM gh_runners WHERE name = ?"), [name], row).optional()
}

/// Machines of a label with a job, or for one.
pub fn count(db: &Db, installation: u64, label: &str) -> code_sql::Result<u32> {
    let n: i64 = db.query_row("SELECT COUNT(*) FROM gh_runners WHERE installation_id = ? AND label = ? AND state IN ('making', 'busy')", params![installation as i64, label], |r| r.get(0))?;
    Ok(n.max(0) as u32)
}

/// Whether one of `label`'s machines is still being made, so may yet be refused.
pub fn any_making(db: &Db, installation: u64, label: &str) -> code_sql::Result<bool> {
    let n: i64 = db.query_row("SELECT COUNT(*) FROM gh_runners WHERE installation_id = ? AND label = ? AND state = 'making'", params![installation as i64, label], |r| r.get(0))?;
    Ok(n > 0)
}

/// An owner's machines by label: those with a job, and those on their way to one.
pub fn counts(db: &Db, owner_id: &str) -> code_sql::Result<Vec<(String, u32, u32)>> {
    db.query(
        "SELECT label, SUM(CASE WHEN state = 'busy' THEN 1 ELSE 0 END), SUM(CASE WHEN state = 'making' THEN 1 ELSE 0 END) FROM gh_runners WHERE owner_id = ? AND state IN ('making', 'busy') GROUP BY label",
        [owner_id],
        |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u32, r.get::<_, i64>(2)? as u32)),
    )
}

/// A machine for a job, when it's its account's turn and within what it may have
/// ([`share::take`]; `Err` is what it waits for): one that waits booted when there is one (`true` with
/// its id), else the row of a new one.
pub fn insert(db: &Db, new: &Runner, asks: &Asks<'_>) -> code_sql::Result<Result<(String, bool), Turn>> {
    db.write(|c| {
        let turn = share::take(c, asks)?;
        if turn != Turn::Yes {
            return Ok(Err(turn));
        }
        let spare: Option<String> = c.query_row("SELECT id FROM gh_runners WHERE state = 'spare' AND vcpus = ? AND backend_id IS NOT NULL ORDER BY created_at, id LIMIT 1", [i64::from(new.vcpus)], |r| r.get(0)).optional()?;
        if let Some(id) = spare
            && c.execute(
                "UPDATE gh_runners SET state = 'making', state_at = ?, installation_id = ?, owner_id = ?, account = ?, label = ? WHERE id = ? AND state = 'spare'",
                params![new.state_at, new.installation as i64, new.owner_id, new.account, new.label, id],
            )? == 1
        {
            return Ok(Ok((id, true)));
        }
        put(c, new)?;
        Ok(Ok((new.id.clone(), false)))
    })
}

/// A machine that waits booted, unless there are `most` of its size.
pub fn insert_spare(db: &Db, new: &Runner, most: u32) -> code_sql::Result<bool> {
    db.write(|c| {
        let there: i64 = c.query_row("SELECT COUNT(*) FROM gh_runners WHERE state = 'spare' AND vcpus = ?", [i64::from(new.vcpus)], |r| r.get(0))?;
        if there >= i64::from(most) {
            return Ok(false);
        }
        put(c, new)?;
        Ok(true)
    })
}

fn put(c: &Conn<'_>, r: &Runner) -> code_sql::Result<()> {
    c.execute(
        "INSERT INTO gh_runners (id, installation_id, owner_id, account, label, vcpus, token_hash, state, created_at, state_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![r.id, r.installation as i64, r.owner_id, r.account, r.label, i64::from(r.vcpus), r.token_hash, r.state.as_str(), r.created_at, r.state_at],
    )?;
    Ok(())
}

/// The machines service made it. `false`: it was let go meanwhile.
pub fn made(db: &Db, id: &str, backend_id: &str) -> code_sql::Result<bool> {
    db.execute("UPDATE gh_runners SET backend_id = ? WHERE id = ?", params![backend_id, id])?;
    Ok(by_id(db, id)?.is_some_and(|r| r.state != State::Going))
}

/// What GitHub will call its runner: written before GitHub is asked for it.
pub fn named(db: &Db, id: &str, name: &str) -> code_sql::Result<bool> {
    Ok(db.execute("UPDATE gh_runners SET name = ? WHERE id = ? AND state = 'making'", params![name, id])? == 1)
}

pub fn ready(db: &Db, id: &str, jit: &str) -> code_sql::Result<bool> {
    Ok(db.execute("UPDATE gh_runners SET jit = ? WHERE id = ? AND state = 'making'", params![jit, id])? == 1)
}

/// Its runner took a job. The first word counts: GitHub may say it again.
pub fn started(db: &Db, id: &str, repo: &str, run_id: i64, at: i64) -> code_sql::Result<bool> {
    Ok(db.execute("UPDATE gh_runners SET state = 'busy', state_at = ?, jit = NULL, repo = ?, run_id = ?, started_at = ? WHERE id = ? AND state = 'making'", params![code_sql::now_ms(), repo, run_id, at, id])? == 1)
}

pub fn reaches(db: &Db, id: &str, scope: &Reach) -> code_sql::Result<()> {
    db.execute("UPDATE gh_runners SET scope = ? WHERE id = ?", params![serde_json::to_string(scope).unwrap_or_default(), id])?;
    Ok(())
}

/// It's over, or let go: what its job came to goes on its owner's bill in the same write, once.
/// Whether it was this call that ended it.
pub fn finish(db: &Db, id: &str, at: i64, billed: bool) -> code_sql::Result<bool> {
    /// GitHub ends a job after five days.
    const LONGEST: i64 = 5 * 86_400_000;
    db.write(|c| {
        let Some(r) = c.query_row(&format!("SELECT {COLS} FROM gh_runners WHERE id = ?"), [id], row).optional()? else { return Ok(false) };
        if r.state == State::Going || c.execute("UPDATE gh_runners SET state = 'going', state_at = ?, jit = NULL WHERE id = ? AND state <> 'going'", params![code_sql::now_ms(), id])? != 1 {
            return Ok(false);
        }
        if let (Some(repo), Some(from)) = (&r.repo, r.started_at) {
            let id = format!("github:{}", repo.to_ascii_lowercase());
            crate::ci::bill::add(c, billed.then_some((r.owner_id.as_str(), id.as_str(), repo.as_str(), (at - from).clamp(0, LONGEST) * i64::from(r.vcpus) * 1000)))?;
        }
        Ok(true)
    })
}

/// A repository's time on one day: thousandths of a vCPU by milliseconds.
pub struct Ran {
    pub owner_id: String,
    pub repo: String,
    /// Days since 1970, UTC.
    pub day: i64,
    pub millicpu_ms: i64,
    /// When its last job ended, to ten minutes.
    pub last_at: i64,
}

/// What those owners' GitHub jobs have run since `from`, a repository and a day at a time.
pub fn ran(db: &Db, owners: &[String], from: i64) -> code_sql::Result<Vec<Ran>> {
    const DAY: i64 = 86_400_000;
    let mut out = Vec::new();
    for owner in owners {
        out.extend(db.query(
            &format!("SELECT owner_id, MAX(repo_name), at_ms / {DAY}, SUM(millicpu_ms), MAX(at_ms) FROM ci_blocks WHERE owner_id = ? AND at_ms >= ? AND repo_id LIKE 'github:%' GROUP BY owner_id, repo_id, at_ms / {DAY} ORDER BY 3, 2"),
            params![owner, from],
            |r| Ok(Ran { owner_id: r.get(0)?, repo: r.get(1)?, day: r.get(2)?, millicpu_ms: r.get(3)?, last_at: r.get(4)? }),
        )?);
    }
    Ok(out)
}

/// An owner's jobs that run now, by repository.
pub fn running(db: &Db, owner_id: &str) -> code_sql::Result<Vec<(String, i64)>> {
    db.query("SELECT repo, COUNT(*) FROM gh_runners WHERE owner_id = ? AND state = 'busy' AND repo IS NOT NULL GROUP BY repo ORDER BY repo", [owner_id], |r| Ok((r.get(0)?, r.get(1)?)))
}

/// vCPU-milliseconds an owner's jobs have run that haven't ended yet: on no bill so far.
pub fn unbilled(db: &Db, owner_id: &str) -> code_sql::Result<i64> {
    let (vcpus, since): (i64, i64) = db.query_row(
        "SELECT COALESCE(SUM(vcpus), 0), COALESCE(SUM(vcpus * started_at), 0) FROM gh_runners WHERE owner_id = ? AND state = 'busy' AND started_at IS NOT NULL",
        [owner_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((code_sql::now_ms() * vcpus - since).max(0))
}

pub fn delete(db: &Db, id: &str) -> code_sql::Result<()> {
    db.execute("DELETE FROM gh_runners WHERE id = ?", [id])?;
    Ok(())
}

pub fn in_state(db: &Db, state: State, before: i64, limit: i64) -> code_sql::Result<Vec<Runner>> {
    db.query(&format!("SELECT {COLS} FROM gh_runners WHERE state = ? AND state_at <= ? ORDER BY state_at, id LIMIT ?"), params![state.as_str(), before, limit], row)
}

pub fn of_installation(db: &Db, installation: u64) -> code_sql::Result<Vec<Runner>> {
    db.query(&format!("SELECT {COLS} FROM gh_runners WHERE installation_id = ? AND state <> 'going'"), [installation as i64], row)
}
