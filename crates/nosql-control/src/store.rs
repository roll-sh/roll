//! Control-plane state for roll nosql: databases (branches are databases with a parent),
//! imports and usage samples. Through `code-sql`: a SQLite file on one node
//! (`<home>/nosql/nosql.db`), the system database (`ROLL_SYSTEM_DATABASE`, schema
//! `nosql_control`) in a cluster, so every node sees one catalog.

use code_sql::{Db, OptionalExtension, Row, Target, params};
use nosql_engine::config::MaskCall;
use serde::Serialize;
use serde_json::{Map, Value};

/// A database (or branch) as the control plane knows it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NosqlDb {
    /// `n` + 11 lowercase base32 characters (a DNS label).
    pub id: String,
    pub name: String,
    /// `scylla` or `cassandra`.
    pub dialect: String,
    pub datacenter: String,
    pub rack: String,
    pub cluster_name: String,
    /// `cassandra.yaml` / `scylla.yaml` overrides (see `settings.rs`).
    pub settings: Map<String, Value>,
    /// `async` or `sync`.
    pub durability: String,
    /// Seconds without clients before scaling to zero; 0 = always on.
    #[serde(rename = "idle_timeout")]
    pub idle_timeout_s: i64,
    /// Point-in-time restore window in seconds.
    #[serde(rename = "history_retention")]
    pub history_retention_s: i64,
    pub read_only: bool,
    /// `"ks.table.column": "mask_inner(1, 1)"`.
    pub masking: Map<String, Value>,
    /// Unix seconds; the expiry loop deletes the database then.
    pub expires_at: Option<i64>,
    pub parent_id: Option<String>,
    /// Unix seconds of the parent's state the branch (or its last reset) started from.
    pub parent_at: Option<i64>,
    /// Created (and reset) with the parent's schema and roles but no rows.
    pub schema_only: bool,
    /// The platform-managed initial superuser.
    #[serde(skip)]
    pub superuser: String,
    #[serde(skip)]
    pub password: String,
    pub created_at: i64,
    /// Unix seconds since when a branch's logins are its own: none of its parent's opens it, and
    /// none of its own its parent. `None`: it opens with its parent's.
    #[serde(skip)]
    pub own_logins_at: Option<i64>,
    /// Its deletion has begun: it opens to nobody, and roll goes on with it until it's gone. Which state
    /// of it was stored then ("": none any more).
    #[serde(skip)]
    pub deleting: Option<String>,
}

/// One import into a database (`cql://` live import; `s3://` is accepted but not yet run).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Import {
    pub id: String,
    pub db_id: String,
    /// The source URL with the password (never shown; see [`Import::from_redacted`]).
    #[serde(skip)]
    pub source: String,
    /// Empty: every non-system keyspace.
    pub keyspaces: Vec<String>,
    /// Refresh interval in seconds (`None`: once).
    pub every: Option<i64>,
    /// `queued`, `running`, `done` or `failed`.
    pub state: String,
    pub rows: i64,
    pub tables_done: i64,
    pub tables_total: i64,
    pub error: Option<String>,
    /// Completed runs (each refresh is a new manifest version).
    pub runs: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub next_run_at: Option<i64>,
    pub created_at: i64,
}

impl Import {
    /// The source URL with its password replaced by `***`.
    pub fn from_redacted(&self) -> String {
        redact(&self.source)
    }
}

/// `scheme://user:pass@host` → `scheme://user:***@host`.
pub fn redact(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_string() };
    let (auth, host) = match rest.rsplit_once('@') {
        Some(x) => x,
        None => return url.to_string(),
    };
    match auth.split_once(':') {
        Some((user, _)) => format!("{scheme}://{user}:***@{host}"),
        None => url.to_string(),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct UsageTotals {
    /// Seconds the database was loaded.
    pub active_seconds: i64,
    pub reads: i64,
    pub writes: i64,
    /// CQL and HTTP requests of every kind (Alternator's included).
    pub requests: i64,
    /// Alternator (DynamoDB API) requests.
    pub alternator_requests: i64,
    /// Sum over samples of connected clients × sample length.
    pub connection_seconds: i64,
    pub net_in_bytes: i64,
    pub net_out_bytes: i64,
}

/// One metering interval of a database.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageSample {
    pub at: i64,
    /// Seconds loaded in this interval (0 for an unloaded database whose counters moved).
    pub seconds: i64,
    pub reads: i64,
    pub writes: i64,
    pub requests: i64,
    pub alternator_requests: i64,
    pub connection_seconds: i64,
    pub net_in: i64,
    pub net_out: i64,
}

const DB_COLS: &str = "id, name, dialect, datacenter, rack, cluster_name, settings, durability, idle_timeout_s, history_retention_s, read_only, masking, expires_at, parent_id, parent_at, schema_only, superuser, password, created_at, own_logins_at, deleting";
const IMPORT_COLS: &str = "id, db_id, source, keyspaces, every_s, state, rows, tables_done, tables_total, error, runs, started_at, finished_at, next_run_at, created_at";

fn json_map(r: &Row, i: usize) -> code_sql::Result<Map<String, Value>> {
    let s: String = r.get(i)?;
    Ok(serde_json::from_str(&s).unwrap_or_default())
}

/// The stored masks as they apply: `mask_hash`, saved before it was refused, is `mask_default()`
/// (`nosql_engine::masking::MASKING_FUNCTIONS` says why). Read here, so that what's served, shown,
/// inherited by a branch and saved again is the same rule.
fn masks(mut m: Map<String, Value>) -> Map<String, Value> {
    for f in m.values_mut() {
        if f.as_str().is_some_and(nosql_engine::masking::is_hash) {
            *f = "mask_default()".into();
        }
    }
    m
}

/// Adds a parent's masks to a branch's own, and answers the columns whose mask is new. A column both
/// name gets the mask that hides what both hide ([`MaskCall::hiding_both`]), so none is ever shown
/// more of than before.
pub fn hide_too(own: &mut Map<String, Value>, parents: Map<String, Value>) -> Vec<String> {
    let call = |f: &Value| f.as_str().and_then(|f| MaskCall::parse(f).ok());
    let mut added = Vec::new();
    for (column, theirs) in parents {
        let mask = match own.get(&column) {
            None => theirs,
            Some(ours) if *ours == theirs => continue,
            Some(ours) => {
                let both = call(ours).unwrap_or_default().hiding_both(&call(&theirs).unwrap_or_default());
                if call(ours).as_ref() == Some(&both) {
                    continue;
                }
                both.to_string().into()
            }
        };
        added.push(column.clone());
        own.insert(column, mask);
    }
    added
}

fn db_row(r: &Row) -> code_sql::Result<NosqlDb> {
    Ok(NosqlDb {
        id: r.get(0)?,
        name: r.get(1)?,
        dialect: r.get(2)?,
        datacenter: r.get(3)?,
        rack: r.get(4)?,
        cluster_name: r.get(5)?,
        settings: json_map(r, 6)?,
        durability: r.get(7)?,
        idle_timeout_s: r.get(8)?,
        history_retention_s: r.get(9)?,
        read_only: r.get(10)?,
        masking: masks(json_map(r, 11)?),
        expires_at: r.get(12)?,
        parent_id: r.get(13)?,
        parent_at: r.get(14)?,
        schema_only: r.get(15)?,
        superuser: r.get(16)?,
        password: r.get(17)?,
        created_at: r.get(18)?,
        own_logins_at: r.get(19)?,
        deleting: r.get(20)?,
    })
}

fn import_row(r: &Row) -> code_sql::Result<Import> {
    let ks: String = r.get(3)?;
    Ok(Import {
        id: r.get(0)?,
        db_id: r.get(1)?,
        source: r.get(2)?,
        keyspaces: serde_json::from_str(&ks).unwrap_or_default(),
        every: r.get(4)?,
        state: r.get(5)?,
        rows: r.get(6)?,
        tables_done: r.get(7)?,
        tables_total: r.get(8)?,
        error: r.get(9)?,
        runs: r.get(10)?,
        started_at: r.get(11)?,
        finished_at: r.get(12)?,
        next_run_at: r.get(13)?,
        created_at: r.get(14)?,
    })
}

fn to_json(m: &Map<String, Value>) -> String {
    serde_json::to_string(m).unwrap_or_else(|_| "{}".into())
}

pub struct Store {
    db: Db,
}

/// The catalog's tables, in SQLite's dialect (translated for Postgres). Expand-only: every node
/// may run it at once, and an older node keeps working on a newer schema.
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS nosql_databases (
  id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, dialect TEXT NOT NULL,
  datacenter TEXT NOT NULL, rack TEXT NOT NULL, cluster_name TEXT NOT NULL,
  settings TEXT NOT NULL, durability TEXT NOT NULL, idle_timeout_s INTEGER NOT NULL,
  history_retention_s INTEGER NOT NULL, read_only INTEGER NOT NULL, masking TEXT NOT NULL,
  expires_at INTEGER, parent_id TEXT, parent_at INTEGER, schema_only INTEGER NOT NULL,
  superuser TEXT NOT NULL, password TEXT NOT NULL, created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS nosql_databases_expiry ON nosql_databases (expires_at);
CREATE TABLE IF NOT EXISTS nosql_imports (
  id TEXT PRIMARY KEY, db_id TEXT NOT NULL,
  source TEXT NOT NULL, keyspaces TEXT NOT NULL, every_s INTEGER, state TEXT NOT NULL,
  rows INTEGER NOT NULL, tables_done INTEGER NOT NULL, tables_total INTEGER NOT NULL,
  error TEXT, runs INTEGER NOT NULL, started_at INTEGER, finished_at INTEGER,
  next_run_at INTEGER, created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS nosql_imports_db ON nosql_imports (db_id, created_at);
CREATE TABLE IF NOT EXISTS nosql_usage (
  db_id TEXT NOT NULL, at INTEGER NOT NULL, seconds INTEGER NOT NULL, reads INTEGER NOT NULL,
  writes INTEGER NOT NULL, requests INTEGER NOT NULL, connection_seconds INTEGER NOT NULL,
  net_in INTEGER NOT NULL, net_out INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS nosql_usage_db ON nosql_usage (db_id, at);
"#;

/// The Postgres schema (namespace) of the catalog in the system database.
pub const PG_SCHEMA: &str = "nosql_control";

impl Store {
    /// The catalog in `target`: a SQLite file on one node (`<home>/nosql/nosql.db`), or the
    /// system database's `nosql_control` schema in a cluster. (In tests with
    /// `ROLL_CODE_TEST_DATABASE` set, a fresh Postgres schema instead of the file.)
    pub fn open(target: &Target) -> anyhow::Result<Self> {
        Self::on(Db::open_or_test(target, PG_SCHEMA)?)
    }

    /// The catalog on an open database (creating or extending its tables).
    pub fn on(db: Db) -> anyhow::Result<Self> {
        db.ensure_schema(SCHEMA)?;
        // Later columns (catalogs from before them have the tables without).
        db.add_column("nosql_usage", "alternator_requests", "INTEGER NOT NULL DEFAULT 0")?;
        // The node running an import (`state = 'running'`), so another can take it over.
        db.add_column("nosql_imports", "node", "TEXT")?;
        db.add_column("nosql_databases", "own_logins_at", "INTEGER")?;
        db.add_column("nosql_databases", "deleting", "TEXT")?;
        Ok(Self { db })
    }

    /// A fresh catalog in a temporary SQLite file (tests), or in a fresh Postgres schema when
    /// `ROLL_CODE_TEST_DATABASE` names one.
    pub fn memory() -> anyhow::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("roll-nosql-catalog-{}-{}-{}", std::process::id(), crate::control::now_ms(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir)?;
        Self::on(Db::open_or_test(&Target::Sqlite(dir.join("nosql.db")), "nosql")?)
    }

    pub fn database(&self) -> &Db {
        &self.db
    }

    /// A branch gets the masks its parent has now: one may have been added while it was made.
    pub fn insert_db(&self, d: &NosqlDb) -> anyhow::Result<()> {
        self.db.execute(
            &format!(
                "INSERT INTO nosql_databases ({DB_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
                 COALESCE((SELECT masking FROM nosql_databases WHERE id = ?14), ?12), ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)"
            ),
            params![
                d.id,
                d.name,
                d.dialect,
                d.datacenter,
                d.rack,
                d.cluster_name,
                to_json(&d.settings),
                d.durability,
                d.idle_timeout_s,
                d.history_retention_s,
                d.read_only,
                to_json(&d.masking),
                d.expires_at,
                d.parent_id,
                d.parent_at,
                d.schema_only,
                d.superuser,
                d.password,
                d.created_at,
                d.own_logins_at,
                d.deleting
            ],
        )?;
        Ok(())
    }

    /// Stores what a caller may change. The password, whose logins they are, the parent's moment and a
    /// deletion have statements of their own: each may change while this row is in somebody's hands.
    pub fn update_db(&self, d: &NosqlDb) -> anyhow::Result<()> {
        self.db.execute(
            "UPDATE nosql_databases SET name = ?2, dialect = ?3, datacenter = ?4, rack = ?5, cluster_name = ?6, settings = ?7,
             durability = ?8, idle_timeout_s = ?9, history_retention_s = ?10, read_only = ?11, masking = ?12, expires_at = ?13 WHERE id = ?1",
            params![
                d.id,
                d.name,
                d.dialect,
                d.datacenter,
                d.rack,
                d.cluster_name,
                to_json(&d.settings),
                d.durability,
                d.idle_timeout_s,
                d.history_retention_s,
                d.read_only,
                to_json(&d.masking),
                d.expires_at
            ],
        )?;
        Ok(())
    }

    pub fn set_password(&self, id: &str, password: &str) -> anyhow::Result<()> {
        self.db.execute("UPDATE nosql_databases SET password = ?2 WHERE id = ?1", params![id, password])?;
        Ok(())
    }

    /// `d`'s password, and since when it opens nothing else.
    pub fn set_own_logins(&self, d: &NosqlDb) -> anyhow::Result<()> {
        self.db.execute("UPDATE nosql_databases SET password = ?2, own_logins_at = ?3 WHERE id = ?1", params![d.id, d.password, d.own_logins_at])?;
        Ok(())
    }

    /// From here on it can only be deleted ([`NosqlDb::deleting`]), or with `None` it's a database again.
    pub fn set_deleting(&self, id: &str, stored: Option<&str>) -> anyhow::Result<()> {
        self.db.execute("UPDATE nosql_databases SET deleting = ?2 WHERE id = ?1", params![id, stored])?;
        Ok(())
    }

    /// What a reset changes of branch `id`: it's `parent`'s state of `at` (`None`: not yet), and hides
    /// what `parent` hides now beside what it hides itself. Answers the columns whose mask is new here.
    pub fn reset_db(&self, id: &str, parent: &str, at: Option<i64>) -> anyhow::Result<Vec<String>> {
        Ok(self.db.write(|c| {
            let of = |id: &str| c.query_row("SELECT masking FROM nosql_databases WHERE id = ?1", [id], |r| json_map(r, 0)).optional();
            let mut masking = masks(of(id)?.unwrap_or_default());
            let added = hide_too(&mut masking, masks(of(parent)?.unwrap_or_default()));
            c.execute("UPDATE nosql_databases SET masking = ?2, parent_at = COALESCE(?3, parent_at) WHERE id = ?1", params![id, to_json(&masking), at])?;
            Ok::<_, code_sql::Error>(added)
        })?)
    }

    pub fn db(&self, id: &str) -> anyhow::Result<Option<NosqlDb>> {
        Ok(self.db.query_row(&format!("SELECT {DB_COLS} FROM nosql_databases WHERE id = ?1"), [id], db_row).optional()?)
    }

    pub fn db_by_name(&self, name: &str) -> anyhow::Result<Option<NosqlDb>> {
        Ok(self.db.query_row(&format!("SELECT {DB_COLS} FROM nosql_databases WHERE name = ?1"), [name], db_row).optional()?)
    }

    pub fn dbs(&self) -> anyhow::Result<Vec<NosqlDb>> {
        Ok(self.db.query(&format!("SELECT {DB_COLS} FROM nosql_databases ORDER BY created_at, id"), (), db_row)?)
    }

    /// Databases to delete: `expires_at <= now`, or a deletion that stopped halfway.
    pub fn expired(&self, now: i64) -> anyhow::Result<Vec<NosqlDb>> {
        Ok(self.db.query(&format!("SELECT {DB_COLS} FROM nosql_databases WHERE (expires_at IS NOT NULL AND expires_at <= ?1) OR deleting IS NOT NULL ORDER BY expires_at, id"), [now], db_row)?)
    }

    /// Direct branches of a database.
    pub fn children(&self, id: &str) -> anyhow::Result<Vec<NosqlDb>> {
        Ok(self.db.query(&format!("SELECT {DB_COLS} FROM nosql_databases WHERE parent_id = ?1 ORDER BY created_at, id"), [id], db_row)?)
    }

    /// The database, its imports and its usage, in one transaction.
    pub fn delete_db(&self, id: &str) -> anyhow::Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM nosql_imports WHERE db_id = ?1", [id])?;
            c.execute("DELETE FROM nosql_usage WHERE db_id = ?1", [id])?;
            c.execute("DELETE FROM nosql_databases WHERE id = ?1", [id]).map(|_| ())
        })?;
        Ok(())
    }

    pub fn insert_import(&self, i: &Import) -> anyhow::Result<()> {
        self.db.execute(
            &format!("INSERT INTO nosql_imports ({IMPORT_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)"),
            params![
                i.id,
                i.db_id,
                i.source,
                serde_json::to_string(&i.keyspaces).unwrap_or_else(|_| "[]".into()),
                i.every,
                i.state,
                i.rows,
                i.tables_done,
                i.tables_total,
                i.error,
                i.runs,
                i.started_at,
                i.finished_at,
                i.next_run_at,
                i.created_at
            ],
        )?;
        Ok(())
    }

    /// Progress and state (everything that changes while an import runs).
    pub fn update_import(&self, i: &Import) -> anyhow::Result<()> {
        self.db.execute(
            "UPDATE nosql_imports SET state = ?2, rows = ?3, tables_done = ?4, tables_total = ?5, error = ?6, runs = ?7,
             started_at = ?8, finished_at = ?9, next_run_at = ?10 WHERE id = ?1",
            params![i.id, i.state, i.rows, i.tables_done, i.tables_total, i.error, i.runs, i.started_at, i.finished_at, i.next_run_at],
        )?;
        Ok(())
    }

    /// Start a run of an import on `node`: it becomes `running` there, unless it's running on
    /// another node `may_take` refuses (one still alive and owning its database). The import as
    /// it starts, or `None` (gone, or running elsewhere).
    pub fn claim_import(&self, id: &str, node: &str, now: i64, may_take: &dyn Fn(&str) -> bool) -> anyhow::Result<Option<Import>> {
        let claimed = self.db.write(|c| {
            let row = c.query_row("SELECT state, node FROM nosql_imports WHERE id = ?1", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))).optional()?;
            let Some((state, by)) = row else { return Ok::<_, code_sql::Error>(false) };
            if state == "running" && by.as_deref().is_some_and(|b| b != node && !may_take(b)) {
                return Ok(false);
            }
            c.execute(
                "UPDATE nosql_imports SET state = 'running', node = ?2, started_at = ?3, finished_at = NULL, error = NULL, rows = 0, tables_done = 0, next_run_at = NULL WHERE id = ?1",
                params![id, node, now],
            )?;
            Ok(true)
        })?;
        if !claimed {
            return Ok(None);
        }
        self.import(id)
    }

    /// Imports that should run and aren't running on `node`: queued, due, or running on
    /// another node (with that node).
    pub fn runnable_imports(&self, now: i64, node: &str) -> anyhow::Result<Vec<(Import, Option<String>)>> {
        Ok(self.db.query(
            &format!(
                "SELECT {IMPORT_COLS}, node FROM nosql_imports WHERE state = 'queued' OR (state = 'running' AND (node IS NULL OR node != ?2))
                 OR (next_run_at IS NOT NULL AND next_run_at <= ?1 AND state != 'running') ORDER BY created_at, id"
            ),
            params![now, node],
            |r| Ok((import_row(r)?, r.get::<_, Option<String>>(15)?)),
        )?)
    }

    pub fn import(&self, id: &str) -> anyhow::Result<Option<Import>> {
        Ok(self.db.query_row(&format!("SELECT {IMPORT_COLS} FROM nosql_imports WHERE id = ?1"), [id], import_row).optional()?)
    }

    pub fn imports(&self, db_id: &str) -> anyhow::Result<Vec<Import>> {
        Ok(self.db.query(&format!("SELECT {IMPORT_COLS} FROM nosql_imports WHERE db_id = ?1 ORDER BY created_at, id"), [db_id], import_row)?)
    }

    /// Scheduled imports whose next run is due.
    pub fn due_imports(&self, now: i64) -> anyhow::Result<Vec<Import>> {
        Ok(self.db.query(
            &format!("SELECT {IMPORT_COLS} FROM nosql_imports WHERE next_run_at IS NOT NULL AND next_run_at <= ?1 AND state != 'running' ORDER BY next_run_at, id"),
            [now],
            import_row,
        )?)
    }

    /// Imports a restart interrupted: marked failed (scheduled ones run again when due). On one
    /// node only: in a cluster, the database's owner takes them over.
    pub fn fail_running_imports(&self, now: i64) -> anyhow::Result<usize> {
        Ok(self.db.execute("UPDATE nosql_imports SET state = 'failed', error = 'interrupted by a restart', finished_at = ?1 WHERE state IN ('running', 'queued')", [now])?)
    }

    pub fn record_usage(&self, db_id: &str, u: &UsageSample) -> anyhow::Result<()> {
        self.db.execute(
            "INSERT INTO nosql_usage (db_id, at, seconds, reads, writes, requests, connection_seconds, net_in, net_out, alternator_requests) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![db_id, u.at, u.seconds, u.reads, u.writes, u.requests, u.connection_seconds, u.net_in, u.net_out, u.alternator_requests],
        )?;
        Ok(())
    }

    pub fn usage_since(&self, db_id: &str, since: i64) -> anyhow::Result<UsageTotals> {
        Ok(self.db.query_row(
            "SELECT COALESCE(SUM(seconds), 0), COALESCE(SUM(reads), 0), COALESCE(SUM(writes), 0), COALESCE(SUM(requests), 0),
                    COALESCE(SUM(connection_seconds), 0), COALESCE(SUM(net_in), 0), COALESCE(SUM(net_out), 0),
                    COALESCE(SUM(alternator_requests), 0)
             FROM nosql_usage WHERE db_id = ?1 AND at >= ?2",
            params![db_id, since],
            |r| {
                Ok(UsageTotals {
                    active_seconds: r.get(0)?,
                    reads: r.get(1)?,
                    writes: r.get(2)?,
                    requests: r.get(3)?,
                    connection_seconds: r.get(4)?,
                    net_in_bytes: r.get(5)?,
                    net_out_bytes: r.get(6)?,
                    alternator_requests: r.get(7)?,
                })
            },
        )?)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn sample_db(id: &str, name: &str) -> NosqlDb {
        NosqlDb {
            id: id.into(),
            name: name.into(),
            dialect: "scylla".into(),
            datacenter: "us-east-1".into(),
            rack: "rack1".into(),
            cluster_name: name.into(),
            settings: json!({"tombstone_warn_threshold": 10}).as_object().unwrap().clone(),
            durability: "async".into(),
            idle_timeout_s: 300,
            history_retention_s: 86_400,
            read_only: false,
            masking: Map::new(),
            expires_at: None,
            parent_id: None,
            parent_at: None,
            schema_only: false,
            superuser: "cassandra".into(),
            password: "pw".into(),
            created_at: 1,
            own_logins_at: None,
            deleting: None,
        }
    }

    #[test]
    fn reopening_keeps_the_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let target = Target::Sqlite(dir.path().join("nosql.db"));
        let s = Store::open(&target).unwrap();
        s.insert_db(&sample_db("na", "a")).unwrap();
        drop(s);
        let s = Store::open(&target).unwrap();
        assert_eq!(s.db("na").unwrap().unwrap().name, "a");
    }

    /// A catalog file from before the move to code-sql (rusqlite, `PRAGMA user_version` 1)
    /// opens as it is and gains the later columns.
    #[test]
    fn a_catalog_from_before_opens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nosql.db");
        {
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute_batch(&SCHEMA.replace("IF NOT EXISTS ", "")).unwrap();
            c.execute_batch("PRAGMA user_version = 1").unwrap();
        }
        let s = Store::open(&Target::Sqlite(path)).unwrap();
        s.insert_db(&sample_db("na", "a")).unwrap();
        s.record_usage("na", &UsageSample { at: 1, alternator_requests: 2, ..Default::default() }).unwrap();
        assert_eq!(s.usage_since("na", 0).unwrap().alternator_requests, 2);
    }

    #[test]
    fn imports_are_claimed_by_one_node() {
        let s = Store::memory().unwrap();
        s.insert_db(&sample_db("na", "app")).unwrap();
        let i = Import {
            id: "i1".into(),
            db_id: "na".into(),
            source: "cql://h:1".into(),
            keyspaces: vec![],
            every: None,
            state: "queued".into(),
            rows: 0,
            tables_done: 0,
            tables_total: 0,
            error: None,
            runs: 0,
            started_at: None,
            finished_at: None,
            next_run_at: None,
            created_at: 1,
        };
        s.insert_import(&i).unwrap();
        assert_eq!(s.runnable_imports(10, "a").unwrap().len(), 1);
        assert_eq!(s.claim_import("i1", "a", 10, &|_| false).unwrap().unwrap().state, "running");
        assert!(s.runnable_imports(10, "a").unwrap().is_empty(), "running here");
        assert_eq!(s.runnable_imports(10, "b").unwrap().len(), 1, "running elsewhere");
        assert!(s.claim_import("i1", "b", 11, &|_| false).unwrap().is_none(), "a's claim holds while a may keep it");
        assert!(s.claim_import("i1", "b", 11, &|n| n == "a").unwrap().is_some(), "taken over from a");
        assert!(s.claim_import("missing", "b", 11, &|_| true).unwrap().is_none());
    }

    #[test]
    fn databases() {
        let s = Store::memory().unwrap();
        let mut d = sample_db("na", "app");
        s.insert_db(&d).unwrap();
        assert!(s.insert_db(&d).is_err(), "duplicate id");
        assert!(s.insert_db(&sample_db("nb", "app")).is_err(), "duplicate name");
        assert_eq!(s.db("na").unwrap().unwrap(), d);
        assert_eq!(s.db_by_name("app").unwrap().unwrap().id, "na");
        assert!(s.db("nx").unwrap().is_none());
        d.read_only = true;
        d.expires_at = Some(50);
        d.masking = json!({"ks.t.c": "mask_null()"}).as_object().unwrap().clone();
        // Changed while somebody has the row as it was: it stays.
        s.set_own_logins(&NosqlDb { password: "new".into(), own_logins_at: Some(7), ..d.clone() }).unwrap();
        s.reset_db("na", "none", Some(8)).unwrap();
        s.update_db(&d).unwrap();
        (d.password, d.own_logins_at, d.parent_at) = ("new".into(), Some(7), Some(8));
        assert_eq!(s.db("na").unwrap().unwrap(), d);
        let mut b = sample_db("nb", "app-pr");
        b.parent_id = Some("na".into());
        b.created_at = 2;
        s.insert_db(&b).unwrap();
        assert_eq!(s.children("na").unwrap().len(), 1);
        assert_eq!(s.dbs().unwrap().iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["na", "nb"]);
        assert_eq!(s.expired(49).unwrap().len(), 0);
        assert_eq!(s.expired(50).unwrap()[0].id, "na");
        s.set_deleting("nb", Some("")).unwrap();
        assert_eq!(s.expired(49).unwrap().iter().map(|d| (d.id.as_str(), d.deleting.as_deref())).collect::<Vec<_>>(), [("nb", Some(""))]);
        s.set_deleting("nb", None).unwrap();
        assert_eq!(s.expired(49).unwrap().len(), 0);
        s.delete_db("na").unwrap();
        assert!(s.db("na").unwrap().is_none());
    }

    #[test]
    fn imports_and_usage() {
        let s = Store::memory().unwrap();
        s.insert_db(&sample_db("na", "app")).unwrap();
        let mut i = Import {
            id: "i1".into(),
            db_id: "na".into(),
            source: "cql://u:secret@h:9042".into(),
            keyspaces: vec!["app".into()],
            every: Some(3600),
            state: "queued".into(),
            rows: 0,
            tables_done: 0,
            tables_total: 0,
            error: None,
            runs: 0,
            started_at: None,
            finished_at: None,
            next_run_at: None,
            created_at: 5,
        };
        s.insert_import(&i).unwrap();
        assert_eq!(s.import("i1").unwrap().unwrap(), i);
        assert_eq!(i.from_redacted(), "cql://u:***@h:9042");
        i.state = "running".into();
        i.rows = 42;
        i.next_run_at = Some(100);
        s.update_import(&i).unwrap();
        assert_eq!(s.imports("na").unwrap(), vec![i.clone()]);
        assert!(s.due_imports(200).unwrap().is_empty(), "running imports aren't due");
        assert_eq!(s.fail_running_imports(7).unwrap(), 1);
        let failed = s.import("i1").unwrap().unwrap();
        assert_eq!((failed.state.as_str(), failed.error.as_deref()), ("failed", Some("interrupted by a restart")));
        assert_eq!(s.due_imports(99).unwrap().len(), 0);
        assert_eq!(s.due_imports(100).unwrap().len(), 1);

        let u = UsageSample { at: 10, seconds: 60, reads: 5, writes: 7, requests: 20, alternator_requests: 3, connection_seconds: 120, net_in: 100, net_out: 200 };
        s.record_usage("na", &u).unwrap();
        s.record_usage("na", &UsageSample { at: 70, ..u.clone() }).unwrap();
        let t = s.usage_since("na", 0).unwrap();
        assert_eq!(t, UsageTotals { active_seconds: 120, reads: 10, writes: 14, requests: 40, alternator_requests: 6, connection_seconds: 240, net_in_bytes: 200, net_out_bytes: 400 });
        assert_eq!(s.usage_since("na", 11).unwrap().reads, 5);
        // Deleting a database removes its imports and usage.
        s.delete_db("na").unwrap();
        assert!(s.imports("na").unwrap().is_empty());
        assert_eq!(s.usage_since("na", 0).unwrap(), UsageTotals::default());
    }

    #[test]
    fn redaction() {
        assert_eq!(redact("cql://a:b@h:1"), "cql://a:***@h:1");
        assert_eq!(redact("cql://a:b:c@d@h:1"), "cql://a:***@h:1");
        assert_eq!(redact("cql://h:1"), "cql://h:1");
        assert_eq!(redact("s3://bucket/path"), "s3://bucket/path");
        assert_eq!(redact("nonsense"), "nonsense");
    }
}
