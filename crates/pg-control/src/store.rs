//! Control-plane state, through `code-sql`: a SQLite file on one node (`<home>/state.db`), the
//! system database (`ROLL_SYSTEM_DATABASE`, schema `postgres_control`) in a cluster, so every node
//! sees one catalog. Small, synchronous queries.

use crate::compute::Ports;
use crate::ids::now;
use code_sql::{Conn, Db, OptionalExtension, PgOptions, Row, Target, params};
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub pg_version: u32,
    pub region: String,
    #[serde(skip)]
    pub password: String,
    pub created_at: i64,
    /// Point-in-time restore window.
    pub history_retention_s: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalState {
    /// Data is on this host's disk (and in object storage).
    Local,
    /// Data lives only in object storage; the next start restores it.
    Evicted,
}

#[derive(Clone, Debug, Serialize)]
pub struct Branch {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub created_at: i64,
    pub local_state: LocalState,
    /// The data directory holds a restore that finishes on the next start.
    pub pending_recovery: bool,
    /// Point in time this branch was forked at, when created from history.
    pub parent_at: Option<i64>,
    /// Name of the current local data directory. Every restore goes to a fresh directory that
    /// is swapped in when complete, so a path is never reused.
    #[serde(skip)]
    pub data_dir: Option<String>,
    /// The password of the branch's own role (named as the branch's id), when it has one
    /// (`roles.rs`). Never serialized: it's in `app_connection_uri`.
    #[serde(skip)]
    pub app_password: Option<String>,
}

impl Branch {
    pub fn dir_name(&self) -> &str {
        self.data_dir.as_deref().unwrap_or(&self.id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointState {
    Starting,
    Running,
    Suspended,
}

impl EndpointState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Suspended => "suspended",
        }
    }
    fn parse(s: &str) -> Self {
        match s {
            "starting" => Self::Starting,
            "running" => Self::Running,
            _ => Self::Suspended,
        }
    }
}

pub const READ_WRITE: &str = "read_write";
pub const READ_ONLY: &str = "read_only";

#[derive(Clone, Debug, Serialize)]
pub struct Endpoint {
    pub id: String,
    pub project_id: String,
    pub branch_id: String,
    /// `read_write` (the branch primary) or `read_only` (a replica).
    pub kind: String,
    pub state: EndpointState,
    pub min_cu: f64,
    pub max_cu: f64,
    /// Current size, moved between min and max by the autoscaler.
    pub cu: f64,
    pub suspend_timeout_s: i64,
    pub host_port: Option<u16>,
    /// Where its compute's pooler is published, while it runs one (the pooled URL's port;
    /// docs/postgres/pooled-url.md, "Phase 2b").
    #[serde(skip)]
    pub pooled_port: Option<u16>,
    pub last_active: i64,
    pub created_at: i64,
    /// Replicas: name of the current local data directory.
    #[serde(skip)]
    pub data_dir: Option<String>,
}

impl Endpoint {
    pub fn is_primary(&self) -> bool {
        self.kind == READ_WRITE
    }
    pub fn dir_name(&self) -> &str {
        self.data_dir.as_deref().unwrap_or(&self.id)
    }
}

pub struct ComputeSegment {
    pub cu: f64,
    pub started_at: i64,
    pub ended_at: Option<i64>,
}

pub struct StorageSample {
    pub branch_id: String,
    pub tier: String,
    pub at: i64,
    pub bytes: i64,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct WalPosition {
    pub timeline: u32,
    pub flush_lsn: u64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct BaseImage {
    pub id: String,
    pub branch_id: String,
    /// `online` (pg_basebackup of a running compute) or `snapshot` (cold copy of a stopped one).
    pub kind: String,
    pub key: String,
    pub timeline: u32,
    /// Recovery from this image needs WAL from `start_lsn`…
    pub start_lsn: u64,
    /// …and is consistent at `end_lsn`.
    pub end_lsn: u64,
    /// The branch's durable WAL position when the image was taken.
    pub flush_lsn: u64,
    pub created_at: i64,
    pub bytes: i64,
}

/// A decoy role (roll secrets' Postgres decoys) as the proxy sees it at a login.
#[derive(Clone, Debug)]
pub struct DecoyAt {
    pub project_id: String,
    /// The SCRAM salt the proxy answers its logins with (base64 of 16 bytes).
    pub salt: String,
    pub pg_version: u32,
    /// The endpoint's compute is up (on this host port): a real login wouldn't wait for it.
    pub running: Option<u16>,
}

/// A compute image's answers as learned: `answers` (JSON of `pg_proxy::decoy::Answers`) `None`
/// when the decoy can't match it.
pub struct ComputeAnswers {
    pub image: String,
    pub image_id: String,
    pub answers: Option<String>,
}

/// A branch's schema as of its compute's last sleep (`schema.rs`): JSON as the API answers it.
pub struct KeptSchema {
    /// Unix seconds.
    pub as_of: i64,
    pub tables: String,
    /// What each listed table is made of, by its oid; `None`: too much to keep.
    pub parts: Option<String>,
}

/// What a branch's Postgres counted, as of its compute's last sleep (`insights.rs`): JSON.
pub struct KeptAnswer {
    /// Unix seconds.
    pub as_of: i64,
    pub answer: String,
}

pub struct Store {
    db: Db,
}

/// The catalog's tables, in SQLite's dialect (translated for Postgres). Expand-only: every node
/// may run it at once, and an older node keeps working on a newer schema.
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS projects (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, pg_version INTEGER NOT NULL, region TEXT NOT NULL,
  password TEXT NOT NULL, created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS branches (
  id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  name TEXT NOT NULL, parent_id TEXT, created_at INTEGER NOT NULL, UNIQUE (project_id, name)
);
CREATE TABLE IF NOT EXISTS endpoints (
  id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  branch_id TEXT NOT NULL REFERENCES branches(id) ON DELETE CASCADE, kind TEXT NOT NULL,
  state TEXT NOT NULL, min_cu REAL NOT NULL, max_cu REAL NOT NULL, cu REAL NOT NULL,
  suspend_timeout_s INTEGER NOT NULL, host_port INTEGER, last_active INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS compute_segments (
  id INTEGER PRIMARY KEY AUTOINCREMENT, endpoint_id TEXT NOT NULL, project_id TEXT NOT NULL,
  cu REAL NOT NULL, started_at INTEGER NOT NULL, ended_at INTEGER
);
CREATE INDEX IF NOT EXISTS compute_segments_project ON compute_segments (project_id, started_at);
CREATE TABLE IF NOT EXISTS storage_samples (
  branch_id TEXT NOT NULL, project_id TEXT NOT NULL, at INTEGER NOT NULL, bytes INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS storage_samples_project ON storage_samples (project_id, at);
CREATE TABLE IF NOT EXISTS wal_positions (
  branch_id TEXT PRIMARY KEY, timeline INTEGER NOT NULL, flush_lsn INTEGER NOT NULL, updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS lsn_index (branch_id TEXT NOT NULL, at INTEGER NOT NULL, timeline INTEGER NOT NULL, lsn INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS lsn_index_branch ON lsn_index (branch_id, at);
CREATE TABLE IF NOT EXISTS base_images (
  id TEXT PRIMARY KEY, branch_id TEXT NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL,
  timeline INTEGER NOT NULL, start_lsn INTEGER NOT NULL, end_lsn INTEGER NOT NULL, flush_lsn INTEGER NOT NULL,
  created_at INTEGER NOT NULL, bytes INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS base_images_branch ON base_images (branch_id, created_at);
-- A branch's schema, read while its compute sleeps (`KeptSchema`).
CREATE TABLE IF NOT EXISTS branch_schemas (
  branch_id TEXT PRIMARY KEY REFERENCES branches(id) ON DELETE CASCADE, as_of INTEGER NOT NULL,
  tables TEXT NOT NULL, parts TEXT
);
-- What its Postgres counted, the same way (`KeptAnswer`).
CREATE TABLE IF NOT EXISTS branch_insights (
  branch_id TEXT NOT NULL REFERENCES branches(id) ON DELETE CASCADE, what TEXT NOT NULL, as_of INTEGER NOT NULL,
  answer TEXT NOT NULL, PRIMARY KEY (branch_id, what)
);
-- Decoy roles (roll secrets' Postgres decoys): refused by the proxy on every endpoint of the
-- project, keyed for the one read each login makes.
CREATE TABLE IF NOT EXISTS decoy_roles (
  project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE, role TEXT NOT NULL,
  salt TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (project_id, role)
) WITHOUT ROWID;
-- What each compute image answers before a password is checked (`pg_proxy::decoy::learn`),
-- for decoy roles; `answers` NULL: the decoy can't say what it says. `image_id` is the image
-- it was learned from, for a reference that can move.
CREATE TABLE IF NOT EXISTS compute_answers (
  image TEXT PRIMARY KEY, image_id TEXT NOT NULL, pg_version INTEGER NOT NULL, answers TEXT,
  learned_at INTEGER NOT NULL
) WITHOUT ROWID;
-- Who is learning an image ahead of any login, until when (one node at a time).
CREATE TABLE IF NOT EXISTS compute_answer_claims (image TEXT PRIMARY KEY, holder TEXT NOT NULL, until INTEGER NOT NULL) WITHOUT ROWID;
"#;

/// Later columns: catalogs from before them have the tables without.
const COLUMNS: &[(&str, &str, &str)] = &[
    ("projects", "history_retention_s", "INTEGER NOT NULL DEFAULT 604800"),
    ("branches", "local_state", "TEXT NOT NULL DEFAULT 'local'"),
    ("branches", "pending_recovery", "INTEGER NOT NULL DEFAULT 0"),
    ("branches", "parent_at", "INTEGER"),
    ("storage_samples", "tier", "TEXT NOT NULL DEFAULT 'local'"),
    ("branches", "data_dir", "TEXT"),
    ("endpoints", "data_dir", "TEXT"),
    ("branches", "app_password", "TEXT"),
    // The compute's pooler port, beside its Postgres port (the pooled URL).
    ("endpoints", "pooled_port", "INTEGER"),
];

/// The Postgres schema (namespace) of the catalog in the system database.
pub const PG_SCHEMA: &str = "postgres_control";

fn project_row(r: &Row) -> code_sql::Result<Project> {
    Ok(Project {
        id: r.get(0)?,
        name: r.get(1)?,
        pg_version: r.get(2)?,
        region: r.get(3)?,
        password: r.get(4)?,
        created_at: r.get(5)?,
        history_retention_s: r.get(6)?,
    })
}

fn branch_row(r: &Row) -> code_sql::Result<Branch> {
    Ok(Branch {
        id: r.get(0)?,
        project_id: r.get(1)?,
        name: r.get(2)?,
        parent_id: r.get(3)?,
        created_at: r.get(4)?,
        local_state: if r.get::<_, String>(5)? == "evicted" { LocalState::Evicted } else { LocalState::Local },
        pending_recovery: r.get(6)?,
        parent_at: r.get(7)?,
        data_dir: r.get(8)?,
        app_password: r.get(9)?,
    })
}

fn endpoint_row(r: &Row) -> code_sql::Result<Endpoint> {
    Ok(Endpoint {
        id: r.get(0)?,
        project_id: r.get(1)?,
        branch_id: r.get(2)?,
        kind: r.get(3)?,
        state: EndpointState::parse(&r.get::<_, String>(4)?),
        min_cu: r.get(5)?,
        max_cu: r.get(6)?,
        cu: r.get(7)?,
        suspend_timeout_s: r.get(8)?,
        host_port: r.get(9)?,
        last_active: r.get(10)?,
        created_at: r.get(11)?,
        data_dir: r.get(12)?,
        pooled_port: r.get(13)?,
    })
}

fn base_row(r: &Row) -> code_sql::Result<BaseImage> {
    Ok(BaseImage {
        id: r.get(0)?,
        branch_id: r.get(1)?,
        kind: r.get(2)?,
        key: r.get(3)?,
        timeline: r.get(4)?,
        start_lsn: r.get::<_, i64>(5)? as u64,
        end_lsn: r.get::<_, i64>(6)? as u64,
        flush_lsn: r.get::<_, i64>(7)? as u64,
        created_at: r.get(8)?,
        bytes: r.get(9)?,
    })
}

const PROJECT_COLS: &str = "id, name, pg_version, region, password, created_at, history_retention_s";
const BRANCH_COLS: &str =
    "id, project_id, name, parent_id, created_at, local_state, pending_recovery, parent_at, data_dir, app_password";
const ENDPOINT_COLS: &str = "id, project_id, branch_id, kind, state, min_cu, max_cu, cu, suspend_timeout_s, host_port, \
     last_active, created_at, data_dir, pooled_port";
const BASE_COLS: &str = "id, branch_id, kind, key, timeline, start_lsn, end_lsn, flush_lsn, created_at, bytes";

impl Store {
    pub fn open(target: &Target, options: PgOptions) -> anyhow::Result<Self> {
        Self::on(match target {
            Target::Postgres { url, schema } => Db::connect(url, schema, options)?,
            Target::Sqlite(_) => Db::open(target)?,
        })
    }

    /// The catalog on an open database (creating or extending its tables).
    pub fn on(db: Db) -> anyhow::Result<Self> {
        db.ensure_schema(SCHEMA)?;
        for (table, column, decl) in COLUMNS {
            db.add_column(table, column, decl)?;
        }
        Ok(Self { db })
    }

    fn read<T>(&self, f: impl FnMut(&Conn<'_>) -> code_sql::Result<T>) -> anyhow::Result<T> {
        Ok(self.db.read(f)?)
    }

    /// One transaction, run again when it lost a conflict: `f` only touches the database.
    fn write<T>(&self, f: impl FnMut(&Conn<'_>) -> code_sql::Result<T>) -> anyhow::Result<T> {
        Ok(self.db.write(f)?)
    }

    // ── projects ──

    pub fn insert_project(&self, p: &Project) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                &format!("INSERT INTO projects ({PROJECT_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"),
                params![p.id, p.name, p.pg_version, p.region, p.password, p.created_at, p.history_retention_s],
            )
            .map(drop)
        })
    }

    pub fn projects(&self) -> anyhow::Result<Vec<Project>> {
        self.read(|c| {
            c.query(&format!("SELECT {PROJECT_COLS} FROM projects ORDER BY created_at"), params![], project_row)
        })
    }

    pub fn project(&self, id: &str) -> anyhow::Result<Option<Project>> {
        self.read(|c| {
            c.query_row(&format!("SELECT {PROJECT_COLS} FROM projects WHERE id = ?1"), [id], project_row)
                .optional()
        })
    }

    pub fn set_history_retention(&self, id: &str, seconds: i64) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute("UPDATE projects SET history_retention_s = ?2 WHERE id = ?1", params![id, seconds]).map(drop)
        })
    }

    pub fn delete_project(&self, id: &str) -> anyhow::Result<()> {
        self.write(|c| {
            for table in ["compute_segments", "storage_samples"] {
                c.execute(&format!("DELETE FROM {table} WHERE project_id = ?1"), [id])?;
            }
            for table in ["wal_positions", "lsn_index", "base_images", "branch_schemas", "branch_insights"] {
                c.execute(
                    &format!("DELETE FROM {table} WHERE branch_id IN (SELECT id FROM branches WHERE project_id = ?1)"),
                    [id],
                )?;
            }
            c.execute("DELETE FROM projects WHERE id = ?1", [id]).map(drop)
        })
    }

    // ── decoy roles ──

    pub fn insert_decoy_role(&self, project_id: &str, role: &str, salt: &str) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                "INSERT INTO decoy_roles (project_id, role, salt, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![project_id, role, salt, now()],
            )
            .map(drop)
        })
    }

    pub fn is_decoy_role(&self, project_id: &str, role: &str) -> anyhow::Result<bool> {
        self.read(|c| {
            c.query_row("SELECT 1 FROM decoy_roles WHERE project_id = ?1 AND role = ?2", [project_id, role], |_| Ok(()))
                .optional()
                .map(|r| r.is_some())
        })
    }

    pub fn delete_decoy_role(&self, project_id: &str, role: &str) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute("DELETE FROM decoy_roles WHERE project_id = ?1 AND role = ?2", [project_id, role]).map(drop)
        })
    }

    /// `role` at `endpoint`, if it's a decoy of the endpoint's project: the proxy asks on every
    /// login, so it's one statement over three primary keys.
    pub fn decoy_at(&self, endpoint_id: &str, role: &str) -> anyhow::Result<Option<DecoyAt>> {
        self.read(|c| {
            c.prepare_cached(
                "SELECT d.project_id, d.salt, p.pg_version, e.state, e.host_port FROM endpoints e \
                 JOIN decoy_roles d ON d.project_id = e.project_id AND d.role = ?2 \
                 JOIN projects p ON p.id = e.project_id WHERE e.id = ?1",
            )?
            .query_row([endpoint_id, role], |r| {
                Ok(DecoyAt {
                    project_id: r.get(0)?,
                    salt: r.get(1)?,
                    pg_version: r.get(2)?,
                    running: (r.get::<_, String>(3)? == EndpointState::Running.as_str()).then(|| r.get::<_, Option<u16>>(4)).transpose()?.flatten(),
                })
            })
            .optional()
        })
    }

    // ── compute answers ──

    pub fn compute_answers(&self) -> anyhow::Result<Vec<ComputeAnswers>> {
        self.read(|c| {
            c.query("SELECT image, image_id, answers FROM compute_answers", params![], |r| Ok(ComputeAnswers { image: r.get(0)?, image_id: r.get(1)?, answers: r.get(2)? }))
        })
    }

    pub fn compute_answers_of(&self, image: &str) -> anyhow::Result<Option<ComputeAnswers>> {
        self.read(|c| {
            c.query_row("SELECT image, image_id, answers FROM compute_answers WHERE image = ?1", [image], |r| {
                Ok(ComputeAnswers { image: r.get(0)?, image_id: r.get(1)?, answers: r.get(2)? })
            })
            .optional()
        })
    }

    pub fn delete_compute_answers(&self) -> anyhow::Result<()> {
        self.write(|c| c.execute_batch("DELETE FROM compute_answers; DELETE FROM compute_answer_claims;"))
    }

    pub fn delete_compute_answers_of(&self, image: &str) -> anyhow::Result<()> {
        self.write(|c| c.execute("DELETE FROM compute_answers WHERE image = ?1", [image]).map(drop))
    }

    /// Claim learning `image` for `holder` for `ttl_s`: only while nobody has learned it and no
    /// other holder's claim is current. Whether it's this holder's now.
    pub fn claim_compute_answers(&self, image: &str, holder: &str, ttl_s: i64) -> anyhow::Result<bool> {
        self.write(|c| {
            let t = now();
            c.execute(
                "INSERT INTO compute_answer_claims (image, holder, until) \
                 SELECT ?1, ?2, ?3 WHERE NOT EXISTS (SELECT 1 FROM compute_answers WHERE image = ?1) \
                 ON CONFLICT (image) DO UPDATE SET holder = excluded.holder, until = excluded.until \
                 WHERE compute_answer_claims.until < ?4 OR compute_answer_claims.holder = excluded.holder",
                params![image, holder, t + ttl_s, t],
            )
            .map(|n| n == 1)
        })
    }

    pub fn release_compute_answers_claim(&self, image: &str, holder: &str) -> anyhow::Result<()> {
        self.write(|c| c.execute("DELETE FROM compute_answer_claims WHERE image = ?1 AND holder = ?2", [image, holder]).map(drop))
    }

    pub fn put_compute_answers(&self, a: &ComputeAnswers, pg_version: u32) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                "INSERT INTO compute_answers (image, image_id, pg_version, answers, learned_at) VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT (image) DO UPDATE SET image_id = ?2, pg_version = ?3, answers = ?4, learned_at = ?5",
                params![a.image, a.image_id, pg_version, a.answers, now()],
            )
            .map(drop)
        })
    }

    // ── branches ──

    pub fn insert_branch(&self, b: &Branch) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                &format!("INSERT INTO branches ({BRANCH_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"),
                params![
                    b.id,
                    b.project_id,
                    b.name,
                    b.parent_id,
                    b.created_at,
                    match b.local_state {
                        LocalState::Local => "local",
                        LocalState::Evicted => "evicted",
                    },
                    b.pending_recovery,
                    b.parent_at,
                    b.data_dir,
                    b.app_password
                ],
            )
            .map(drop)
        })
    }

    pub fn branches(&self, project_id: &str) -> anyhow::Result<Vec<Branch>> {
        self.read(|c| {
            c.query(&format!("SELECT {BRANCH_COLS} FROM branches WHERE project_id = ?1 ORDER BY created_at"), [project_id], branch_row)
        })
    }

    pub fn all_branches(&self) -> anyhow::Result<Vec<Branch>> {
        self.read(|c| {
            c.query(&format!("SELECT {BRANCH_COLS} FROM branches"), params![], branch_row)
        })
    }

    pub fn branch(&self, id: &str) -> anyhow::Result<Option<Branch>> {
        self.read(|c| {
            c.query_row(&format!("SELECT {BRANCH_COLS} FROM branches WHERE id = ?1"), [id], branch_row).optional()
        })
    }

    pub fn branch_by_name(&self, project_id: &str, name: &str) -> anyhow::Result<Option<Branch>> {
        self.read(|c| {
            c.query_row(
                &format!("SELECT {BRANCH_COLS} FROM branches WHERE project_id = ?1 AND name = ?2"),
                [project_id, name],
                branch_row,
            )
            .optional()
        })
    }

    pub fn set_local_state(&self, id: &str, state: LocalState) -> anyhow::Result<()> {
        let s = match state {
            LocalState::Local => "local",
            LocalState::Evicted => "evicted",
        };
        self.write(|c| c.execute("UPDATE branches SET local_state = ?2 WHERE id = ?1", params![id, s]).map(drop))
    }

    pub fn set_app_password(&self, id: &str, password: &str) -> anyhow::Result<()> {
        self.write(|c| c.execute("UPDATE branches SET app_password = ?2 WHERE id = ?1", params![id, password]).map(drop))
    }

    pub fn set_branch_data_dir(&self, id: &str, name: &str) -> anyhow::Result<()> {
        self.write(|c| c.execute("UPDATE branches SET data_dir = ?2 WHERE id = ?1", params![id, name]).map(drop))
    }

    pub fn set_endpoint_data_dir(&self, id: &str, name: &str) -> anyhow::Result<()> {
        self.write(|c| c.execute("UPDATE endpoints SET data_dir = ?2 WHERE id = ?1", params![id, name]).map(drop))
    }

    pub fn set_pending_recovery(&self, id: &str, pending: bool) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute("UPDATE branches SET pending_recovery = ?2 WHERE id = ?1", params![id, pending]).map(drop)
        })
    }

    /// Drop what the catalog knows of a branch's history (its base images, WAL position and LSN
    /// index): a reset branch starts a new one.
    pub fn forget_history(&self, id: &str) -> anyhow::Result<()> {
        self.write(|c| {
            for table in ["wal_positions", "lsn_index", "base_images"] {
                c.execute(&format!("DELETE FROM {table} WHERE branch_id = ?1"), [id])?;
            }
            Ok(())
        })
    }

    pub fn delete_branch(&self, id: &str) -> anyhow::Result<()> {
        self.write(|c| {
            for table in ["storage_samples", "wal_positions", "lsn_index", "base_images", "branch_schemas", "branch_insights"] {
                c.execute(&format!("DELETE FROM {table} WHERE branch_id = ?1"), [id])?;
            }
            c.execute("DELETE FROM branches WHERE id = ?1", [id]).map(drop)
        })
    }

    // ── what's known of a branch that sleeps ──

    pub fn keep_schema(&self, branch_id: &str, s: &KeptSchema) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                "INSERT INTO branch_schemas (branch_id, as_of, tables, parts) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (branch_id) DO UPDATE SET as_of = excluded.as_of, tables = excluded.tables, parts = excluded.parts",
                params![branch_id, s.as_of, s.tables, s.parts],
            )
            .map(drop)
        })
    }

    pub fn kept_schema(&self, branch_id: &str) -> anyhow::Result<Option<KeptSchema>> {
        self.read(|c| {
            c.query_row("SELECT as_of, tables, parts FROM branch_schemas WHERE branch_id = ?1", [branch_id], |r| {
                Ok(KeptSchema { as_of: r.get(0)?, tables: r.get(1)?, parts: r.get(2)? })
            })
            .optional()
        })
    }

    pub fn forget_schema(&self, branch_id: &str) -> anyhow::Result<()> {
        self.write(|c| c.execute("DELETE FROM branch_schemas WHERE branch_id = ?1", [branch_id]).map(drop))
    }

    pub fn keep_answer(&self, branch_id: &str, what: &str, a: &KeptAnswer) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                "INSERT INTO branch_insights (branch_id, what, as_of, answer) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (branch_id, what) DO UPDATE SET as_of = excluded.as_of, answer = excluded.answer",
                params![branch_id, what, a.as_of, a.answer],
            )
            .map(drop)
        })
    }

    pub fn kept_answer(&self, branch_id: &str, what: &str) -> anyhow::Result<Option<KeptAnswer>> {
        self.read(|c| {
            c.query_row("SELECT as_of, answer FROM branch_insights WHERE branch_id = ?1 AND what = ?2", [branch_id, what], |r| Ok(KeptAnswer { as_of: r.get(0)?, answer: r.get(1)? }))
                .optional()
        })
    }

    pub fn forget_answer(&self, branch_id: &str, what: &str) -> anyhow::Result<()> {
        self.write(|c| c.execute("DELETE FROM branch_insights WHERE branch_id = ?1 AND what = ?2", [branch_id, what]).map(drop))
    }

    /// What was kept of `from` at `since` (unix seconds) or later is `to`'s too.
    pub fn copy_known(&self, from: &str, to: &str, since: i64) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                "INSERT INTO branch_schemas (branch_id, as_of, tables, parts) SELECT ?2, s.as_of, s.tables, s.parts FROM branch_schemas s WHERE s.branch_id = ?1 AND s.as_of >= ?3 \
                 ON CONFLICT (branch_id) DO UPDATE SET as_of = excluded.as_of, tables = excluded.tables, parts = excluded.parts",
                params![from, to, since],
            )?;
            c.execute(
                "INSERT INTO branch_insights (branch_id, what, as_of, answer) SELECT ?2, s.what, s.as_of, s.answer FROM branch_insights s WHERE s.branch_id = ?1 AND s.as_of >= ?3 \
                 ON CONFLICT (branch_id, what) DO UPDATE SET as_of = excluded.as_of, answer = excluded.answer",
                params![from, to, since],
            )
            .map(drop)
        })
    }

    /// What replaces a branch's data forgets what was kept of it.
    pub fn forget_known(&self, branch_id: &str) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute("DELETE FROM branch_schemas WHERE branch_id = ?1", [branch_id])?;
            c.execute("DELETE FROM branch_insights WHERE branch_id = ?1", [branch_id]).map(drop)
        })
    }

    // ── endpoints ──

    pub fn insert_endpoint(&self, e: &Endpoint) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                &format!(
                    "INSERT INTO endpoints ({ENDPOINT_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
                ),
                params![
                    e.id,
                    e.project_id,
                    e.branch_id,
                    e.kind,
                    e.state.as_str(),
                    e.min_cu,
                    e.max_cu,
                    e.cu,
                    e.suspend_timeout_s,
                    e.host_port,
                    e.last_active,
                    e.created_at,
                    e.data_dir,
                    e.pooled_port
                ],
            )
            .map(drop)
        })
    }

    pub fn endpoint(&self, id: &str) -> anyhow::Result<Option<Endpoint>> {
        self.read(|c| {
            c.query_row(&format!("SELECT {ENDPOINT_COLS} FROM endpoints WHERE id = ?1"), [id], endpoint_row)
                .optional()
        })
    }

    pub fn endpoints(&self, project_id: &str) -> anyhow::Result<Vec<Endpoint>> {
        self.read(|c| {
            c.query(&format!(
                "SELECT {ENDPOINT_COLS} FROM endpoints WHERE project_id = ?1 ORDER BY created_at"
            ), [project_id], endpoint_row)
        })
    }

    pub fn branch_endpoints(&self, branch_id: &str) -> anyhow::Result<Vec<Endpoint>> {
        self.read(|c| {
            c.query(&format!("SELECT {ENDPOINT_COLS} FROM endpoints WHERE branch_id = ?1 ORDER BY created_at"), [branch_id], endpoint_row)
        })
    }

    pub fn all_endpoints(&self) -> anyhow::Result<Vec<Endpoint>> {
        self.read(|c| {
            c.query(&format!("SELECT {ENDPOINT_COLS} FROM endpoints"), params![], endpoint_row)
        })
    }

    /// Endpoints shown as running, or starting.
    pub fn busy_endpoints(&self) -> anyhow::Result<Vec<Endpoint>> {
        self.read(|c| c.query(&format!("SELECT {ENDPOINT_COLS} FROM endpoints WHERE state <> 'suspended'"), params![], endpoint_row))
    }

    pub fn endpoint_for_branch(&self, branch_id: &str) -> anyhow::Result<Option<Endpoint>> {
        self.read(|c| {
            c.query_row(
                &format!("SELECT {ENDPOINT_COLS} FROM endpoints WHERE branch_id = ?1 AND kind = 'read_write'"),
                [branch_id],
                endpoint_row,
            )
            .optional()
        })
    }

    pub fn delete_endpoint(&self, id: &str) -> anyhow::Result<()> {
        self.write(|c| c.execute("DELETE FROM endpoints WHERE id = ?1", [id]).map(drop))
    }

    /// The endpoint's state, and where its compute is published while it runs (`None`: not).
    pub fn set_endpoint_state(&self, id: &str, state: EndpointState, ports: Option<Ports>) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                "UPDATE endpoints SET state = ?2, host_port = ?3, pooled_port = ?4 WHERE id = ?1",
                params![id, state.as_str(), ports.map(|p| p.direct), ports.and_then(|p| p.pooled)],
            )
            .map(drop)
        })
    }

    pub fn touch_endpoint(&self, id: &str) -> anyhow::Result<()> {
        self.write(|c| c.execute("UPDATE endpoints SET last_active = ?2 WHERE id = ?1", params![id, now()]).map(drop))
    }

    pub fn set_endpoint_cu(&self, id: &str, cu: f64) -> anyhow::Result<()> {
        self.write(|c| c.execute("UPDATE endpoints SET cu = ?2 WHERE id = ?1", params![id, cu]).map(drop))
    }

    pub fn update_endpoint_settings(
        &self,
        id: &str,
        min_cu: f64,
        max_cu: f64,
        suspend_timeout_s: i64,
    ) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                "UPDATE endpoints SET min_cu = ?2, max_cu = ?3, suspend_timeout_s = ?4, cu = CASE WHEN cu < ?2 THEN ?2 WHEN cu > ?3 THEN ?3 ELSE cu END WHERE id = ?1",
                params![id, min_cu, max_cu, suspend_timeout_s],
            )
            .map(drop)
        })
    }

    // ── WAL & history ──

    pub fn wal_position(&self, branch_id: &str) -> anyhow::Result<Option<WalPosition>> {
        self.read(|c| {
            c.query_row(
                "SELECT timeline, flush_lsn, updated_at FROM wal_positions WHERE branch_id = ?1",
                [branch_id],
                |r| Ok(WalPosition { timeline: r.get(0)?, flush_lsn: r.get::<_, i64>(1)? as u64, updated_at: r.get(2)? }),
            )
            .optional()
        })
    }

    /// Record durable WAL progress and index it by wall-clock time (for restore-to-timestamp).
    pub fn record_flush(&self, branch_id: &str, timeline: u32, lsn: u64) -> anyhow::Result<()> {
        let at = now();
        self.write(|c| {
            c.execute(
                "INSERT INTO wal_positions (branch_id, timeline, flush_lsn, updated_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (branch_id) DO UPDATE SET timeline = ?2, flush_lsn = ?3, updated_at = ?4",
                params![branch_id, timeline, lsn as i64, at],
            )?;
            // One index row per second is plenty.
            c.execute("DELETE FROM lsn_index WHERE branch_id = ?1 AND at = ?2", params![branch_id, at])?;
            c.execute(
                "INSERT INTO lsn_index (branch_id, at, timeline, lsn) VALUES (?1, ?2, ?3, ?4)",
                params![branch_id, at, timeline, lsn as i64],
            )
            .map(drop)
        })
    }

    /// Latest durable position at or before `at`.
    pub fn lsn_at(&self, branch_id: &str, at: i64) -> anyhow::Result<Option<(u32, u64, i64)>> {
        self.read(|c| {
            c.query_row(
                "SELECT timeline, lsn, at FROM lsn_index WHERE branch_id = ?1 AND at <= ?2 ORDER BY at DESC, lsn DESC LIMIT 1",
                params![branch_id, at],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?)),
            )
            .optional()
        })
    }

    pub fn trim_lsn_index(&self, branch_id: &str, before: i64) -> anyhow::Result<()> {
        self.write(|c| {
            // Keep the newest row before the cutoff so the window start stays resolvable.
            c.execute(
                "DELETE FROM lsn_index WHERE branch_id = ?1 AND at < (
                   SELECT COALESCE(MAX(at), ?2) FROM lsn_index WHERE branch_id = ?1 AND at < ?2)",
                params![branch_id, before],
            )
            .map(drop)
        })
    }

    pub fn insert_base(&self, b: &BaseImage) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                &format!("INSERT INTO base_images ({BASE_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"),
                params![
                    b.id,
                    b.branch_id,
                    b.kind,
                    b.key,
                    b.timeline,
                    b.start_lsn as i64,
                    b.end_lsn as i64,
                    b.flush_lsn as i64,
                    b.created_at,
                    b.bytes
                ],
            )
            .map(drop)
        })
    }

    /// Base images of a branch, newest first.
    pub fn bases(&self, branch_id: &str) -> anyhow::Result<Vec<BaseImage>> {
        self.read(|c| {
            c.query(&format!(
                "SELECT {BASE_COLS} FROM base_images WHERE branch_id = ?1 ORDER BY created_at DESC, end_lsn DESC"
            ), [branch_id], base_row)
        })
    }

    pub fn delete_base(&self, id: &str) -> anyhow::Result<()> {
        self.write(|c| c.execute("DELETE FROM base_images WHERE id = ?1", [id]).map(drop))
    }

    // ── metering ──

    pub fn open_segment(&self, endpoint_id: &str, project_id: &str, cu: f64) -> anyhow::Result<()> {
        self.close_segment(endpoint_id)?;
        self.write(|c| {
            c.execute(
                "INSERT INTO compute_segments (endpoint_id, project_id, cu, started_at) VALUES (?1, ?2, ?3, ?4)",
                params![endpoint_id, project_id, cu, now()],
            )
            .map(drop)
        })
    }

    pub fn close_segment(&self, endpoint_id: &str) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                "UPDATE compute_segments SET ended_at = ?2 WHERE endpoint_id = ?1 AND ended_at IS NULL",
                params![endpoint_id, now()],
            )
            .map(drop)
        })
    }

    pub fn segments_since(&self, project_id: &str, since: i64) -> anyhow::Result<Vec<ComputeSegment>> {
        self.read(|c| {
            c.query("SELECT cu, started_at, ended_at FROM compute_segments
                 WHERE project_id = ?1 AND (ended_at IS NULL OR ended_at >= ?2)", params![project_id, since], |r| {
                Ok(ComputeSegment { cu: r.get(0)?, started_at: r.get(1)?, ended_at: r.get(2)? })
            })
        })
    }

    pub fn insert_storage_sample(&self, project_id: &str, branch_id: &str, tier: &str, bytes: i64) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(
                "INSERT INTO storage_samples (branch_id, project_id, tier, at, bytes) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![branch_id, project_id, tier, now(), bytes],
            )
            .map(drop)
        })
    }

    pub fn storage_since(&self, project_id: &str, since: i64) -> anyhow::Result<Vec<StorageSample>> {
        self.read(|c| {
            c.query("SELECT branch_id, tier, at, bytes FROM storage_samples WHERE project_id = ?1 AND at >= ?2 ORDER BY at", params![project_id, since], |r| {
                Ok(StorageSample { branch_id: r.get(0)?, tier: r.get(1)?, at: r.get(2)?, bytes: r.get(3)? })
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> Db {
        let dir = std::env::temp_dir().join(format!("roll-store-{name}-{}", crate::ids::new_id("t")));
        std::fs::create_dir_all(&dir).unwrap();
        Db::open_or_test(&Target::Sqlite(dir.join("state.db")), "pg").unwrap()
    }

    fn project(id: &str) -> Project {
        Project {
            id: id.into(),
            name: "p".into(),
            pg_version: 18,
            region: "local".into(),
            password: "pw".into(),
            created_at: 1,
            history_retention_s: 86_400,
        }
    }

    fn branch(id: &str, project: &str) -> Branch {
        Branch {
            id: id.into(),
            project_id: project.into(),
            name: id.into(),
            parent_id: None,
            created_at: 1,
            local_state: LocalState::Local,
            pending_recovery: false,
            parent_at: None,
            data_dir: None,
            app_password: None,
        }
    }

    #[test]
    fn a_catalog_from_before_a_column_gets_it() {
        let db = temp_db("columns");
        // As first shipped, with a row in it.
        db.ensure_schema(SCHEMA).unwrap();
        db.execute("INSERT INTO projects (id, name, pg_version, region, password, created_at) VALUES ('prj_a', 'a', 18, 'local', 'pw', 1)", params![]).unwrap();
        let store = Store::on(db.clone()).unwrap();
        assert_eq!(store.project("prj_a").unwrap().unwrap().history_retention_s, 604_800);
        // Opening it again changes nothing.
        assert_eq!(Store::on(db).unwrap().projects().unwrap().len(), 1);
    }

    #[test]
    fn one_holder_at_a_time_learns_an_image() {
        let db = temp_db("claims");
        let store = Store::on(db.clone()).unwrap();
        assert!(store.claim_compute_answers("img", "a", 600).unwrap());
        assert!(!store.claim_compute_answers("img", "b", 600).unwrap());
        assert!(store.claim_compute_answers("img", "a", 600).unwrap(), "a holder renews its own");
        store.release_compute_answers_claim("img", "a").unwrap();
        assert!(store.claim_compute_answers("img", "b", -1).unwrap());
        assert!(store.claim_compute_answers("img", "a", 600).unwrap(), "an expired claim is taken over");
        store.put_compute_answers(&ComputeAnswers { image: "img".into(), image_id: "sha256:x".into(), answers: None }, 18).unwrap();
        store.release_compute_answers_claim("img", "a").unwrap();
        assert!(!store.claim_compute_answers("img", "b", 600).unwrap(), "learned already");
    }

    #[test]
    fn branch_and_endpoint_roundtrip() {
        let store = Store::on(temp_db("roundtrip")).unwrap();
        store.insert_project(&project("prj_a")).unwrap();
        let mut b = branch("br_a", "prj_a");
        b.parent_at = Some(42);
        store.insert_branch(&b).unwrap();
        store.set_branch_data_dir("br_a", "br_a_x").unwrap();
        store.set_local_state("br_a", LocalState::Evicted).unwrap();
        store.set_pending_recovery("br_a", true).unwrap();
        let got = store.branch("br_a").unwrap().unwrap();
        assert_eq!(got.dir_name(), "br_a_x");
        assert_eq!(got.local_state, LocalState::Evicted);
        assert!(got.pending_recovery);
        assert_eq!(got.parent_at, Some(42));
        assert_eq!(store.branch_by_name("prj_a", "br_a").unwrap().unwrap().id, "br_a");
        assert!(store.branch_by_name("prj_b", "br_a").unwrap().is_none());

        let ep = Endpoint {
            id: "ep_a".into(),
            project_id: "prj_a".into(),
            branch_id: "br_a".into(),
            kind: READ_WRITE.into(),
            state: EndpointState::Suspended,
            min_cu: 0.25,
            max_cu: 2.0,
            cu: 0.25,
            suspend_timeout_s: 300,
            host_port: None,
            pooled_port: None,
            last_active: 1,
            created_at: 1,
            data_dir: None,
        };
        store.insert_endpoint(&ep).unwrap();
        store.insert_endpoint(&Endpoint { id: "ep_r".into(), kind: READ_ONLY.into(), ..ep.clone() }).unwrap();
        assert_eq!(store.endpoint_for_branch("br_a").unwrap().unwrap().id, "ep_a");
        assert_eq!(store.branch_endpoints("br_a").unwrap().len(), 2);
        store.update_endpoint_settings("ep_a", 1.0, 4.0, 60).unwrap();
        let e = store.endpoint("ep_a").unwrap().unwrap();
        assert_eq!((e.min_cu, e.max_cu, e.cu, e.suspend_timeout_s), (1.0, 4.0, 1.0, 60)); // cu clamped up

        store.delete_project("prj_a").unwrap();
        assert!(store.branch("br_a").unwrap().is_none());
        assert!(store.endpoint("ep_r").unwrap().is_none());
    }

    #[test]
    fn lsn_index_resolves_times() {
        let store = Store::on(temp_db("lsn")).unwrap();
        let rows = [(100, 1, 1000), (101, 1, 2000), (105, 1, 3000), (110, 2, 4000)];
        for (at, tli, lsn) in rows {
            store.db.execute("INSERT INTO lsn_index (branch_id, at, timeline, lsn) VALUES ('br', ?1, ?2, ?3)", params![at, tli, lsn]).unwrap();
        }
        assert_eq!(store.lsn_at("br", 99).unwrap(), None);
        assert_eq!(store.lsn_at("br", 100).unwrap(), Some((1, 1000, 100)));
        assert_eq!(store.lsn_at("br", 104).unwrap(), Some((1, 2000, 101)));
        assert_eq!(store.lsn_at("br", 999).unwrap(), Some((2, 4000, 110)));

        // Trimming keeps the newest row before the cutoff so the window start still resolves.
        store.trim_lsn_index("br", 104).unwrap();
        assert_eq!(store.lsn_at("br", 100).unwrap(), None);
        assert_eq!(store.lsn_at("br", 104).unwrap(), Some((1, 2000, 101)));
    }

    #[test]
    fn record_flush_tracks_position() {
        let store = Store::on(temp_db("flush")).unwrap();
        store.record_flush("br", 1, 500).unwrap();
        store.record_flush("br", 1, 900).unwrap();
        let p = store.wal_position("br").unwrap().unwrap();
        assert_eq!((p.timeline, p.flush_lsn), (1, 900));
        // One index row per second.
        let n: i64 = store.db.query_row("SELECT COUNT(*) FROM lsn_index", params![], |r| r.get(0)).unwrap();
        assert!(n <= 2);
        assert_eq!(store.lsn_at("br", now() + 1).unwrap().unwrap().1, 900);
    }

    #[test]
    fn bases_newest_first() {
        let store = Store::on(temp_db("bases")).unwrap();
        for (id, at) in [("b1", 10), ("b3", 30), ("b2", 20)] {
            store
                .insert_base(&BaseImage {
                    id: id.into(),
                    branch_id: "br".into(),
                    kind: "online".into(),
                    key: format!("k/{id}"),
                    timeline: 1,
                    start_lsn: 1,
                    end_lsn: 2,
                    flush_lsn: 2,
                    created_at: at,
                    bytes: 3,
                })
                .unwrap();
        }
        let ids: Vec<_> = store.bases("br").unwrap().into_iter().map(|b| b.id).collect();
        assert_eq!(ids, ["b3", "b2", "b1"]);
        store.delete_base("b2").unwrap();
        assert_eq!(store.bases("br").unwrap().len(), 2);
    }
}
