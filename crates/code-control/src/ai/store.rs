//! roll's reviewer in control.db: per-repo reviewer settings, the job queue, metered usage,
//! learnings, owners' own provider keys (sealed) and spending caps, paused changes.

use crate::db::{Db, now};
use anyhow::Result;
use code_sql::{Conn, OptionalExtension, Row, params};
use serde::Serialize;
use serde_json::Value;

/// How long a running job's claim lasts on the database's clock unless its node renews it (it
/// does every third of this).
pub const AI_JOB_LEASE_MS: i64 = 60_000;
/// Who claims jobs on a node that isn't part of a cluster.
pub const LOCAL: &str = "local";

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS reviewer_settings (
    repo_id TEXT PRIMARY KEY,
    settings TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS ai_jobs (
    id TEXT PRIMARY KEY,
    repo_id TEXT NOT NULL,
    change_id TEXT NOT NULL,
    -- review, command or preview_read
    kind TEXT NOT NULL,
    mode TEXT,
    -- Quoted: FULL is a reserved word in Postgres.
    "full" INTEGER NOT NULL DEFAULT 0,
    command TEXT,
    -- queued, running, done, failed or skipped
    state TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    -- Unix milliseconds: not before.
    run_at INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    review_id TEXT,
    requested_by TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    -- What a running job is doing (indexing, chunking, reviewing, verifying, posting).
    stage TEXT,
    -- {"groups_done", "groups_total"} while reviewing.
    progress TEXT
);
CREATE INDEX IF NOT EXISTS ai_jobs_state ON ai_jobs (state, run_at);
CREATE INDEX IF NOT EXISTS ai_jobs_change ON ai_jobs (change_id);
CREATE TABLE IF NOT EXISTS ai_usage (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    change_id TEXT,
    review_id TEXT,
    kind TEXT NOT NULL,
    mode TEXT NOT NULL,
    chosen_by TEXT NOT NULL,
    reasons TEXT NOT NULL,
    speed TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    key_source TEXT NOT NULL,
    files_reviewed INTEGER NOT NULL,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_write_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    provider_cost_usd REAL,
    list_usd REAL NOT NULL,
    price_usd REAL NOT NULL,
    free INTEGER NOT NULL,
    capped INTEGER NOT NULL,
    human_author INTEGER NOT NULL,
    author TEXT NOT NULL,
    public INTEGER NOT NULL,
    month TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS ai_usage_owner_month ON ai_usage (owner_id, month);
CREATE TABLE IF NOT EXISTS ai_learnings (
    id TEXT PRIMARY KEY,
    repo_id TEXT NOT NULL,
    path TEXT,
    text TEXT NOT NULL,
    source TEXT NOT NULL,
    created_by TEXT NOT NULL,
    thread_id TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS ai_learnings_repo ON ai_learnings (repo_id);
CREATE TABLE IF NOT EXISTS owner_review_providers (
    owner_id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    base_url TEXT,
    model TEXT,
    secondary_model TEXT,
    -- Empty for a roll secrets reference (key_ref).
    key_sealed TEXT NOT NULL,
    key_last4 TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    -- roll://ENV[/folder]/KEY, read as key_maker (who chose it, as roll secrets returned it).
    key_ref TEXT,
    key_maker TEXT
);
CREATE TABLE IF NOT EXISTS owner_billing (
    owner_id TEXT PRIMARY KEY,
    monthly_cap_usd REAL,
    on_cap TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS ai_paused (
    change_id TEXT PRIMARY KEY,
    paused_by TEXT NOT NULL,
    paused_at INTEGER NOT NULL
);
-- Hosted spend (and free public reviews) held by jobs still running, on any node: inserted in
-- the transaction that checks the cap, deleted in the one that meters the job (or when it ends
-- without being metered). A running job renews its row; a dead node's rows lapse at expires_at.
CREATE TABLE IF NOT EXISTS ai_reservations (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    month TEXT NOT NULL,
    usd REAL NOT NULL,
    free INTEGER NOT NULL,
    -- Unix milliseconds on the database's clock.
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS ai_reservations_owner ON ai_reservations (owner_id, month);
-- One row per owner that reservations lock while they check the cap (they take turns).
CREATE TABLE IF NOT EXISTS ai_owner_locks (
    owner_id TEXT PRIMARY KEY,
    n INTEGER NOT NULL
);
"#;

#[derive(Clone, Debug, Serialize)]
pub struct Job {
    pub id: String,
    pub repo_id: String,
    pub change_id: String,
    pub kind: String,
    pub mode: Option<String>,
    pub full: bool,
    #[serde(skip)]
    pub command: Option<Value>,
    pub state: String,
    pub attempts: u32,
    pub error: Option<String>,
    pub review_id: Option<String>,
    pub requested_by: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// `queued | indexing | chunking | reviewing | verifying | posting | done | failed`.
    pub stage: String,
    /// `{groups_done, groups_total}` once the diff is split into groups.
    pub progress: Option<Value>,
}

pub(crate) const JOB_COLS: &str = "id, repo_id, change_id, kind, mode, \"full\", command, state, attempts, error, review_id, requested_by, created_at, updated_at, stage, progress";

/// The stage a job shows: a running job's own, otherwise what its state says.
fn stage_of(state: &str, stored: Option<String>) -> String {
    match state {
        "running" => stored.unwrap_or_else(|| "chunking".into()),
        "queued" => "queued".into(),
        "failed" => "failed".into(),
        _ => "done".into(),
    }
}

pub(crate) fn job_row(r: &Row<'_>) -> code_sql::Result<Job> {
    Ok(Job {
        id: r.get(0)?,
        repo_id: r.get(1)?,
        change_id: r.get(2)?,
        kind: r.get(3)?,
        mode: r.get(4)?,
        full: r.get::<_, i64>(5)? != 0,
        command: r.get::<_, Option<String>>(6)?.and_then(|s| serde_json::from_str(&s).ok()),
        state: r.get(7)?,
        attempts: r.get::<_, i64>(8)? as u32,
        error: r.get(9)?,
        review_id: r.get(10)?,
        requested_by: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
        stage: stage_of(&r.get::<_, String>(7)?, r.get(14)?),
        progress: r.get::<_, Option<String>>(15)?.and_then(|s| serde_json::from_str(&s).ok()),
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct Learning {
    pub id: String,
    pub repo_id: String,
    pub path: Option<String>,
    pub text: String,
    /// `command` (`@roll don't flag …`), `resolved` (a roll thread resolved with a reason),
    /// `dismissed` (a roll review dismissed with a reason) or `api`.
    pub source: String,
    pub created_by: String,
    pub thread: Option<String>,
    pub created_at: i64,
}

fn learning_row(r: &Row<'_>) -> code_sql::Result<Learning> {
    Ok(Learning {
        id: r.get(0)?,
        repo_id: r.get(1)?,
        path: r.get(2)?,
        text: r.get(3)?,
        source: r.get(4)?,
        created_by: r.get(5)?,
        thread: r.get(6)?,
        created_at: r.get(7)?,
    })
}

/// An owner's own provider (the key stays sealed).
#[derive(Clone, Debug)]
pub struct OwnerProvider {
    pub provider: String,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub secondary_model: Option<String>,
    pub key: OwnerKey,
    pub updated_at: i64,
}

/// Where an owner's provider key is: sealed here, or in roll secrets.
#[derive(Clone, Debug)]
pub enum OwnerKey {
    Sealed { sealed: String, last4: String },
    /// `roll://…`, read as `maker` (who chose it: only roll's control plane writes it), its rights
    /// looked up again on every read.
    Reference { reference: String, maker: String },
}

#[derive(Clone, Debug, Serialize)]
pub struct Billing {
    pub monthly_cap_usd: Option<f64>,
    /// `pause`, `byok_fallback` or `standard_only`.
    pub on_cap: String,
    pub updated_at: Option<i64>,
}

/// One metered review, reply or late preview read.
#[derive(Clone, Debug, Serialize)]
pub struct UsageRow {
    pub id: String,
    pub owner_id: String,
    pub repo_id: String,
    pub change_id: Option<String>,
    pub review_id: Option<String>,
    pub kind: String,
    pub mode: String,
    pub chosen_by: String,
    pub reasons: Vec<String>,
    pub speed: String,
    pub provider: String,
    pub model: String,
    pub key_source: String,
    pub files_reviewed: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_read_tokens: u64,
    pub provider_cost_usd: Option<f64>,
    pub list_usd: f64,
    pub price_usd: f64,
    pub free: bool,
    pub capped: bool,
    pub human_author: bool,
    pub author: String,
    pub public: bool,
    pub month: String,
    pub created_at: i64,
}

const USAGE_COLS: &str = "id, owner_id, repo_id, change_id, review_id, kind, mode, chosen_by, reasons, speed, provider, model, key_source, files_reviewed, \
    input_tokens, output_tokens, cache_write_tokens, cache_read_tokens, provider_cost_usd, list_usd, price_usd, free, capped, human_author, author, public, month, created_at";

fn usage_row(r: &Row<'_>) -> code_sql::Result<UsageRow> {
    Ok(UsageRow {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        repo_id: r.get(2)?,
        change_id: r.get(3)?,
        review_id: r.get(4)?,
        kind: r.get(5)?,
        mode: r.get(6)?,
        chosen_by: r.get(7)?,
        reasons: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
        speed: r.get(9)?,
        provider: r.get(10)?,
        model: r.get(11)?,
        key_source: r.get(12)?,
        files_reviewed: r.get::<_, i64>(13)? as u32,
        input_tokens: r.get::<_, i64>(14)? as u64,
        output_tokens: r.get::<_, i64>(15)? as u64,
        cache_write_tokens: r.get::<_, i64>(16)? as u64,
        cache_read_tokens: r.get::<_, i64>(17)? as u64,
        provider_cost_usd: r.get(18)?,
        list_usd: r.get(19)?,
        price_usd: r.get(20)?,
        free: r.get::<_, i64>(21)? != 0,
        capped: r.get::<_, i64>(22)? != 0,
        human_author: r.get::<_, i64>(23)? != 0,
        author: r.get(24)?,
        public: r.get::<_, i64>(25)? != 0,
        month: r.get(26)?,
        created_at: r.get(27)?,
    })
}

impl Db {
    // ── settings ──

    pub fn reviewer_settings(&self, repo_id: &str) -> Result<Option<Value>> {
        let s: Option<String> = self.sql().query_row("SELECT settings FROM reviewer_settings WHERE repo_id = ?", [repo_id], |r| r.get(0)).optional()?;
        Ok(s.and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub fn set_reviewer_settings(&self, repo_id: &str, v: &Value) -> Result<()> {
        self.sql().execute(
            "INSERT INTO reviewer_settings (repo_id, settings, updated_at) VALUES (?, ?, ?) \
             ON CONFLICT (repo_id) DO UPDATE SET settings = excluded.settings, updated_at = excluded.updated_at",
            params![repo_id, v.to_string(), now()],
        )?;
        Ok(())
    }

    // ── jobs ──

    #[allow(clippy::too_many_arguments)]
    pub fn insert_ai_job(&self, id: &str, repo_id: &str, change_id: &str, kind: &str, mode: Option<&str>, full: bool, command: Option<&Value>, by: Option<&str>) -> Result<()> {
        let t = now();
        self.sql().execute_waking("roll_ai_jobs",
            "INSERT INTO ai_jobs (id, repo_id, change_id, kind, mode, \"full\", command, state, requested_by, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, 'queued', ?, ?, ?)",
            params![id, repo_id, change_id, kind, mode, full as i64, command.map(|c| c.to_string()), by, t, t],
        )?;
        Ok(())
    }

    /// A queued review of the change, if one is waiting (a new revision folds into it).
    pub fn queued_review_job(&self, change_id: &str) -> Result<Option<Job>> {
        Ok(self
            .sql()
            .query_row(&format!("SELECT {JOB_COLS} FROM ai_jobs WHERE change_id = ? AND kind = 'review' AND state = 'queued' ORDER BY rowid LIMIT 1"), [change_id], job_row)
            .optional()?)
    }

    /// Queue the read of a change's preview results that came after its review, unless one waits
    /// already or a review does (it reads them itself). One write, so reports arriving together
    /// queue one read; `false` when nothing was queued.
    pub fn queue_preview_read(&self, id: &str, repo_id: &str, change_id: &str, by: &str) -> Result<bool> {
        let t = now();
        self.write(|c| {
            let waiting: i64 = c.query_row(
                "SELECT COUNT(*) FROM ai_jobs WHERE change_id = ? AND state = 'queued' AND kind IN ('review', 'preview_read')",
                [change_id],
                |r| r.get(0),
            )?;
            if waiting > 0 {
                return Ok(false);
            }
            c.wake("roll_ai_jobs");
            c.execute(
                "INSERT INTO ai_jobs (id, repo_id, change_id, kind, state, requested_by, created_at, updated_at) VALUES (?, ?, ?, 'preview_read', 'queued', ?, ?, ?)",
                params![id, repo_id, change_id, by, t, t],
            )?;
            Ok(true)
        })
    }

    pub fn ai_job(&self, id: &str) -> Result<Option<Job>> {
        Ok(self.sql().query_row(&format!("SELECT {JOB_COLS} FROM ai_jobs WHERE id = ?"), [id], job_row).optional()?)
    }

    /// Up to `n` jobs that may run now (none of their change's running), oldest first.
    pub fn due_ai_jobs(&self, n: usize) -> Result<Vec<Job>> {
        let ms = crate::db::now_ms();
        Ok(self.sql().query(
            &format!(
                "SELECT {JOB_COLS} FROM ai_jobs WHERE state = 'queued' AND run_at <= ? \
                 AND NOT EXISTS (SELECT 1 FROM ai_jobs o WHERE o.change_id = ai_jobs.change_id AND o.state = 'running') ORDER BY created_at, rowid LIMIT ?"
            ),
            params![ms, crate::db::limit(n)],
            job_row,
        )?)
    }

    /// Take a queued job; `false` if someone else did, or another job of its change is running
    /// (one at a time per change, so a re-review sees the review before it).
    pub fn claim_ai_job(&self, id: &str) -> Result<bool> {
        self.claim_ai_job_as(id, LOCAL)
    }

    /// [`claim_ai_job`](Self::claim_ai_job) for the node `by`, which holds the claim for
    /// [`AI_JOB_LEASE_MS`] on the database's clock and renews it while the job runs.
    pub fn claim_ai_job_as(&self, id: &str, by: &str) -> Result<bool> {
        let until = self.sql().now_ms()? + AI_JOB_LEASE_MS;
        Ok(self.sql().execute(
            "UPDATE ai_jobs SET state = 'running', stage = NULL, progress = NULL, attempts = attempts + 1, claimed_by = ?, lease_until = ?, updated_at = ? \
             WHERE id = ? AND state = 'queued' \
             AND NOT EXISTS (SELECT 1 FROM ai_jobs o WHERE o.change_id = ai_jobs.change_id AND o.state = 'running')",
            params![by, until, now(), id],
        )? == 1)
    }

    /// Extend a running job's claim; `false` if `by` doesn't hold it any more (it lapsed and
    /// the job was queued again, or it finished).
    pub fn renew_ai_job(&self, id: &str, by: &str) -> Result<bool> {
        let until = self.sql().now_ms()? + AI_JOB_LEASE_MS;
        Ok(self.sql().execute("UPDATE ai_jobs SET lease_until = ? WHERE id = ? AND state = 'running' AND claimed_by = ?", params![until, id, by])? == 1)
    }

    // Don't start a serializable recovery write when there's no expired claim.
    pub(super) fn lapsed_ai_job(&self) -> Result<bool> {
        Ok(self.sql().query_row("SELECT EXISTS (SELECT 1 FROM ai_jobs WHERE state = 'running' AND (lease_until IS NULL OR lease_until < ?))", [self.sql().now_ms()?], |r| r.get(0))?)
    }

    pub(super) fn ai_delay(&self, round_started: i64) -> Result<std::time::Duration> {
        let now = crate::db::now_ms();
        let next = self.sql().query_row("SELECT MIN(due) FROM (
            SELECT MIN(run_at) AS due FROM ai_jobs WHERE state = 'queued' AND run_at > ?
            UNION ALL SELECT MIN(lease_until) FROM ai_jobs WHERE state = 'running' AND lease_until >= ?
        ) timers", [round_started, round_started], |r| r.get(0))?;
        Ok(code_sql::Worker::delay(next, now))
    }

    /// Running jobs whose claim lapsed (their node died or lost the database) go back in line:
    /// of the repos in `repos` (the ones a node owns), or every repo.
    pub fn requeue_lapsed_ai_jobs(&self, repos: Option<&[String]>) -> Result<usize> {
        let now_db = self.sql().now_ms()?;
        let sql = "UPDATE ai_jobs SET state = 'queued', claimed_by = NULL, lease_until = NULL, updated_at = ? \
                   WHERE state = 'running' AND (lease_until IS NULL OR lease_until < ?)";
        let Some(repos) = repos else { return Ok(self.sql().execute(sql, params![now(), now_db])?) };
        let mut n = 0;
        for chunk in repos.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let mut p: Vec<code_sql::Value> = vec![code_sql::Value::Int(now()), code_sql::Value::Int(now_db)];
            p.extend(chunk.iter().map(|r| code_sql::Value::Text(r.clone())));
            n += self.sql().execute(&format!("{sql} AND repo_id IN ({marks})"), p)?;
        }
        Ok(n)
    }

    /// A repo just taken over: its running jobs that aren't `by`'s go back in line at once (their
    /// node gave the repo up, or died with it).
    pub fn requeue_ai_jobs_of(&self, repo_id: &str, by: &str) -> Result<usize> {
        Ok(self.sql().execute(
            "UPDATE ai_jobs SET state = 'queued', claimed_by = NULL, lease_until = NULL, updated_at = ? \
             WHERE repo_id = ? AND state = 'running' AND (claimed_by IS NULL OR claimed_by <> ?)",
            params![now(), repo_id, by],
        )?)
    }

    /// What a running job is doing now.
    pub fn set_ai_stage(&self, id: &str, stage: &str, progress: Option<&Value>) -> Result<()> {
        self.sql().execute(
            "UPDATE ai_jobs SET stage = ?, progress = COALESCE(?, progress), updated_at = ? WHERE id = ? AND state = 'running'",
            params![stage, progress.map(|p| p.to_string()), now(), id],
        )?;
        Ok(())
    }

    pub fn finish_ai_job(&self, id: &str, state: &str, error: Option<&str>, review_id: Option<&str>) -> Result<()> {
        self.sql().execute(
            "UPDATE ai_jobs SET state = ?, error = ?, review_id = COALESCE(?, review_id), updated_at = ? WHERE id = ?",
            params![state, error, review_id, now(), id],
        )?;
        Ok(())
    }

    /// [`finish_ai_job`](Self::finish_ai_job) by the node holding the claim; `false` (nothing
    /// written) if it doesn't hold it any more.
    pub fn finish_ai_job_as(&self, id: &str, by: &str, state: &str, error: Option<&str>, review_id: Option<&str>) -> Result<bool> {
        Ok(self.sql().execute(
            "UPDATE ai_jobs SET state = ?, error = ?, review_id = COALESCE(?, review_id), claimed_by = NULL, lease_until = NULL, updated_at = ? \
             WHERE id = ? AND state = 'running' AND claimed_by = ?",
            params![state, error, review_id, now(), id, by],
        )? == 1)
    }

    /// [`retry_ai_job`](Self::retry_ai_job) by the node holding the claim.
    pub fn retry_ai_job_as(&self, id: &str, by: &str, error: &str, run_at_ms: i64) -> Result<bool> {
        Ok(self.sql().execute_waking("roll_ai_jobs",
            "UPDATE ai_jobs SET state = 'queued', error = ?, run_at = ?, claimed_by = NULL, lease_until = NULL, updated_at = ? \
             WHERE id = ? AND state = 'running' AND claimed_by = ?",
            params![error, run_at_ms, now(), id, by],
        )? == 1)
    }

    /// Put a failed attempt back in line, not before `run_at_ms`.
    pub fn retry_ai_job(&self, id: &str, error: &str, run_at_ms: i64) -> Result<()> {
        self.sql().execute_waking("roll_ai_jobs", "UPDATE ai_jobs SET state = 'queued', error = ?, run_at = ?, updated_at = ? WHERE id = ?", params![error, run_at_ms, now(), id])?;
        Ok(())
    }

    /// After a restart of a node that isn't part of a cluster (it ran every job): jobs that were
    /// running start over. A cluster node re-queues only lapsed claims
    /// ([`requeue_lapsed_ai_jobs`](Self::requeue_lapsed_ai_jobs)) and the jobs of repos it takes
    /// over ([`requeue_ai_jobs_of`](Self::requeue_ai_jobs_of)).
    pub fn requeue_running_ai_jobs(&self) -> Result<usize> {
        Ok(self.sql().execute("UPDATE ai_jobs SET state = 'queued', claimed_by = NULL, lease_until = NULL, updated_at = ? WHERE state = 'running'", [now()])?)
    }

    /// `(queued, running)` for a repo, and its latest finished job.
    pub fn ai_job_summary(&self, repo_id: &str) -> Result<(u64, u64, Option<Job>)> {
        let c = self.sql();
        let n = |state: &str| c.query_row("SELECT COUNT(*) FROM ai_jobs WHERE repo_id = ? AND state = ?", params![repo_id, state], |r| r.get::<_, i64>(0)).map(|x| x as u64);
        let (q, r) = (n("queued")?, n("running")?);
        let last = c
            .query_row(
                &format!("SELECT {JOB_COLS} FROM ai_jobs WHERE repo_id = ? AND state IN ('done', 'failed', 'skipped') ORDER BY updated_at DESC, rowid DESC LIMIT 1"),
                [repo_id],
                job_row,
            )
            .optional()?;
        Ok((q, r, last))
    }

    pub fn change_ai_jobs(&self, change_id: &str) -> Result<Vec<Job>> {
        Ok(self.sql().query(&format!("SELECT {JOB_COLS} FROM ai_jobs WHERE change_id = ? ORDER BY rowid"), [change_id], job_row)?)
    }

    // ── paused ──

    pub fn set_ai_paused(&self, change_id: &str, by: Option<&str>) -> Result<()> {
        match by {
            Some(b) => self.sql().execute(
                "INSERT INTO ai_paused (change_id, paused_by, paused_at) VALUES (?, ?, ?) \
                 ON CONFLICT (change_id) DO UPDATE SET paused_by = excluded.paused_by, paused_at = excluded.paused_at",
                params![change_id, b, now()],
            )?,
            None => self.sql().execute("DELETE FROM ai_paused WHERE change_id = ?", [change_id])?,
        };
        Ok(())
    }

    pub fn ai_paused(&self, change_id: &str) -> Result<bool> {
        Ok(self.sql().query_row("SELECT COUNT(*) FROM ai_paused WHERE change_id = ?", [change_id], |r| r.get::<_, i64>(0))? > 0)
    }

    // ── usage ──

    pub fn insert_usage(&self, u: &UsageRow) -> Result<()> {
        self.meter(u, None)
    }

    /// Record a metered job and release its reservation, in one transaction: a crash can
    /// neither count the job twice (metered and still held) nor lose the record.
    pub(crate) fn meter(&self, u: &UsageRow, reservation: Option<&str>) -> Result<()> {
        self.write(|c| {
            insert_usage_on(c, u)?;
            if let Some(id) = reservation {
                c.execute("DELETE FROM ai_reservations WHERE id = ?", [id])?;
            }
            Ok(())
        })
    }

    // ── reservations ──

    /// Reserve a job's price for an owner if the month's metered spend, plus what running jobs
    /// on every node hold, plus the price stays within `cap` (`None`: no cap). `price` prices
    /// the job given the free public reviews used, counting the ones running jobs claimed, so
    /// two jobs can't both take the last free one. `now_ms` is the database's clock; the
    /// reservation lapses `ttl_ms` later unless renewed. `None` when the cap refuses it.
    ///
    /// Reservations for one owner take turns on the owner's `ai_owner_locks` row (read
    /// committed, so a busy owner's jobs wait in line instead of failing serialization over and
    /// over), and read metered spend and holds in one statement, so one snapshot: a job metered
    /// meanwhile (usage written and its hold deleted in one transaction) is counted exactly once.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reserve_ai(
        &self,
        id: &str,
        owner_id: &str,
        month: &str,
        cap: Option<f64>,
        now_ms: i64,
        ttl_ms: i64,
        price: &dyn Fn(u32) -> code_review::pricing::Price,
    ) -> Result<Option<code_review::pricing::Price>> {
        Ok(self.sql().write_with(code_sql::Isolation::ReadCommitted, |c| -> code_sql::Result<_> {
            c.execute(
                "INSERT INTO ai_owner_locks (owner_id, n) VALUES (?, 1) ON CONFLICT (owner_id) DO UPDATE SET n = excluded.n",
                [owner_id],
            )?;
            // Lapsed holds (a node died while its jobs ran) are gone for good.
            c.execute("DELETE FROM ai_reservations WHERE owner_id = ? AND expires_at <= ?", params![owner_id, now_ms])?;
            let (spent, free_used, held_usd, held_free): (f64, i64, f64, i64) = c.query_row(
                "SELECT (SELECT COALESCE(SUM(price_usd), 0) FROM ai_usage WHERE owner_id = ?1 AND month = ?2), \
                        (SELECT COUNT(*) FROM ai_usage WHERE owner_id = ?1 AND month = ?2 AND free = 1), \
                        (SELECT COALESCE(SUM(usd), 0) FROM ai_reservations WHERE owner_id = ?1 AND month = ?2), \
                        (SELECT COUNT(*) FROM ai_reservations WHERE owner_id = ?1 AND month = ?2 AND free = 1)",
                params![owner_id, month],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            let p = price((free_used as u32).saturating_add(held_free as u32));
            if let Some(cap) = cap
                && spent + held_usd + p.charged_usd > cap + 1e-9
            {
                return Ok(None);
            }
            c.execute(
                "INSERT INTO ai_reservations (id, owner_id, month, usd, free, expires_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![id, owner_id, month, p.charged_usd, p.free as i64, now_ms + ttl_ms, now()],
            )?;
            Ok(Some(p))
        })?)
    }

    /// Spend and free public reviews held right now by running jobs for an owner, on every
    /// node (lapsed holds don't count). `now_ms` is the database's clock.
    pub fn reserved(&self, owner_id: &str, now_ms: i64) -> Result<(f64, u32)> {
        let c = self.sql();
        let usd: f64 = c.query_row("SELECT COALESCE(SUM(usd), 0) FROM ai_reservations WHERE owner_id = ? AND expires_at > ?", params![owner_id, now_ms], |r| r.get(0))?;
        let free: i64 =
            c.query_row("SELECT COUNT(*) FROM ai_reservations WHERE owner_id = ? AND expires_at > ? AND free = 1", params![owner_id, now_ms], |r| r.get(0))?;
        Ok((usd, free as u32))
    }
}

/// Keep a running job's reservation until `expires_at`; `false` if it's gone.
pub(crate) fn renew_reservation(sql: &code_sql::Db, id: &str, expires_at: i64) -> code_sql::Result<bool> {
    Ok(sql.execute("UPDATE ai_reservations SET expires_at = ? WHERE id = ?", params![expires_at, id])? == 1)
}

pub(crate) fn release_reservation(sql: &code_sql::Db, id: &str) -> code_sql::Result<()> {
    sql.execute("DELETE FROM ai_reservations WHERE id = ?", [id])?;
    Ok(())
}

fn insert_usage_on(c: &Conn<'_>, u: &UsageRow) -> code_sql::Result<()> {
    {
        c.execute(
            &format!("INSERT INTO ai_usage ({USAGE_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"),
            params![
                u.id,
                u.owner_id,
                u.repo_id,
                u.change_id,
                u.review_id,
                u.kind,
                u.mode,
                u.chosen_by,
                serde_json::to_string(&u.reasons).unwrap_or_else(|_| "[]".into()),
                u.speed,
                u.provider,
                u.model,
                u.key_source,
                u.files_reviewed as i64,
                u.input_tokens as i64,
                u.output_tokens as i64,
                u.cache_write_tokens as i64,
                u.cache_read_tokens as i64,
                u.provider_cost_usd,
                u.list_usd,
                u.price_usd,
                u.free as i64,
                u.capped as i64,
                u.human_author as i64,
                u.author,
                u.public as i64,
                u.month,
                u.created_at
            ],
        )?;
    }
    Ok(())
}

/// The month so far on `c`: charged total, free public reviews used, and this author's hosted
/// standard charges.
fn usage_month_on(c: &Conn<'_>, owner_id: &str, month: &str, author: &str) -> code_sql::Result<(f64, u32, f64)> {
    let total: f64 = c.query_row("SELECT COALESCE(SUM(price_usd), 0) FROM ai_usage WHERE owner_id = ? AND month = ?", params![owner_id, month], |r| r.get(0))?;
    let free: i64 = c.query_row("SELECT COUNT(*) FROM ai_usage WHERE owner_id = ? AND month = ? AND free = 1", params![owner_id, month], |r| r.get(0))?;
    let author_std: f64 = c.query_row(
        "SELECT COALESCE(SUM(price_usd), 0) FROM ai_usage WHERE owner_id = ? AND month = ? AND author = ? AND human_author = 1 \
         AND kind = 'review' AND mode = 'standard' AND key_source = 'hosted'",
        params![owner_id, month, author],
        |r| r.get(0),
    )?;
    Ok((total, free as u32, author_std))
}

impl Db {
    pub fn usage_rows(&self, owner_id: &str, month: &str) -> Result<Vec<UsageRow>> {
        Ok(self.sql().query(
            &format!("SELECT {USAGE_COLS} FROM ai_usage WHERE owner_id = ? AND month = ? ORDER BY created_at DESC, rowid DESC"),
            params![owner_id, month],
            usage_row,
        )?)
    }

    /// The month so far: charged total, free public reviews used, and this author's hosted
    /// standard charges.
    pub fn usage_month(&self, owner_id: &str, month: &str, author: &str) -> Result<(f64, u32, f64)> {
        Ok(self.sql().read(|c| usage_month_on(c, owner_id, month, author))?)
    }

    // ── learnings ──

    #[allow(clippy::too_many_arguments)]
    pub fn insert_learning(&self, id: &str, repo_id: &str, path: Option<&str>, text: &str, source: &str, by: &str, thread: Option<&str>) -> Result<()> {
        self.sql().execute(
            "INSERT INTO ai_learnings (id, repo_id, path, text, source, created_by, thread_id, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![id, repo_id, path, text, source, by, thread, now()],
        )?;
        Ok(())
    }

    pub fn learnings(&self, repo_id: &str) -> Result<Vec<Learning>> {
        Ok(self.sql().query(
            "SELECT id, repo_id, path, text, source, created_by, thread_id, created_at FROM ai_learnings WHERE repo_id = ? ORDER BY id",
            [repo_id],
            learning_row,
        )?)
    }

    pub fn delete_learning(&self, repo_id: &str, id: &str) -> Result<bool> {
        Ok(self.sql().execute("DELETE FROM ai_learnings WHERE repo_id = ? AND id = ?", params![repo_id, id])? == 1)
    }

    pub fn learning_for_thread(&self, thread_id: &str) -> Result<bool> {
        Ok(self.sql().query_row("SELECT COUNT(*) FROM ai_learnings WHERE thread_id = ?", [thread_id], |r| r.get::<_, i64>(0))? > 0)
    }

    // ── owners' providers and billing ──

    pub fn owner_provider(&self, owner_id: &str) -> Result<Option<OwnerProvider>> {
        Ok(self
            .sql()
            .query_row(
                "SELECT provider, base_url, model, secondary_model, key_sealed, key_last4, updated_at, key_ref, key_maker FROM owner_review_providers WHERE owner_id = ?",
                [owner_id],
                |r| {
                    let key = match (r.get::<_, Option<String>>(7)?, r.get::<_, Option<String>>(8)?) {
                        (Some(reference), Some(maker)) => OwnerKey::Reference { reference, maker },
                        _ => OwnerKey::Sealed { sealed: r.get(4)?, last4: r.get(5)? },
                    };
                    Ok(OwnerProvider { provider: r.get(0)?, base_url: r.get(1)?, model: r.get(2)?, secondary_model: r.get(3)?, key, updated_at: r.get(6)? })
                },
            )
            .optional()?)
    }

    pub fn set_owner_provider(&self, owner_id: &str, p: Option<&OwnerProvider>) -> Result<()> {
        match p {
            Some(p) => {
                let (sealed, last4, reference, maker) = match &p.key {
                    OwnerKey::Sealed { sealed, last4 } => (sealed.as_str(), last4.as_str(), None, None),
                    OwnerKey::Reference { reference, maker } => ("", "", Some(reference.as_str()), Some(maker.as_str())),
                };
                self.sql().execute(
                    "INSERT INTO owner_review_providers (owner_id, provider, base_url, model, secondary_model, key_sealed, key_last4, updated_at, key_ref, key_maker) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (owner_id) DO UPDATE SET provider = excluded.provider, base_url = excluded.base_url, \
                     model = excluded.model, secondary_model = excluded.secondary_model, key_sealed = excluded.key_sealed, \
                     key_last4 = excluded.key_last4, updated_at = excluded.updated_at, key_ref = excluded.key_ref, key_maker = excluded.key_maker",
                    params![owner_id, p.provider, p.base_url, p.model, p.secondary_model, sealed, last4, now(), reference, maker],
                )?
            }
            None => self.sql().execute("DELETE FROM owner_review_providers WHERE owner_id = ?", [owner_id])?,
        };
        Ok(())
    }

    pub fn billing(&self, owner_id: &str) -> Result<Billing> {
        Ok(self
            .sql()
            .query_row("SELECT monthly_cap_usd, on_cap, updated_at FROM owner_billing WHERE owner_id = ?", [owner_id], |r| {
                Ok(Billing { monthly_cap_usd: r.get(0)?, on_cap: r.get(1)?, updated_at: Some(r.get(2)?) })
            })
            .optional()?
            .unwrap_or(Billing { monthly_cap_usd: None, on_cap: "pause".into(), updated_at: None }))
    }

    pub fn set_billing(&self, owner_id: &str, cap: Option<f64>, on_cap: &str) -> Result<()> {
        self.sql().execute(
            "INSERT INTO owner_billing (owner_id, monthly_cap_usd, on_cap, updated_at) VALUES (?, ?, ?, ?) \
             ON CONFLICT (owner_id) DO UPDATE SET monthly_cap_usd = excluded.monthly_cap_usd, on_cap = excluded.on_cap, updated_at = excluded.updated_at",
            params![owner_id, cap, on_cap, now()],
        )?;
        Ok(())
    }

    // ── what the author did lately (for `auto`) ──

    /// The author's changes reverted, and ejected from the queue, since `since`.
    pub fn author_history(&self, repo_id: &str, author: &str, since: i64) -> Result<(u32, u32)> {
        let c = self.sql();
        let reverts: i64 = c.query_row(
            "SELECT COUNT(*) FROM changes r WHERE r.repo_id = ?1 AND r.created_at >= ?3 AND lower(r.title) LIKE 'revert: %' \
             AND EXISTS (SELECT 1 FROM changes o WHERE o.repo_id = ?1 AND o.author = ?2 AND r.title = 'Revert: ' || o.title)",
            params![repo_id, author, since],
            |r| r.get(0),
        )?;
        let ejected: i64 = c.query_row(
            "SELECT COUNT(*) FROM queue_entries q JOIN changes c ON c.id = q.change_id WHERE c.repo_id = ? AND c.author = ? AND q.state = 'ejected' AND q.enqueued_at >= ?",
            params![repo_id, author, since],
            |r| r.get(0),
        )?;
        Ok((reverts as u32, ejected as u32))
    }

    // ── reviews' `ai` ──

    pub fn set_review_ai(&self, review_id: &str, ai: &Value) -> Result<()> {
        self.sql().execute("UPDATE reviews SET ai = ? WHERE id = ?", params![ai.to_string(), review_id])?;
        Ok(())
    }

    /// A late preview read onto a review: its record and its lines in the body, together.
    pub fn set_review_read(&self, review_id: &str, ai: &Value, body: &str) -> Result<()> {
        self.sql().execute("UPDATE reviews SET ai = ?, body = ?, updated_at = ? WHERE id = ?", params![ai.to_string(), body, now(), review_id])?;
        Ok(())
    }
}
