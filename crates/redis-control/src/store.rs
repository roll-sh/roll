//! Control-plane state for Redis: databases, replicas, credentials and metering, through
//! `code-sql`. On one node that is SQLite (`redis.db`, the file it always was); in a cluster it is
//! the shared system database (`ROLL_SYSTEM_DATABASE`, schema `redis`), so every node sees the
//! same catalog and credentials.

use code_sql::{Conn, Db, OptionalExtension, Row, params};
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct RedisDb {
    pub id: String,
    pub name: String,
    pub region: String,
    #[serde(skip)]
    pub password: String,
    /// `maxmemory`; writes beyond it evict (per `eviction_policy`) or fail with OOM.
    pub max_memory_mb: i64,
    pub eviction_policy: String,
    /// `async`: acknowledged writes reach object storage within a second (like `appendfsync
    /// everysec`). `sync`: replies wait until the write is in object storage.
    pub durability: String,
    /// Seconds without clients before scaling to zero; 0 = always on.
    pub idle_timeout_s: i64,
    /// Point-in-time restore window.
    pub history_retention_s: i64,
    pub parent_id: Option<String>,
    /// Unix seconds of the parent's state the branch started from.
    pub parent_at: Option<i64>,
    pub created_at: i64,
    /// Changed, and its credentials read, only by its workspace project's admins and owners
    /// (docs/members.md): a developer's default reaches what isn't protected. Set on create
    /// (default off) and by an admin's `PATCH`; databases from before the mark are protected; a
    /// branch never is.
    pub protected: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Replica {
    pub id: String,
    pub db_id: String,
    pub region: String,
    #[serde(skip)]
    pub password: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct UsageTotals {
    /// Seconds the database was loaded (in memory).
    pub active_seconds: i64,
    /// Integral of memory over loaded time.
    pub gib_hours: f64,
    pub commands: i64,
    pub net_in_bytes: i64,
    pub net_out_bytes: i64,
    pub peak_memory_bytes: i64,
}

/// One metering interval of a loaded database.
#[derive(Clone, Debug, Default)]
pub struct UsageSample {
    pub at: i64,
    pub seconds: i64,
    pub mem_bytes: i64,
    pub commands: i64,
    pub net_in: i64,
    pub net_out: i64,
}

pub struct Store {
    db: Db,
}

/// The tables (SQLite's dialect; translated for Postgres). The same as the SQLite file of
/// earlier releases had, so an existing `redis.db` opens as it is.
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS redis_databases (
  id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, region TEXT NOT NULL, password TEXT NOT NULL,
  max_memory_mb INTEGER NOT NULL, eviction_policy TEXT NOT NULL, durability TEXT NOT NULL,
  idle_timeout_s INTEGER NOT NULL, history_retention_s INTEGER NOT NULL,
  parent_id TEXT, parent_at INTEGER, created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS redis_replicas (
  id TEXT PRIMARY KEY, db_id TEXT NOT NULL,
  region TEXT NOT NULL, password TEXT NOT NULL, created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS redis_replicas_db ON redis_replicas (db_id);
CREATE TABLE IF NOT EXISTS redis_usage (
  db_id TEXT NOT NULL, at INTEGER NOT NULL, seconds INTEGER NOT NULL, mem_bytes INTEGER NOT NULL,
  commands INTEGER NOT NULL, net_in INTEGER NOT NULL, net_out INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS redis_usage_db ON redis_usage (db_id, at);
CREATE TABLE IF NOT EXISTS redis_unlisted (
  id TEXT PRIMARY KEY, going INTEGER NOT NULL, at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS redis_following (
  db_id TEXT PRIMARY KEY, heard INTEGER NOT NULL, tries INTEGER NOT NULL, waits INTEGER NOT NULL, next INTEGER NOT NULL
);
"#;

/// How long making a branch may take. One that isn't listed by then never will be: what it stored
/// goes.
const MAKING_S: i64 = 3600;

const DB_COLS: &str = "id, name, region, password, max_memory_mb, eviction_policy, durability, idle_timeout_s, history_retention_s, parent_id, parent_at, created_at, protected";
const REPLICA_COLS: &str = "id, db_id, region, password, created_at";

fn db_row(r: &Row) -> code_sql::Result<RedisDb> {
    Ok(RedisDb {
        id: r.get(0)?,
        name: r.get(1)?,
        region: r.get(2)?,
        password: r.get(3)?,
        max_memory_mb: r.get(4)?,
        eviction_policy: r.get(5)?,
        durability: r.get(6)?,
        idle_timeout_s: r.get(7)?,
        history_retention_s: r.get(8)?,
        parent_id: r.get(9)?,
        parent_at: r.get(10)?,
        created_at: r.get(11)?,
        protected: r.get(12)?,
    })
}

fn replica_row(r: &Row) -> code_sql::Result<Replica> {
    Ok(Replica { id: r.get(0)?, db_id: r.get(1)?, region: r.get(2)?, password: r.get(3)?, created_at: r.get(4)? })
}

fn insert(c: &Conn, d: &RedisDb) -> code_sql::Result<()> {
    c.execute(
        &format!("INSERT INTO redis_databases ({DB_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"),
        params![d.id, d.name, d.region, d.password, d.max_memory_mb, d.eviction_policy, d.durability, d.idle_timeout_s, d.history_retention_s, d.parent_id, d.parent_at, d.created_at, d.protected],
    )?;
    Ok(())
}

/// Notes that what `id` has in storage must go.
fn let_go(c: &Conn, id: &str, now: i64) -> code_sql::Result<()> {
    c.execute("INSERT INTO redis_unlisted (id, going, at) VALUES (?1, 1, ?2) ON CONFLICT (id) DO UPDATE SET going = 1, at = excluded.at", params![id, now])?;
    Ok(())
}

/// Databases that may have something in storage without being listed: deleted ones, until nothing
/// of theirs is left there (`going` 1), and branches being made (0). Noted in the same write that
/// takes a database off the list, or before a branch stores anything, so a server that stops
/// halfway leaves nothing nobody knows of.
impl Store {
    /// A branch is about to be stored: [`Store::insert_branch`] lists it.
    pub fn begin_branch(&self, id: &str, now: i64) -> anyhow::Result<()> {
        self.db.execute("INSERT INTO redis_unlisted (id, going, at) VALUES (?1, 0, ?2)", params![id, now])?;
        Ok(())
    }

    /// Lists a branch, unless it took so long that what it stored was let go.
    pub fn insert_branch(&self, d: &RedisDb) -> anyhow::Result<()> {
        let listed = self.db.write(|c| {
            let in_time = c.execute("DELETE FROM redis_unlisted WHERE id = ?1 AND going = 0", [d.id.as_str()])? == 1;
            if in_time {
                insert(c, d)?;
            }
            Ok::<_, code_sql::Error>(in_time)
        })?;
        anyhow::ensure!(listed, "making the branch took too long; try again");
        Ok(())
    }

    /// A branch didn't come to be: what it stored must go. False: it's listed after all.
    pub fn drop_branch(&self, id: &str, now: i64) -> anyhow::Result<bool> {
        Ok(self.db.write(|c| {
            if c.query_row("SELECT 1 FROM redis_databases WHERE id = ?1", [id], |_| Ok(())).optional()?.is_some() {
                return Ok(false);
            }
            let_go(c, id, now)?;
            Ok::<_, code_sql::Error>(true)
        })?)
    }

    /// The databases whose storage must go, and since when; branches whose server stopped while it
    /// made them are among them from here on. Never one that's listed.
    pub fn going(&self, now: i64) -> anyhow::Result<Vec<(String, i64)>> {
        for id in self.db.query("SELECT id FROM redis_unlisted WHERE going = 0 AND at < ?1", [now - MAKING_S], |r| r.get::<_, String>(0))? {
            self.drop_branch(&id, now)?;
        }
        let going = "SELECT id, at FROM redis_unlisted WHERE going = 1 AND id NOT IN (SELECT id FROM redis_databases)";
        Ok(self.db.query(going, (), |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    /// Nothing of `id` is left in storage.
    pub fn gone(&self, id: &str) -> anyhow::Result<()> {
        self.db.execute("DELETE FROM redis_unlisted WHERE id = ?1 AND going = 1", [id])?;
        Ok(())
    }
}

impl Store {
    /// The catalog on `db`, its tables created if they aren't there.
    pub fn open(db: Db) -> anyhow::Result<Self> {
        db.ensure_schema(SCHEMA)?;
        // Databases from before members reached Redis are protected (fail closed: no member
        // reached them then); a new one says ([`RedisDb::protected`]).
        db.add_column("redis_databases", "protected", "INTEGER NOT NULL DEFAULT 1")?;
        Ok(Self { db })
    }

    /// A catalog in a SQLite file of its own (one node; in tests with `ROLL_CODE_TEST_DATABASE`
    /// set, a fresh Postgres schema).
    pub fn sqlite(path: &std::path::Path) -> anyhow::Result<Self> {
        Self::open(Db::open_or_test(&code_sql::Target::Sqlite(path.to_path_buf()), "redis")?)
    }

    pub fn memory() -> anyhow::Result<Self> {
        let dir = std::env::temp_dir().join(format!("roll-redis-store-{}-{}", std::process::id(), redis_engine::util::now_ms()));
        std::fs::create_dir_all(&dir)?;
        Self::sqlite(&dir.join("redis.db"))
    }

    pub fn sql(&self) -> &Db {
        &self.db
    }

    /// Copy what a node's own SQLite catalog (an earlier release's, or a node that ran alone)
    /// holds into this one, keeping what's here: a node joining a cluster brings its databases.
    pub fn import(&self, from: &Store) -> anyhow::Result<usize> {
        let going = from.db.query("SELECT id, at FROM redis_unlisted", (), |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let (dbs, replicas) = (from.dbs()?, from.db.read(|c| c.query(&format!("SELECT {REPLICA_COLS} FROM redis_replicas"), (), replica_row))?);
        let n = self.db.write(|c| {
            let mut n = 0;
            for (id, at) in &going {
                let_go(c, id, *at)?;
            }
            for d in &dbs {
                n += c.execute(
                    &format!("INSERT INTO redis_databases ({DB_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) ON CONFLICT DO NOTHING"),
                    params![d.id, d.name, d.region, d.password, d.max_memory_mb, d.eviction_policy, d.durability, d.idle_timeout_s, d.history_retention_s, d.parent_id, d.parent_at, d.created_at, d.protected],
                )?;
            }
            for r in &replicas {
                c.execute(
                    &format!("INSERT INTO redis_replicas ({REPLICA_COLS}) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING"),
                    params![r.id, r.db_id, r.region, r.password, r.created_at],
                )?;
            }
            Ok::<_, code_sql::Error>(n)
        })?;
        Ok(n)
    }

    pub fn insert_db(&self, d: &RedisDb) -> anyhow::Result<()> {
        Ok(self.db.write(|c| insert(c, d))?)
    }

    pub fn update_db(&self, d: &RedisDb) -> anyhow::Result<()> {
        self.db.execute(
            "UPDATE redis_databases SET name = ?2, password = ?3, max_memory_mb = ?4, eviction_policy = ?5, durability = ?6,
             idle_timeout_s = ?7, history_retention_s = ?8, protected = ?9 WHERE id = ?1",
            params![d.id, d.name, d.password, d.max_memory_mb, d.eviction_policy, d.durability, d.idle_timeout_s, d.history_retention_s, d.protected],
        )?;
        Ok(())
    }

    pub fn db(&self, id: &str) -> anyhow::Result<Option<RedisDb>> {
        Ok(self.db.query_row(&format!("SELECT {DB_COLS} FROM redis_databases WHERE id = ?1"), [id], db_row).optional()?)
    }

    pub fn db_by_name(&self, name: &str) -> anyhow::Result<Option<RedisDb>> {
        Ok(self.db.query_row(&format!("SELECT {DB_COLS} FROM redis_databases WHERE name = ?1"), [name], db_row).optional()?)
    }

    pub fn dbs(&self) -> anyhow::Result<Vec<RedisDb>> {
        Ok(self.db.query(&format!("SELECT {DB_COLS} FROM redis_databases ORDER BY created_at, id"), (), db_row)?)
    }

    /// Whether database `id` is protected ([`RedisDb::protected`]); `None`: no such database.
    pub fn protected_of(&self, id: &str) -> anyhow::Result<Option<bool>> {
        Ok(self.db.query_row("SELECT protected FROM redis_databases WHERE id = ?1", [id], |r| r.get(0)).optional()?)
    }

    /// Takes a database off the list, and notes that what it has in storage must go.
    pub fn delete_db(&self, id: &str, now: i64) -> anyhow::Result<()> {
        self.db.write(|c| {
            let_go(c, id, now)?;
            c.execute("DELETE FROM redis_replicas WHERE db_id = ?1", [id])?;
            c.execute("DELETE FROM redis_databases WHERE id = ?1", [id])?;
            c.execute("DELETE FROM redis_usage WHERE db_id = ?1", [id])?;
            c.execute("DELETE FROM redis_following WHERE db_id = ?1", [id])?;
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    pub fn insert_replica(&self, r: &Replica) -> anyhow::Result<()> {
        self.db.execute(&format!("INSERT INTO redis_replicas ({REPLICA_COLS}) VALUES (?1, ?2, ?3, ?4, ?5)"), params![r.id, r.db_id, r.region, r.password, r.created_at])?;
        Ok(())
    }

    pub fn replica(&self, id: &str) -> anyhow::Result<Option<Replica>> {
        Ok(self.db.query_row(&format!("SELECT {REPLICA_COLS} FROM redis_replicas WHERE id = ?1"), [id], replica_row).optional()?)
    }

    pub fn replicas(&self, db_id: &str) -> anyhow::Result<Vec<Replica>> {
        Ok(self.db.query(&format!("SELECT {REPLICA_COLS} FROM redis_replicas WHERE db_id = ?1 ORDER BY created_at, id"), [db_id], replica_row)?)
    }

    pub fn delete_replica(&self, id: &str) -> anyhow::Result<()> {
        self.db.execute("DELETE FROM redis_replicas WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn record_usage(&self, db_id: &str, u: &UsageSample) -> anyhow::Result<()> {
        self.db.execute(
            "INSERT INTO redis_usage (db_id, at, seconds, mem_bytes, commands, net_in, net_out) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![db_id, u.at, u.seconds, u.mem_bytes, u.commands, u.net_in, u.net_out],
        )?;
        Ok(())
    }

    pub fn usage_since(&self, db_id: &str, since: i64) -> anyhow::Result<UsageTotals> {
        Ok(self.db.query_row(
            "SELECT COALESCE(SUM(seconds), 0), COALESCE(SUM(seconds * mem_bytes), 0), COALESCE(SUM(commands), 0),
                    COALESCE(SUM(net_in), 0), COALESCE(SUM(net_out), 0), COALESCE(MAX(mem_bytes), 0)
             FROM redis_usage WHERE db_id = ?1 AND at >= ?2",
            params![db_id, since],
            |r| {
                let byte_seconds: f64 = r.get(1)?;
                Ok(UsageTotals {
                    active_seconds: r.get(0)?,
                    gib_hours: byte_seconds / (1u64 << 30) as f64 / 3600.0,
                    commands: r.get(2)?,
                    net_in_bytes: r.get(3)?,
                    net_out_bytes: r.get(4)?,
                    peak_memory_bytes: r.get(5)?,
                })
            },
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crud_and_usage() {
        let s = Store::memory().unwrap();
        let d = RedisDb {
            id: "rdb_a".into(),
            name: "cache".into(),
            region: "local".into(),
            password: "pw".into(),
            max_memory_mb: 256,
            eviction_policy: "noeviction".into(),
            durability: "async".into(),
            idle_timeout_s: 300,
            history_retention_s: 86_400,
            parent_id: None,
            parent_at: None,
            created_at: 1,
            protected: false,
        };
        s.insert_db(&d).unwrap();
        assert!(s.insert_db(&d).is_err());
        assert_eq!(s.db_by_name("cache").unwrap().unwrap().id, "rdb_a");
        s.insert_replica(&Replica { id: "rre_1".into(), db_id: "rdb_a".into(), region: "local".into(), password: "x".into(), created_at: 2 }).unwrap();
        assert_eq!(s.replicas("rdb_a").unwrap().len(), 1);
        let u = UsageSample { at: 10, seconds: 60, mem_bytes: 1 << 30, commands: 1000, net_in: 5, net_out: 7 };
        s.record_usage("rdb_a", &u).unwrap();
        s.record_usage("rdb_a", &UsageSample { at: 70, commands: 500, ..u }).unwrap();
        let u = s.usage_since("rdb_a", 0).unwrap();
        assert_eq!(u.active_seconds, 120);
        assert!((u.gib_hours - 120.0 / 3600.0).abs() < 1e-9);
        assert_eq!(u.commands, 1500);
        // A node's own catalog joins a shared one without overwriting it.
        let shared = Store::memory().unwrap();
        assert_eq!(shared.import(&s).unwrap(), 1);
        assert_eq!(shared.import(&s).unwrap(), 0);
        assert_eq!(shared.replicas("rdb_a").unwrap().len(), 1);
        s.delete_db("rdb_a", 100).unwrap();
        assert_eq!(s.going(100).unwrap(), [("rdb_a".to_string(), 100)]);
        assert!(s.replicas("rdb_a").unwrap().is_empty());
        assert_eq!(s.usage_since("rdb_a", 0).unwrap().commands, 0);
        // It's noted until it's gone from storage; so is a branch that wasn't listed in time, and
        // that never is any more. One that was is a database like any other.
        s.gone("rdb_a").unwrap();
        for id in ["rdb_b", "rdb_c"] {
            s.begin_branch(id, 200).unwrap();
        }
        assert!(s.going(200 + MAKING_S).unwrap().is_empty());
        s.insert_branch(&RedisDb { id: "rdb_b".into(), ..d.clone() }).unwrap();
        let late = 201 + MAKING_S;
        assert_eq!(s.going(late).unwrap(), [("rdb_c".to_string(), late)]);
        assert!(s.insert_branch(&RedisDb { id: "rdb_c".into(), name: "late".into(), ..d }).is_err());
        assert!(s.db("rdb_c").unwrap().is_none());
        assert!(!s.drop_branch("rdb_b", late).unwrap());
    }
}
