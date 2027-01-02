//! Metadata store: topology, users, permissions, policies and parameters as versioned JSON
//! documents. SQLite on a single node; roll postgres (crate `mq-control`) for clusters, where
//! the version counter doubles as the change feed every broker follows.

use anyhow::Context;
use async_trait::async_trait;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

pub mod kind {
    pub const VHOST: &str = "vhost";
    pub const USER: &str = "user";
    pub const PERMISSION: &str = "permission";
    pub const TOPIC_PERMISSION: &str = "topic_permission";
    pub const EXCHANGE: &str = "exchange";
    pub const QUEUE: &str = "queue";
    pub const BINDING: &str = "binding";
    pub const POLICY: &str = "policy";
    pub const OPERATOR_POLICY: &str = "operator_policy";
    pub const PARAMETER: &str = "parameter";
    pub const GLOBAL_PARAMETER: &str = "global_parameter";
    pub const STREAM_OFFSET: &str = "stream_offset";
    /// The last number of a stream's named publisher (mq-stream's).
    pub const STREAM_PUBLISHER: &str = "stream_publisher";
    /// A retained message (mq-mqtt's).
    pub const MQTT_RETAINED: &str = "mqtt_retained";
    pub const TOKEN: &str = "token";
    pub const WEBHOOK: &str = "webhook";
    pub const DELAYED: &str = "delayed";
    /// When every vhost there was had been given an id, and when people could begin to make some.
    pub const VHOST_IDS: &str = "vhost_ids";
    /// A shovel or federation link that stopped until somebody starts it again (mq-shovel's).
    pub const HELD_LINK: &str = "held_link";
}

/// Join key parts with a separator. A part that has it itself (AMQP takes any text for a name) is written differently.
pub fn key(parts: &[&str]) -> String {
    parts.iter().map(|p| key_part(p)).collect::<Vec<_>>().join("\u{1f}")
}

/// A name as it is within a [`key`]: itself, but for the separator, and the character that stands for it.
pub fn key_part(name: &str) -> Cow<'_, str> {
    if !name.contains(['\u{1e}', '\u{1f}']) {
        return name.into();
    }
    name.replace('\u{1e}', "\u{1e}e").replace('\u{1f}', "\u{1e}s").into()
}

/// Keys of a vhost's rows start with this.
pub fn vhost_prefix(vhost: &str) -> String {
    format!("{}\u{1f}", key_part(vhost))
}

/// Just past every key that starts with `vhost_prefix(vhost)`.
fn vhost_prefix_end(vhost: &str) -> String {
    format!("{}\u{20}", key_part(vhost))
}

/// The parts of a [`key`].
pub fn split_key(k: &str) -> Vec<Cow<'_, str>> {
    let name = |p| match k.contains('\u{1e}') {
        true => str::replace(p, "\u{1e}s", "\u{1f}").replace("\u{1e}e", "\u{1e}").into(),
        false => Cow::Borrowed(p),
    };
    k.split('\u{1f}').map(name).collect()
}

#[derive(Clone, Debug)]
pub struct Change {
    pub version: i64,
    pub kind: String,
    pub key: String,
    /// `None` means deleted.
    pub value: Option<Value>,
}

/// That of a row that names none: an older version wrote it.
pub const NO_GENERATION: &str = "0";

/// Whether the row, which has this generation, is still about the exchange that `had` that one. A row that
/// has lost it was written again by an older version, not declared anew.
pub fn same_exchange(row: &str, had: &str) -> bool {
    row == had || row == NO_GENERATION
}

/// The log a queue's row names.
pub fn generation_of(row: &Value) -> &str {
    row["generation"].as_str().unwrap_or(NO_GENERATION)
}

/// The logs a queue was given since it was last deleted, by its row's [`MetaStore::history`], the
/// one it has now last.
pub fn generations(history: &[Option<Value>]) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for row in history {
        match row {
            None => all.clear(),
            Some(v) => {
                all.retain(|x| x != generation_of(v));
                all.push(generation_of(v).into());
            }
        }
    }
    all
}

/// Whether the queue on the log `generation` is still the one the row stands for. Only a deletion
/// ends that: its declaration may be older than what's kept of the changes.
pub fn same_queue(history: &[Option<Value>], generation: &str) -> bool {
    history.iter().all(Option::is_some) || generations(history).iter().any(|g| g == generation)
}

/// The vhost that a row belongs to, as whoever writes the row knows it: another may have its name by now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Of {
    pub vhost: String,
    /// `None`: it has none yet, as it's from before there were ids. (The next one of its name has one.)
    pub id: Option<String>,
}

impl Of {
    /// Whether `row` is that vhost's, and nobody is deleting it.
    pub fn is(&self, row: Option<&Value>) -> bool {
        row.is_some_and(|r| r["id"].as_str() == self.id.as_deref() && r["deleting"].is_null())
    }
}

/// What became of a write that had to find something ([`MetaStore::write_of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrote {
    /// The row's version.
    At(i64),
    /// The row isn't at the version that was expected, or there is none to delete.
    Not,
    /// The vhost is gone, or is being deleted, or another has its name.
    Another,
}

#[async_trait]
pub trait MetaStore: Send + Sync {
    async fn get(&self, kind: &str, key: &str) -> anyhow::Result<Option<Value>>;
    async fn put(&self, kind: &str, key: &str, value: &Value) -> anyhow::Result<i64>;
    async fn delete(&self, kind: &str, key: &str) -> anyhow::Result<()>;
    async fn list(&self, kind: &str) -> anyhow::Result<Vec<(String, Value)>>;
    /// Rows of `kind` whose key starts with `vhost` (exchanges, queues, bindings: keys
    /// `vhost\u{1f}…`). Waking a vhost reads only
    /// its own rows, however many tenants share the store.
    async fn list_vhost(&self, kind: &str, vhost: &str) -> anyhow::Result<Vec<(String, Value)>> {
        let prefix = vhost_prefix(vhost);
        Ok(self.list(kind).await?.into_iter().filter(|(k, _)| k.starts_with(&prefix)).collect())
    }
    /// Compare-and-set on the row version (`None`: the key must not exist). Returns the new
    /// version, or `None` if someone else won.
    async fn cas(&self, kind: &str, key: &str, expected: Option<i64>, value: &Value) -> anyhow::Result<Option<i64>>;
    /// Delete a row that is at `version`. Whether it was.
    async fn delete_at(&self, kind: &str, key: &str, version: i64) -> anyhow::Result<bool> {
        if self.get_versioned(kind, key).await?.is_none_or(|(_, v)| v != version) {
            return Ok(false);
        }
        self.delete(kind, key).await?;
        Ok(true)
    }
    /// Write (`None`: delete) a row of a vhost, if `of` is still the one that has the name, and if the row is at `expected` where that's
    /// asked for. Both are looked at in the same step as the write: nobody can delete the vhost or make the next one in between.
    async fn write_of(&self, of: &Of, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<Wrote>;
    /// Delete a queue's row if it's at `version`, and its bindings' rows with it: from then on another
    /// node may declare it anew and bind that one. Whether it was.
    async fn delete_queue(&self, vhost: &str, name: &str, version: i64) -> anyhow::Result<bool> {
        let bindings = self.list_vhost(kind::BINDING, vhost).await?;
        if !self.delete_at(kind::QUEUE, &key(&[vhost, name]), version).await? {
            return Ok(false);
        }
        for (k, _) in bindings {
            if matches!(&split_key(&k)[..], [_, _, kind, to, ..] if kind == "q" && to == name) {
                self.delete(kind::BINDING, &k).await?;
            }
        }
        Ok(true)
    }
    /// Current value and version.
    async fn get_versioned(&self, kind: &str, key: &str) -> anyhow::Result<Option<(Value, i64)>>;
    /// Changes after `version` (deletes included), oldest first, and the latest version.
    async fn changes_since(&self, version: i64) -> anyhow::Result<(Vec<Change>, i64)>;
    /// What a row said, oldest first, as far back as the changes are kept. `None`: deleted.
    async fn history(&self, kind: &str, key: &str) -> anyhow::Result<Vec<Option<Value>>> {
        Ok(self.changes_since(0).await?.0.into_iter().filter(|c| c.kind == kind && c.key == key).map(|c| c.value).collect())
    }
    /// [`MetaStore::history`] of several rows, by their keys. One that never said anything has none.
    async fn histories(&self, kind: &str, keys: &[String]) -> anyhow::Result<HashMap<String, Vec<Option<Value>>>> {
        let mut all = HashMap::new();
        for key in keys {
            all.insert(key.clone(), self.history(kind, key).await?);
        }
        Ok(all)
    }
    /// Bumped when another node may have written a change, for a store that can say so (Postgres:
    /// `LISTEN`). A follower then reads [`MetaStore::changes_since`] on a bump instead of on a short
    /// timer. `None`: poll.
    fn changed(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        None
    }
    fn describe(&self) -> String;
}

// ── in-memory (tests) ──

#[derive(Default)]
pub struct MemMeta {
    inner: Mutex<MemInner>,
}

#[derive(Default)]
struct MemInner {
    rows: BTreeMap<(String, String), (Value, i64)>,
    log: Vec<Change>,
    version: i64,
}

impl MemMeta {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

#[async_trait]
impl MetaStore for MemMeta {
    async fn get(&self, kind: &str, key: &str) -> anyhow::Result<Option<Value>> {
        Ok(self.inner.lock().rows.get(&(kind.into(), key.into())).map(|(v, _)| v.clone()))
    }
    async fn put(&self, kind: &str, key: &str, value: &Value) -> anyhow::Result<i64> {
        let mut i = self.inner.lock();
        i.version += 1;
        let v = i.version;
        i.rows.insert((kind.into(), key.into()), (value.clone(), v));
        i.log.push(Change { version: v, kind: kind.into(), key: key.into(), value: Some(value.clone()) });
        Ok(v)
    }
    async fn delete(&self, kind: &str, key: &str) -> anyhow::Result<()> {
        let mut i = self.inner.lock();
        if i.rows.remove(&(kind.into(), key.into())).is_some() {
            i.version += 1;
            let v = i.version;
            i.log.push(Change { version: v, kind: kind.into(), key: key.into(), value: None });
        }
        Ok(())
    }
    async fn list(&self, kind: &str) -> anyhow::Result<Vec<(String, Value)>> {
        Ok(self.inner.lock().rows.iter().filter(|((k, _), _)| k == kind).map(|((_, key), (v, _))| (key.clone(), v.clone())).collect())
    }
    async fn list_vhost(&self, kind: &str, vhost: &str) -> anyhow::Result<Vec<(String, Value)>> {
        let range = (kind.to_string(), vhost_prefix(vhost))..(kind.to_string(), vhost_prefix_end(vhost));
        Ok(self.inner.lock().rows.range(range).map(|((_, key), (v, _))| (key.clone(), v.clone())).collect())
    }
    async fn cas(&self, kind: &str, key: &str, expected: Option<i64>, value: &Value) -> anyhow::Result<Option<i64>> {
        let mut i = self.inner.lock();
        let cur = i.rows.get(&(kind.into(), key.into())).map(|(_, v)| *v);
        if cur != expected {
            return Ok(None);
        }
        i.version += 1;
        let v = i.version;
        i.rows.insert((kind.into(), key.into()), (value.clone(), v));
        i.log.push(Change { version: v, kind: kind.into(), key: key.into(), value: Some(value.clone()) });
        Ok(Some(v))
    }
    async fn delete_at(&self, kind: &str, key: &str, version: i64) -> anyhow::Result<bool> {
        let (mut i, row) = (self.inner.lock(), (kind.to_string(), key.to_string()));
        if i.rows.get(&row).is_none_or(|(_, v)| *v != version) {
            return Ok(false);
        }
        i.rows.remove(&row);
        i.version += 1;
        let v = i.version;
        i.log.push(Change { version: v, kind: row.0, key: row.1, value: None });
        Ok(true)
    }
    async fn write_of(&self, of: &Of, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<Wrote> {
        let (mut i, row) = (self.inner.lock(), (kind.to_string(), key.to_string()));
        if !of.is(i.rows.get(&(kind::VHOST.into(), of.vhost.clone())).map(|(v, _)| v)) {
            return Ok(Wrote::Another);
        }
        let cur = i.rows.get(&row).map(|(_, v)| *v);
        if expected.is_some_and(|e| e != cur) || value.is_none() && cur.is_none() {
            return Ok(Wrote::Not);
        }
        i.version += 1;
        let v = i.version;
        match value {
            Some(value) => _ = i.rows.insert(row.clone(), (value.clone(), v)),
            None => _ = i.rows.remove(&row),
        }
        i.log.push(Change { version: v, kind: row.0, key: row.1, value: value.cloned() });
        Ok(Wrote::At(v))
    }
    async fn get_versioned(&self, kind: &str, key: &str) -> anyhow::Result<Option<(Value, i64)>> {
        Ok(self.inner.lock().rows.get(&(kind.into(), key.into())).cloned())
    }
    async fn changes_since(&self, version: i64) -> anyhow::Result<(Vec<Change>, i64)> {
        let i = self.inner.lock();
        Ok((i.log.iter().filter(|c| c.version > version).cloned().collect(), i.version))
    }
    fn describe(&self) -> String {
        "memory".into()
    }
}

// ── SQLite ──

/// What's written here is on the disk before anybody hears that it is there: a queue that was declared outlives a power cut, as
/// its messages do. Not so for [`BY_THE_WAY`].
pub struct SqliteMeta {
    db: Arc<Mutex<Connection>>,
    path: String,
}

/// Kinds that are written often and that nobody is told of: a power cut may take the last ones. (With `STREAM_OFFSET` and
/// `STREAM_PUBLISHER` they're written a while after the client stored them. The last is mq-http's: an answer to repeat.)
const BY_THE_WAY: [&str; 3] = [kind::STREAM_OFFSET, kind::STREAM_PUBLISHER, "http_idempotency"];

/// `dir`, and the directories it's in that are new: each is an entry of another one.
fn create_dir(dir: &Path) -> anyhow::Result<()> {
    let dir = std::path::absolute(dir)?;
    let new = dir.ancestors().take_while(|d| !d.exists()).count();
    std::fs::create_dir_all(&dir)?;
    if cfg!(unix) {
        dir.ancestors().skip(1).take(new).try_for_each(|d| std::fs::File::open(d)?.sync_all())?;
    }
    Ok(())
}

impl SqliteMeta {
    pub fn open(path: &Path) -> anyhow::Result<Arc<Self>> {
        if let Some(dir) = path.parent() {
            create_dir(dir)?;
        }
        let db = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        // (`fullfsync`: on macOS a sync alone may leave it in the drive.)
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA fullfsync=ON; PRAGMA busy_timeout=5000;
             CREATE TABLE IF NOT EXISTS meta (
               kind TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, version INTEGER NOT NULL,
               PRIMARY KEY (kind, key));
             CREATE TABLE IF NOT EXISTS meta_log (
               version INTEGER PRIMARY KEY, kind TEXT NOT NULL, key TEXT NOT NULL, value TEXT);
             CREATE TABLE IF NOT EXISTS meta_version (id INTEGER PRIMARY KEY CHECK (id = 1), version INTEGER NOT NULL);
             INSERT OR IGNORE INTO meta_version VALUES (1, 0);",
        )?;
        Ok(Arc::new(SqliteMeta { db: Arc::new(Mutex::new(db)), path: path.display().to_string() }))
    }

    fn bump(tx: &rusqlite::Transaction, kind: &str, key: &str, value: Option<&str>) -> rusqlite::Result<i64> {
        let v: i64 = tx.query_row("UPDATE meta_version SET version = version + 1 WHERE id = 1 RETURNING version", [], |r| r.get(0))?;
        tx.execute("INSERT INTO meta_log (version, kind, key, value) VALUES (?1, ?2, ?3, ?4)", params![v, kind, key, value])?;
        // Keep the change feed bounded; followers that fall further behind resync from a list.
        tx.execute("DELETE FROM meta_log WHERE version < ?1", params![v - 100_000])?;
        Ok(v)
    }

    /// Write (`None`: delete) a row if it's at `expected`, if that's asked for. Its version then, or `None`: it isn't at that one, or
    /// there's none to delete. Not on a thread that others need: it waits for the disk.
    async fn write(&self, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<Option<i64>> {
        Ok(match self.write_if(None, kind, key, value, expected).await? {
            Wrote::At(v) => Some(v),
            Wrote::Not | Wrote::Another => None,
        })
    }

    async fn write_if(&self, of: Option<&Of>, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<Wrote> {
        let (db, kind, key, text) = (self.db.clone(), kind.to_string(), key.to_string(), value.map(Value::to_string));
        let of = of.cloned();
        tokio::task::spawn_blocking(move || {
            let mut db = db.lock();
            db.pragma_update(None, "synchronous", if BY_THE_WAY.contains(&&*kind) { "NORMAL" } else { "FULL" })?;
            let tx = db.transaction()?;
            if let Some(of) = &of {
                let row: Option<String> = tx.query_row("SELECT value FROM meta WHERE kind = ?1 AND key = ?2", params![self::kind::VHOST, of.vhost], |r| r.get(0)).optional()?;
                let row: Option<Value> = row.map(|r| serde_json::from_str(&r)).transpose()?;
                if !of.is(row.as_ref()) {
                    return Ok(Wrote::Another);
                }
            }
            let cur: Option<i64> = tx.query_row("SELECT version FROM meta WHERE kind = ?1 AND key = ?2", params![kind, key], |r| r.get(0)).optional()?;
            if expected.is_some_and(|e| e != cur) || text.is_none() && cur.is_none() {
                return Ok(Wrote::Not);
            }
            let v = Self::bump(&tx, &kind, &key, text.as_deref())?;
            match text {
                Some(text) => tx.execute(
                    "INSERT INTO meta (kind, key, value, version) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (kind, key) DO UPDATE SET value = excluded.value, version = excluded.version",
                    params![kind, key, text, v],
                )?,
                None => tx.execute("DELETE FROM meta WHERE kind = ?1 AND key = ?2", params![kind, key])?,
            };
            tx.commit()?;
            Ok(Wrote::At(v))
        })
        .await?
    }
}

#[async_trait]
impl MetaStore for SqliteMeta {
    async fn get(&self, kind: &str, key: &str) -> anyhow::Result<Option<Value>> {
        Ok(self.get_versioned(kind, key).await?.map(|(v, _)| v))
    }
    async fn put(&self, kind: &str, key: &str, value: &Value) -> anyhow::Result<i64> {
        Ok(self.write(kind, key, Some(value), None).await?.unwrap_or(0))
    }
    async fn delete(&self, kind: &str, key: &str) -> anyhow::Result<()> {
        self.write(kind, key, None, None).await?;
        Ok(())
    }
    async fn list(&self, kind: &str) -> anyhow::Result<Vec<(String, Value)>> {
        let db = self.db.lock();
        let mut st = db.prepare_cached("SELECT key, value FROM meta WHERE kind = ?1 ORDER BY key")?;
        let rows = st.query_map(params![kind], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for r in rows {
            let (k, v) = r?;
            out.push((k, serde_json::from_str(&v)?));
        }
        Ok(out)
    }
    async fn list_vhost(&self, kind: &str, vhost: &str) -> anyhow::Result<Vec<(String, Value)>> {
        let db = self.db.lock();
        let mut st = db.prepare_cached("SELECT key, value FROM meta WHERE kind = ?1 AND key >= ?2 AND key < ?3 ORDER BY key")?;
        let rows = st.query_map(params![kind, vhost_prefix(vhost), vhost_prefix_end(vhost)], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for r in rows {
            let (k, v) = r?;
            out.push((k, serde_json::from_str(&v)?));
        }
        Ok(out)
    }
    async fn cas(&self, kind: &str, key: &str, expected: Option<i64>, value: &Value) -> anyhow::Result<Option<i64>> {
        self.write(kind, key, Some(value), Some(expected)).await
    }
    async fn delete_at(&self, kind: &str, key: &str, version: i64) -> anyhow::Result<bool> {
        Ok(self.write(kind, key, None, Some(Some(version))).await?.is_some())
    }
    async fn write_of(&self, of: &Of, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<Wrote> {
        self.write_if(Some(of), kind, key, value, expected).await
    }
    async fn get_versioned(&self, kind: &str, key: &str) -> anyhow::Result<Option<(Value, i64)>> {
        let db = self.db.lock();
        let row: Option<(String, i64)> = db
            .query_row("SELECT value, version FROM meta WHERE kind = ?1 AND key = ?2", params![kind, key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(match row {
            Some((v, ver)) => Some((serde_json::from_str(&v)?, ver)),
            None => None,
        })
    }
    async fn changes_since(&self, version: i64) -> anyhow::Result<(Vec<Change>, i64)> {
        let db = self.db.lock();
        let latest: i64 = db.query_row("SELECT version FROM meta_version WHERE id = 1", [], |r| r.get(0))?;
        let mut st = db.prepare_cached("SELECT version, kind, key, value FROM meta_log WHERE version > ?1 ORDER BY version")?;
        let rows = st.query_map(params![version], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?)))?;
        let mut out = Vec::new();
        for r in rows {
            let (v, kind, key, value) = r?;
            out.push(Change { version: v, kind, key, value: value.map(|s| serde_json::from_str(&s)).transpose()? });
        }
        Ok((out, latest))
    }
    fn describe(&self) -> String {
        format!("sqlite ({})", self.path)
    }
}

/// What every store has to do alike, for the tests of those in other crates too.
#[doc(hidden)]
pub mod tests_of_stores {
    use super::*;
    use serde_json::json;

    /// [`MetaStore::write_of`]: a row is written only for the vhost that whoever writes means.
    pub async fn rows_of_a_vhost(m: &dyn MetaStore, shop: &str) {
        let [old, new, none] = [Some("vh_old"), Some("vh_new"), None].map(|id| Of { vhost: shop.into(), id: id.map(String::from) });
        let (old, new, none) = (&old, &new, &none);
        let row = key(&[shop, "ann"]);
        let write = async |of, value: Option<&Value>, expected| m.write_of(of, kind::PERMISSION, &row, value, expected).await.unwrap();
        let has = async || m.get_versioned(kind::PERMISSION, &row).await.unwrap();
        assert_eq!(write(old, Some(&json!(1)), None).await, Wrote::Another, "there is no such vhost");
        m.put(kind::VHOST, shop, &json!({ "name": shop, "id": "vh_old" })).await.unwrap();
        let Wrote::At(at) = write(old, Some(&json!(1)), None).await else { panic!("it's that vhost's") };
        assert_eq!(has().await, Some((json!(1), at)));
        assert!(m.changes_since(at - 1).await.unwrap().0.iter().any(|c| (c.version, &c.key, &c.value) == (at, &row, &Some(json!(1)))), "others hear of it");
        // As it was expected, or not.
        assert_eq!((write(old, Some(&json!(2)), Some(None)).await, write(old, Some(&json!(2)), Some(Some(at - 1))).await), (Wrote::Not, Wrote::Not));
        let Wrote::At(at) = write(old, Some(&json!(2)), Some(Some(at))).await else { panic!("it was at that version") };
        // It's being deleted.
        m.put(kind::VHOST, shop, &json!({ "name": shop, "id": "vh_old", "deleting": 5 })).await.unwrap();
        assert_eq!((write(old, Some(&json!(3)), None).await, write(old, None, None).await), (Wrote::Another, Wrote::Another));
        // The next one of its name, with a row of the same key.
        m.put(kind::VHOST, shop, &json!({ "name": shop, "id": "vh_new" })).await.unwrap();
        assert_eq!((write(old, Some(&json!(3)), None).await, write(old, None, None).await, write(old, None, Some(Some(at))).await), (Wrote::Another, Wrote::Another, Wrote::Another));
        assert_eq!(has().await, Some((json!(2), at)), "it's as it was");
        // One from before there were ids, for who knows it as that, and for who knows another.
        m.put(kind::VHOST, shop, &json!({ "name": shop })).await.unwrap();
        assert_eq!(write(new, None, None).await, Wrote::Another);
        let Wrote::At(at) = write(none, Some(&json!(2)), None).await else { panic!("neither has an id") };
        m.put(kind::VHOST, shop, &json!({ "name": shop, "id": "vh_new", "deleting": null })).await.unwrap();
        assert_eq!(write(none, None, None).await, Wrote::Another);
        assert!(matches!(write(new, None, Some(Some(at))).await, Wrote::At(_)));
        assert_eq!((has().await, write(new, None, None).await), (None, Wrote::Not));
        // At the same moment as the next one is made: before it or not at all.
        for _ in 0..50 {
            m.put(kind::VHOST, shop, &json!({ "name": shop, "id": "vh_old" })).await.unwrap();
            let (row, next) = (json!(4), json!({ "name": shop, "id": "vh_new" }));
            let (wrote, made) = tokio::join!(write(old, Some(&row), None), m.put(kind::VHOST, shop, &next));
            assert!(matches!(wrote, Wrote::Another) || matches!(wrote, Wrote::At(v) if v < made.unwrap()), "{wrote:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use super::tests_of_stores::rows_of_a_vhost;

    async fn exercise(m: &dyn MetaStore) {
        m.put("q", "a", &json!({"x": 1})).await.unwrap();
        m.put("q", "b", &json!(2)).await.unwrap();
        assert_eq!(m.get("q", "a").await.unwrap(), Some(json!({"x": 1})));
        assert_eq!(m.list("q").await.unwrap().len(), 2);
        let (_, v) = m.get_versioned("q", "a").await.unwrap().unwrap();
        assert!(m.cas("q", "a", Some(v), &json!(3)).await.unwrap().is_some());
        assert!(m.cas("q", "a", Some(v), &json!(4)).await.unwrap().is_none());
        assert!(m.cas("q", "new", None, &json!(5)).await.unwrap().is_some());
        let at = m.get_versioned("q", "b").await.unwrap().unwrap().1;
        assert!(!m.delete_at("q", "b", at - 1).await.unwrap() && m.delete_at("q", "b", at).await.unwrap() && !m.delete_at("q", "b", at).await.unwrap());
        assert!(m.get("q", "b").await.unwrap().is_none());
        m.put("q", "b", &json!(1)).await.unwrap();
        m.delete("q", "b").await.unwrap();
        let (changes, latest) = m.changes_since(0).await.unwrap();
        assert_eq!(changes.last().unwrap().value, None);
        assert_eq!(changes.last().unwrap().version, latest);
        // (One whose name has the separator in it.)
        for k in [key(&["v", "x"]), key(&["v", "y", "z"]), key(&["v2", "x"]), key(&["", "x"]), "v".into(), "vx".into(), key(&["v\u{1f}w", "x"])] {
            m.put("e", &k, &json!(1)).await.unwrap();
        }
        let keys = |v: Vec<(String, Value)>| v.into_iter().map(|(k, _)| k).collect::<Vec<_>>();
        assert_eq!(keys(m.list_vhost("e", "v").await.unwrap()), [key(&["v", "x"]), key(&["v", "y", "z"])]);
        assert_eq!(keys(m.list_vhost("e", "").await.unwrap()), [key(&["", "x"])]);
        assert!(m.list_vhost("q", "v").await.unwrap().is_empty());
        rows_of_a_vhost(m, "shop").await;
    }

    #[test]
    fn a_queue_deleted_since_has_only_its_new_log() {
        let row = |g: &str| Some(json!({ "generation": g }));
        assert_eq!(generations(&[row("a"), row("b")]), ["a", "b"]);
        assert_eq!(generations(&[row("a"), row("b"), row("a")]), ["b", "a"], "the last one named");
        assert_eq!(generations(&[row("a"), None, row("b")]), ["b"]);
        assert!(generations(&[row("a"), None]).is_empty());
        assert!(same_queue(&[row("a"), row("b")], "a") && same_queue(&[row("b")], "a"));
        assert!(!same_queue(&[row("a"), None, row("b")], "a") && !same_queue(&[None, row("b")], "a"));
    }

    #[tokio::test]
    async fn mem() {
        exercise(MemMeta::new().as_ref()).await;
    }

    #[tokio::test]
    async fn sqlite() {
        let p = std::env::temp_dir().join(format!("mq-meta-{}.db", crate::rand_u64()));
        exercise(SqliteMeta::open(&p).unwrap().as_ref()).await;
        std::fs::remove_file(p).ok();
    }

    /// (What a power cut would take can't be seen here: how the last write was made can.)
    #[tokio::test]
    async fn what_somebody_was_told_is_on_the_disk() {
        let dir = std::env::temp_dir().join(format!("mq-meta-{}", crate::rand_u64()));
        let m = SqliteMeta::open(&dir.join("new/meta.db")).unwrap();
        let synced = || m.db.lock().query_row("PRAGMA synchronous", [], |r| r.get::<_, i64>(0)).unwrap() >= 2;
        for kind in [kind::QUEUE, kind::EXCHANGE, kind::BINDING, kind::USER, kind::PERMISSION, kind::POLICY, kind::PARAMETER, kind::VHOST, kind::VHOST_IDS, kind::MQTT_RETAINED] {
            m.put(kind::STREAM_OFFSET, "o", &json!(1)).await.unwrap();
            assert!(!synced());
            let at = m.cas(kind, "a", None, &json!(1)).await.unwrap().unwrap();
            assert!(synced(), "{kind}");
            m.put(kind::STREAM_OFFSET, "o", &json!(2)).await.unwrap();
            assert!(m.delete_at(kind, "a", at).await.unwrap() && synced(), "{kind}");
        }
        std::fs::remove_dir_all(dir).ok();
    }
}
