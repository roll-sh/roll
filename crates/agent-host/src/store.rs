//! The daemon's entity store: `agent.db`, SQLite in WAL mode (docs/code/agents.md, "Sequences,
//! sync and resume").
//!
//! Every record is kept once, at its newest `seq` (the key is `(kind, id)`), so "everything after
//! `seq` N" is a range scan on the `seq` index and a replay never repeats a record. Deleting a
//! record writes a `Removed` tombstone under the same key, which replays like any other upsert.
//! Command receipts (T3's `CommandReceiptStore`) make command ids idempotent across restarts, and
//! `thread_state` holds the orchestrator's private per-thread state (native conversation ids,
//! pending handoffs) that is never mirrored.
//!
//! Most of the file is what finished steps did (commands and their output), which is hardly read
//! again: a finished node or run is kept compressed ([`keep`]), and what deletes free goes back to
//! the disk ([`Store::tidy`]).
//!
//! A write commits before its `on_commit` callback runs, and the callback runs under the store's
//! lock: the orchestrator broadcasts there, so subscribers see upserts in `seq` order and never
//! see one that isn't durable.

use agent_proto::{Entity, EntityKind, NodeStatus, Reply, Stamped, ThreadId};
use anyhow::Context;
use rusqlite::types::{Type, Value, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Mutex;

/// Migrations, applied in order; `PRAGMA user_version` is how many have run.
const MIGRATIONS: &[&str] = &[
    "CREATE TABLE entities (
         kind TEXT NOT NULL,
         id TEXT NOT NULL,
         thread TEXT,
         removed INTEGER NOT NULL DEFAULT 0,
         seq INTEGER NOT NULL,
         json TEXT NOT NULL,
         PRIMARY KEY (kind, id)
     );
     CREATE UNIQUE INDEX entities_seq ON entities (seq);
     CREATE INDEX entities_thread ON entities (thread, kind);
     CREATE TABLE counters (name TEXT PRIMARY KEY, value INTEGER NOT NULL);
     INSERT INTO counters (name, value) VALUES ('seq', 0);
     CREATE TABLE receipts (id TEXT PRIMARY KEY, reply TEXT NOT NULL, at INTEGER NOT NULL);
     CREATE TABLE thread_state (thread TEXT PRIMARY KEY, json TEXT NOT NULL);",
    // Receipts are per sender (two clients may pick the same id), and a command's receipt is
    // written before it runs (`reply` NULL until it is done), so a crash can't run it twice.
    "DROP TABLE receipts;
     CREATE TABLE receipts (sender TEXT NOT NULL, id TEXT NOT NULL, reply TEXT, at INTEGER NOT NULL, PRIMARY KEY (sender, id));",
    // The daemon's own settings (`machine` = the machine's settings, set from roll).
    "CREATE TABLE settings (key TEXT PRIMARY KEY, json TEXT NOT NULL);",
    // `json` is text, or a blob when it's compressed. `open` = 1: a node still running or waiting,
    // which a start looks for among all there ever were. `unpacked`: records up to this seq may
    // still be uncompressed from before ([`Store::tidy`] works down from it, then drops it).
    "ALTER TABLE entities ADD COLUMN open INTEGER NOT NULL DEFAULT 0;
     UPDATE entities SET open = 1 WHERE kind = 'node' AND removed = 0 AND json_extract(json, '$.status') IN ('running', 'waiting');
     CREATE INDEX entities_open ON entities (seq) WHERE open = 1;
     INSERT INTO counters (name, value) SELECT 'unpacked', value FROM counters WHERE name = 'seq';",
];

/// Records shorter than this stay text: compressing them saves next to nothing.
const PACK_FROM: usize = 512;
/// What one [`Store::tidy`] step compresses at most, so that a write never waits long for it.
const PACK_ROWS: usize = 64;
const PACK_BYTES: usize = 1 << 20;
/// Pages one step gives back to the disk, and how many free ones stay for the next writes.
const FREE_PAGES: i64 = 16;
const SPARE_PAGES: i64 = 256;

/// What the store knows about a command id ([`Store::begin_command`]).
#[derive(Debug, PartialEq)]
pub enum Receipt {
    /// Never seen: it is recorded as started now, and runs.
    New,
    /// It ran: its reply.
    Done(Box<Reply>),
    /// It started and never finished: the daemon stopped while it ran. It doesn't run again.
    Interrupted,
}

pub struct Store {
    db: Mutex<Connection>,
}

pub fn kind_name(kind: EntityKind) -> &'static str {
    match kind {
        EntityKind::Project => "project",
        EntityKind::Thread => "thread",
        EntityKind::Run => "run",
        EntityKind::Node => "node",
        EntityKind::Request => "request",
        EntityKind::Checkpoint => "checkpoint",
        EntityKind::Terminal => "terminal",
    }
}

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Store> {
        let mut db = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        private(path);
        shrinkable(&db);
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.pragma_update(None, "foreign_keys", "ON")?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        migrate(&mut db)?;
        Ok(Store { db: Mutex::new(db) })
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        // A panic while holding the lock can't leave SQLite half-written (transactions roll
        // back on drop), so a poisoned lock is still usable.
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes `entities` in one transaction, each with the next `seq`, then calls `on_commit`
    /// with the stamped records while still holding the lock.
    pub fn put(&self, entities: Vec<Entity>, on_commit: impl FnOnce(&[Stamped])) -> anyhow::Result<Vec<Stamped>> {
        if entities.is_empty() {
            return Ok(Vec::new());
        }
        let mut db = self.db();
        let tx = db.transaction()?;
        let mut seq = tx.query_row("SELECT value FROM counters WHERE name = 'seq'", [], |r| r.get::<_, i64>(0))? as u64;
        let mut stamped = Vec::with_capacity(entities.len());
        {
            // Replaced, not updated: SQLite merges pages left half empty only when a row is deleted.
            let mut upsert =
                tx.prepare_cached("INSERT OR REPLACE INTO entities (kind, id, thread, removed, seq, json, open) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
            for entity in entities {
                seq += 1;
                let json = serde_json::to_string(&entity)?;
                upsert.execute(params![
                    kind_name(entity.kind()),
                    entity.id(),
                    entity.thread().map(|t| t.as_str()),
                    matches!(entity, Entity::Removed(_)),
                    seq as i64,
                    keep(&entity, json)?,
                    matches!(&entity, Entity::Node(n) if !ended(n.status)),
                ])?;
                stamped.push(Stamped { seq, entity });
            }
        }
        tx.execute("UPDATE counters SET value = ?1 WHERE name = 'seq'", [seq as i64])?;
        tx.commit()?;
        on_commit(&stamped);
        Ok(stamped)
    }

    /// The newest `seq` handed out.
    pub fn last_seq(&self) -> anyhow::Result<u64> {
        Ok(self.db().query_row("SELECT value FROM counters WHERE name = 'seq'", [], |r| r.get::<_, i64>(0))? as u64)
    }

    /// Records (tombstones included) with `seq > after`, oldest first.
    pub fn since(&self, after: u64, limit: usize) -> anyhow::Result<Vec<Stamped>> {
        let db = self.db();
        let mut stmt = db.prepare_cached("SELECT seq, json FROM entities WHERE seq > ?1 ORDER BY seq LIMIT ?2")?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt.query_map(params![after as i64, limit], |r| Ok((r.get::<_, i64>(0)?, json(r, 1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, json) = row?;
            out.push(Stamped { seq: seq as u64, entity: serde_json::from_str(&json)? });
        }
        Ok(out)
    }

    /// A live record (not a tombstone).
    pub fn get(&self, kind: EntityKind, id: &str) -> anyhow::Result<Option<Entity>> {
        let db = self.db();
        let json: Option<String> = db
            .query_row(
                "SELECT json FROM entities WHERE kind = ?1 AND id = ?2 AND removed = 0",
                params![kind_name(kind), id],
                |r| json(r, 0),
            )
            .optional()?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    /// Every live record of a kind, oldest change first.
    pub fn list(&self, kind: EntityKind) -> anyhow::Result<Vec<Entity>> {
        self.query("SELECT json FROM entities WHERE kind = ?1 AND removed = 0 ORDER BY seq", params![kind_name(kind)])
    }

    /// A thread's live records of a kind, oldest change first.
    pub fn of_thread(&self, thread: &ThreadId, kind: EntityKind) -> anyhow::Result<Vec<Entity>> {
        self.query(
            "SELECT json FROM entities WHERE thread = ?1 AND kind = ?2 AND removed = 0 ORDER BY seq",
            params![thread.as_str(), kind_name(kind)],
        )
    }

    /// The nodes still running or waiting, oldest change first.
    pub fn open_nodes(&self) -> anyhow::Result<Vec<Entity>> {
        self.query("SELECT json FROM entities WHERE open = 1 ORDER BY seq", [])
    }

    fn query(&self, sql: &str, params: impl rusqlite::Params) -> anyhow::Result<Vec<Entity>> {
        let db = self.db();
        let mut stmt = db.prepare_cached(sql)?;
        let rows = stmt.query_map(params, |r| json(r, 0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::from_str(&row?)?);
        }
        Ok(out)
    }

    /// One short step of keeping the file small: compresses some of the records an older roll wrote
    /// as text, newest first, and once there are none gives some free pages back to the disk.
    /// `false`: there's nothing left to do. A record keeps its `seq`: nothing is mirrored again.
    pub fn tidy(&self) -> anyhow::Result<bool> {
        let mut db = self.db();
        Ok(pack_older(&mut db)? || give_back(&db)?)
    }

    /// Looks a command up by who sent it and its id, and records it as started when it is new,
    /// in one transaction.
    pub fn begin_command(&self, sender: &str, id: &str, at: u64) -> anyhow::Result<Receipt> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let found: Option<Option<String>> = tx
            .query_row("SELECT reply FROM receipts WHERE sender = ?1 AND id = ?2", params![sender, id], |r| r.get(0))
            .optional()?;
        let receipt = match found {
            Some(Some(json)) => Receipt::Done(Box::new(serde_json::from_str(&json)?)),
            Some(None) => Receipt::Interrupted,
            None => {
                tx.execute("INSERT INTO receipts (sender, id, reply, at) VALUES (?1, ?2, NULL, ?3)", params![sender, id, at as i64])?;
                Receipt::New
            }
        };
        tx.commit()?;
        Ok(receipt)
    }

    /// A started command's reply: returned for its id from now on.
    pub fn finish_command(&self, sender: &str, id: &str, reply: &Reply) -> anyhow::Result<()> {
        self.db().execute(
            "UPDATE receipts SET reply = ?3 WHERE sender = ?1 AND id = ?2",
            params![sender, id, serde_json::to_string(reply)?],
        )?;
        Ok(())
    }

    /// Forgets a started command that changed nothing, so its id can run again.
    pub fn forget_command(&self, sender: &str, id: &str) -> anyhow::Result<()> {
        self.db().execute("DELETE FROM receipts WHERE sender = ?1 AND id = ?2", params![sender, id])?;
        Ok(())
    }

    /// The ids of what agents' commands (`agent:<name>`) made, as far back as receipts are kept.
    pub fn made_by_agents(&self) -> anyhow::Result<std::collections::HashSet<String>> {
        let db = self.db();
        // Senders from `agent:` up to, not including, `agent;` (the next character).
        let mut stmt = db.prepare("SELECT reply FROM receipts WHERE sender >= 'agent:' AND sender < 'agent;' AND reply IS NOT NULL")?;
        let replies = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        Ok(replies.iter().filter_map(|r| if let Ok(Reply::Created { id }) = serde_json::from_str(r) { Some(id) } else { None }).collect())
    }

    /// Forgets receipts older than `before`; returns how many.
    pub fn prune_receipts(&self, before: u64) -> anyhow::Result<usize> {
        Ok(self.db().execute("DELETE FROM receipts WHERE at < ?1", [before as i64])?)
    }

    pub fn thread_state<T: DeserializeOwned>(&self, thread: &ThreadId) -> anyhow::Result<Option<T>> {
        let db = self.db();
        let json: Option<String> = db
            .query_row("SELECT json FROM thread_state WHERE thread = ?1", [thread.as_str()], |r| r.get(0))
            .optional()?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    pub fn put_thread_state<T: Serialize>(&self, thread: &ThreadId, state: &T) -> anyhow::Result<()> {
        self.db().execute(
            "INSERT INTO thread_state (thread, json) VALUES (?1, ?2) ON CONFLICT (thread) DO UPDATE SET json = excluded.json",
            params![thread.as_str(), serde_json::to_string(state)?],
        )?;
        Ok(())
    }

    pub fn delete_thread_state(&self, thread: &ThreadId) -> anyhow::Result<()> {
        self.db().execute("DELETE FROM thread_state WHERE thread = ?1", [thread.as_str()])?;
        Ok(())
    }

    /// Forgets everything but the usable projects, which become new ones, and keeps `setting` =
    /// `value` to say so, in one transaction: how many projects ([`crate::copied`]).
    pub fn start_as_copy(&self, setting: &str, value: &str) -> anyhow::Result<usize> {
        let projects: Vec<Entity> = self
            .list(EntityKind::Project)?
            .into_iter()
            .filter_map(|e| match e {
                Entity::Project(mut p) if p.clone_status.is_none() => {
                    p.id = agent_proto::ProjectId::from_suffix(&format!("{:016x}", rand::random::<u64>()));
                    Some(Entity::Project(p))
                }
                _ => None,
            })
            .collect();
        let mut db = self.db();
        // What's deleted leaves the file too, its write-ahead log included.
        db.pragma_update(None, "secure_delete", "ON")?;
        let tx = db.transaction()?;
        tx.execute_batch("DELETE FROM entities; DELETE FROM receipts; DELETE FROM thread_state; DELETE FROM settings;")?;
        let mut seq = tx.query_row("SELECT value FROM counters WHERE name = 'seq'", [], |r| r.get::<_, i64>(0))?;
        for p in &projects {
            seq += 1;
            tx.execute(
                "INSERT INTO entities (kind, id, thread, removed, seq, json) VALUES ('project', ?1, NULL, 0, ?2, ?3)",
                params![p.id(), seq, serde_json::to_string(p)?],
            )?;
        }
        tx.execute("UPDATE counters SET value = ?1 WHERE name = 'seq'", [seq])?;
        tx.execute("INSERT INTO settings (key, json) VALUES (?1, ?2)", params![setting, serde_json::to_string(value)?])?;
        tx.commit()?;
        db.pragma_update(None, "secure_delete", "OFF")?;
        db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(projects.len())
    }

    /// A setting the daemon keeps (never mirrored as a record).
    pub fn setting<T: DeserializeOwned>(&self, key: &str) -> anyhow::Result<Option<T>> {
        let json: Option<String> = self.db().query_row("SELECT json FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    pub fn put_setting<T: Serialize>(&self, key: &str, value: &T) -> anyhow::Result<()> {
        self.db().execute(
            "INSERT INTO settings (key, json) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET json = excluded.json",
            params![key, serde_json::to_string(value)?],
        )?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> anyhow::Result<()> {
        self.db().execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }
}

/// `agent.db` holds endpoint keys (`endpoints.rs`): only its user reads it. SQLite gives its
/// `-wal` and `-shm` files the database's mode.
fn private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            tracing::warn!("couldn't make {} private: {e}", path.display());
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn ended(status: NodeStatus) -> bool {
    !matches!(status, NodeStatus::Running | NodeStatus::Waiting)
}

/// How a record's JSON is stored: compressed once a node or a run is over (one that streams is
/// written twice a second, and threads and projects are read all the time).
fn keep(entity: &Entity, json: String) -> std::io::Result<Value> {
    let over = match entity {
        Entity::Node(n) => ended(n.status),
        Entity::Run(r) => r.status.is_terminal(),
        _ => false,
    };
    if !over || json.len() < PACK_FROM {
        return Ok(Value::Text(json));
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(json.as_bytes())?;
    let packed = z.finish()?;
    Ok(if packed.len() < json.len() { Value::Blob(packed) } else { Value::Text(json) })
}

/// A record's JSON as [`keep`] stored it.
fn json(row: &Row<'_>, column: usize) -> rusqlite::Result<String> {
    let ValueRef::Blob(packed) = row.get_ref(column)? else { return row.get(column) };
    let mut json = String::new();
    flate2::read::ZlibDecoder::new(packed)
        .read_to_string(&mut json)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(column, Type::Blob, Box::new(e)))?;
    Ok(json)
}

fn pack_older(db: &mut Connection) -> anyhow::Result<bool> {
    let tx = db.transaction()?;
    let Some(mut from) = tx.query_row("SELECT value FROM counters WHERE name = 'unpacked'", [], |r| r.get::<_, i64>(0)).optional()? else {
        return Ok(false);
    };
    {
        let mut next = tx.prepare_cached("SELECT seq, json FROM entities WHERE seq <= ?1 ORDER BY seq DESC LIMIT 1")?;
        // Replaced, as in [`Store::put`]: updated, most of the space would stay in half-empty pages.
        let mut pack = tx.prepare_cached(
            "INSERT OR REPLACE INTO entities (kind, id, thread, removed, seq, json, open)
             SELECT kind, id, thread, removed, seq, ?2, open FROM entities WHERE seq = ?1",
        )?;
        let mut bytes = 0;
        for _ in 0..PACK_ROWS {
            let Some((seq, text)) = next.query_row([from], |r| Ok((r.get::<_, i64>(0)?, json(r, 1)?))).optional()? else {
                from = 0;
                break;
            };
            from = seq - 1;
            bytes += text.len();
            // One this version can't read stays as it is.
            if let Ok(entity) = serde_json::from_str::<Entity>(&text)
                && let packed @ Value::Blob(_) = keep(&entity, text)?
            {
                pack.execute(params![seq, packed])?;
            }
            if bytes >= PACK_BYTES {
                break;
            }
        }
    }
    if from > 0 {
        tx.execute("UPDATE counters SET value = ?1 WHERE name = 'unpacked'", [from])?;
    } else {
        tx.execute("DELETE FROM counters WHERE name = 'unpacked'", [])?;
    }
    tx.commit()?;
    Ok(true)
}

fn give_back(db: &Connection) -> anyhow::Result<bool> {
    let free = || db.pragma_query_value(None, "freelist_count", |r| r.get::<_, i64>(0));
    let before = free()?;
    if before <= SPARE_PAGES {
        return Ok(false);
    }
    // It frees one page a step, and `execute_batch` takes only the first.
    let mut stmt = db.prepare(&format!("PRAGMA incremental_vacuum({FREE_PAGES})"))?;
    let mut rows = stmt.query([])?;
    while rows.next()?.is_some() {}
    drop(rows);
    Ok(free()? < before)
}

/// Lets the file give free pages back (`auto_vacuum`), which SQLite decides when a file is made:
/// one from before is rebuilt once. That needs room for a second copy, so on a full disk it stays
/// as it is until a later start.
fn shrinkable(db: &Connection) {
    const INCREMENTAL: i64 = 2;
    let set = || -> rusqlite::Result<()> {
        if db.pragma_query_value(None, "auto_vacuum", |r| r.get::<_, i64>(0))? == INCREMENTAL {
            return Ok(());
        }
        db.pragma_update(None, "auto_vacuum", INCREMENTAL)?;
        if db.pragma_query_value(None, "page_count", |r| r.get::<_, i64>(0))? > 0 {
            db.execute("VACUUM", [])?;
        }
        Ok(())
    };
    if let Err(e) = set() {
        tracing::warn!("agent.db can't give space back yet: {e}");
    }
}

fn migrate(db: &mut Connection) -> anyhow::Result<()> {
    let version = db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? as usize;
    if version > MIGRATIONS.len() {
        anyhow::bail!("agent.db is from a newer roll (schema {version}, this one knows {})", MIGRATIONS.len());
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
        let tx = db.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}
