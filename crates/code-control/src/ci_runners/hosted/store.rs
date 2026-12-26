//! roll's own machines for checks, in control.db: which there are, whose jobs each takes, and
//! what it's doing. Written when a machine is made, woken, put to sleep or deleted, never per
//! job.

use crate::ci_runners::share::{self, Asks, Turn};
use code_sql::{Conn, Db, OptionalExtension, Row, params};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ci_machines (
    id TEXT PRIMARY KEY,
    -- Its jobs are this repo's, with this secrets environment ('' for none), and no other's.
    repo_id TEXT NOT NULL,
    environment TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    -- The billing account whose plan it counts against.
    account TEXT NOT NULL,
    vcpus INTEGER NOT NULL,
    memory_mb INTEGER NOT NULL,
    -- sha256 of its token (rlcm_…); the token itself is never stored.
    token_hash TEXT NOT NULL,
    -- The machines service's id, once it answered.
    backend_id TEXT,
    -- making, up, waking (these three count as running), asleep, going (to be deleted)
    state TEXT NOT NULL,
    state_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    jobs INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS ci_machines_repo ON ci_machines (repo_id);
CREATE INDEX IF NOT EXISTS ci_machines_account ON ci_machines (account);
CREATE INDEX IF NOT EXISTS ci_machines_state ON ci_machines (state, state_at);
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Making,
    Up,
    Asleep,
    Waking,
    Going,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Making => "making",
            State::Up => "up",
            State::Asleep => "asleep",
            State::Waking => "waking",
            State::Going => "going",
        }
    }

    fn parse(s: &str) -> State {
        match s {
            "making" => State::Making,
            "up" => State::Up,
            "asleep" => State::Asleep,
            "waking" => State::Waking,
            _ => State::Going,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Machine {
    pub id: String,
    pub repo_id: String,
    pub environment: String,
    pub owner_id: String,
    pub account: String,
    pub vcpus: u32,
    pub memory_mb: u32,
    pub token_hash: String,
    pub backend_id: Option<String>,
    pub state: State,
    pub state_at: i64,
    pub created_at: i64,
    pub jobs: i64,
}

const COLS: &str = "id, repo_id, environment, owner_id, account, vcpus, memory_mb, token_hash, backend_id, state, state_at, created_at, jobs";

fn row(r: &Row<'_>) -> code_sql::Result<Machine> {
    Ok(Machine {
        id: r.get(0)?,
        repo_id: r.get(1)?,
        environment: r.get(2)?,
        owner_id: r.get(3)?,
        account: r.get(4)?,
        vcpus: r.get::<_, i64>(5)?.max(0) as u32,
        memory_mb: r.get::<_, i64>(6)?.max(0) as u32,
        token_hash: r.get(7)?,
        backend_id: r.get(8)?,
        state: State::parse(&r.get::<_, String>(9)?),
        state_at: r.get(10)?,
        created_at: r.get(11)?,
        jobs: r.get(12)?,
    })
}

pub fn get(db: &Db, id: &str) -> code_sql::Result<Option<Machine>> {
    db.query_row(&format!("SELECT {COLS} FROM ci_machines WHERE id = ?"), [id], row).optional()
}

pub fn of_repo(db: &Db, repo_id: &str) -> code_sql::Result<Vec<Machine>> {
    db.query(&format!("SELECT {COLS} FROM ci_machines WHERE repo_id = ? ORDER BY created_at, id"), [repo_id], row)
}

/// What nobody tends: to be deleted, asleep since before `asleep_before`, or of a repo that's
/// gone (`limit` at most).
pub fn stale(db: &Db, asleep_before: i64, limit: i64) -> code_sql::Result<Vec<Machine>> {
    let cols = COLS.split(", ").map(|c| format!("m.{c}")).collect::<Vec<_>>().join(", ");
    db.query(
        &format!(
            "SELECT {cols} FROM ci_machines m LEFT JOIN repos r ON r.id = m.repo_id \
             WHERE m.state = 'going' OR (m.state = 'asleep' AND m.state_at < ?) OR r.id IS NULL ORDER BY m.state_at LIMIT ?"
        ),
        params![asleep_before, limit],
        row,
    )
}

/// A new machine, when it's its account's turn and within what it may have ([`share::take`]).
pub fn insert(db: &Db, m: &Machine, asks: &Asks<'_>) -> code_sql::Result<Turn> {
    db.write(|c| {
        let turn = share::take(c, asks)?;
        if turn == Turn::Yes {
            c.execute(
                &format!("INSERT INTO ci_machines ({COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"),
                params![m.id, m.repo_id, m.environment, m.owner_id, m.account, i64::from(m.vcpus), i64::from(m.memory_mb), m.token_hash, m.backend_id, m.state.as_str(), m.state_at, m.created_at, m.jobs],
            )?;
        }
        Ok(turn)
    })
}

/// A sleeping machine starts to wake, on the same terms. `None`: it wasn't asleep any more.
pub fn wake(db: &Db, m: &Machine, asks: &Asks<'_>) -> code_sql::Result<Option<Turn>> {
    db.write(|c| {
        let turn = share::take(c, asks)?;
        if turn == Turn::Yes && c.execute("UPDATE ci_machines SET state = 'waking', state_at = ? WHERE id = ? AND state = 'asleep'", params![code_sql::now_ms(), m.id])? != 1 {
            return Ok(None);
        }
        Ok(Some(turn))
    })
}

/// `from` → `to`; whether it was in one of them.
pub fn turn(db: &Db, id: &str, from: &[State], to: State) -> code_sql::Result<bool> {
    let list = from.iter().map(|s| format!("'{}'", s.as_str())).collect::<Vec<_>>().join(", ");
    Ok(db.execute(&format!("UPDATE ci_machines SET state = ?, state_at = ? WHERE id = ? AND state IN ({list})"), params![to.as_str(), code_sql::now_ms(), id])? == 1)
}

/// It goes to sleep, having run `jobs` more; whether it was up.
pub fn sleep(db: &Db, id: &str, jobs: i64) -> code_sql::Result<bool> {
    Ok(db.execute("UPDATE ci_machines SET state = 'asleep', state_at = ?, jobs = jobs + ? WHERE id = ? AND state = 'up'", params![code_sql::now_ms(), jobs, id])? == 1)
}

/// The machines service made it. `false`: its row went meanwhile, and nothing stands for it.
pub fn made(db: &Db, id: &str, backend_id: &str) -> code_sql::Result<bool> {
    Ok(db.execute("UPDATE ci_machines SET backend_id = ? WHERE id = ?", params![backend_id, id])? == 1)
}

pub fn delete(db: &Db, id: &str) -> code_sql::Result<()> {
    db.execute("DELETE FROM ci_machines WHERE id = ?", [id])?;
    Ok(())
}

/// A repo moved to another owner or went: its machines go with it, in the caller's write.
pub(crate) fn forget_repo(c: &Conn<'_>, repo_id: &str) -> code_sql::Result<()> {
    c.execute("UPDATE ci_machines SET state = 'going', state_at = ? WHERE repo_id = ? AND state <> 'going'", params![code_sql::now_ms(), repo_id])?;
    Ok(())
}
