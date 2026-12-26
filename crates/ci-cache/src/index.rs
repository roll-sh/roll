//! What's cached: reservations, entries, and dropped entries whose bytes are still to be deleted.
//!
//! Matching follows GitHub's documentation (github/docs
//! `content/actions/reference/workflows-and-actions/dependency-caching.md`, "Cache key matching"):
//! in each scope, the key exactly, then the newest entry the key is a prefix of, then the same for
//! each restore key in order; only then the next scope. The version always has to be the same.

use crate::{DOWNLOAD_URL, MAX_BLOCKS, OWNER_BYTES, RESERVED, TOUCH_EVERY, UNUSED};
use code_sql::{Db, Isolation, OptionalExtension, params};
use std::time::Duration;

/// What names an entry. `scope` is opaque here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryKey {
    pub owner: String,
    pub repo: String,
    pub scope: String,
    pub version: String,
    pub key: String,
}

/// A search: `scopes` in order, and in each `keys` in order.
#[derive(Clone, Debug)]
pub struct Lookup {
    pub owner: String,
    pub repo: String,
    pub scopes: Vec<String>,
    pub version: String,
    pub keys: Vec<String>,
}

/// The entry a [`Lookup`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub key: String,
    pub token: String,
    /// The object that has its bytes, or lists the blocks that do.
    pub object: String,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finalized {
    /// The entry's id. Also for one finalized before with the same size: a client's retry.
    Done(i64),
    NotReserved,
    /// The bytes uploaded aren't as many as the client says (`None`: nothing was uploaded).
    WrongSize(Option<u64>),
}

/// A dropped entry whose bytes can be deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retired {
    pub id: i64,
    pub token: String,
}

/// The index. Calls block on the database; times are milliseconds since the epoch.
pub trait Index: Send + Sync + 'static {
    /// Take `entry` for one uploader, who is given `token`. `false` when it exists or somebody
    /// else holds it.
    fn reserve(&self, entry: &EntryKey, token: &str, now: i64) -> anyhow::Result<bool>;

    /// Whether `token`'s upload may store `objects` more: it's still a reservation, and stays
    /// inside twice the parts an entry may have (retries are counted again).
    fn admit(&self, token: &str, objects: usize) -> anyhow::Result<bool>;

    /// `token`'s bytes are complete, in `object`. `false` when it's no longer a reservation.
    fn uploaded(&self, token: &str, object: &str, size: u64) -> anyhow::Result<bool>;

    /// Make a reservation whose bytes are complete an entry others find.
    fn finalize(&self, entry: &EntryKey, size: u64, now: i64) -> anyhow::Result<Finalized>;

    /// Find an entry and note that it was used.
    fn lookup(&self, lookup: &Lookup, now: i64) -> anyhow::Result<Option<Hit>>;

    /// The bytes of `owner`'s entries.
    fn usage(&self, owner: &str) -> anyhow::Result<u64>;

    /// Drop reservations never finalized, entries unused too long, and the least recently used
    /// entries of owners over their limit.
    fn retire(&self, now: i64) -> anyhow::Result<()>;

    /// Some dropped entries no download URL can still name, by id, after `after`.
    fn retired(&self, now: i64, after: i64) -> anyhow::Result<Vec<Retired>>;

    /// Dropped entries whose bytes are gone.
    fn forget(&self, ids: &[i64]) -> anyhow::Result<()>;
}

/// `state`: 0 reserved, 1 an entry, 2 dropped (its bytes can be deleted from `delete_at` on).
/// Literals in the statements below, so that they match the partial indexes.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS ci_cache_entries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    scope TEXT NOT NULL,
    version TEXT NOT NULL,
    key TEXT NOT NULL,
    token TEXT NOT NULL,
    state INTEGER NOT NULL,
    object TEXT,
    size INTEGER,
    admitted INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    last_used INTEGER NOT NULL,
    delete_at INTEGER
);
CREATE UNIQUE INDEX IF NOT EXISTS ci_cache_live ON ci_cache_entries (owner, repo, scope, version, key) WHERE state < 2;
CREATE UNIQUE INDEX IF NOT EXISTS ci_cache_token ON ci_cache_entries (token);
CREATE INDEX IF NOT EXISTS ci_cache_find ON ci_cache_entries (owner, repo, scope, version, key, id) WHERE state = 1;
CREATE INDEX IF NOT EXISTS ci_cache_reserved ON ci_cache_entries (created_at) WHERE state = 0;
CREATE INDEX IF NOT EXISTS ci_cache_unused ON ci_cache_entries (last_used) WHERE state = 1;
CREATE INDEX IF NOT EXISTS ci_cache_owner ON ci_cache_entries (owner, last_used, size) WHERE state = 1;
CREATE INDEX IF NOT EXISTS ci_cache_dropped ON ci_cache_entries (id) WHERE state = 2;
";

/// Rows a sweep handles at a time.
const BATCH: i64 = 500;

/// The index in SQLite (one node) or Postgres (many).
///
/// The writes are single statements that check what they change, or rest on the unique index, so
/// read committed is enough and jobs racing for one key don't make each other start over.
pub struct SqlIndex(Db);

impl SqlIndex {
    pub fn open(db: Db) -> code_sql::Result<SqlIndex> {
        db.ensure_schema(SCHEMA)?;
        Ok(SqlIndex(db))
    }

    fn execute(&self, sql: &str, params: impl code_sql::Params) -> code_sql::Result<usize> {
        self.0.write_with(Isolation::ReadCommitted, |c| c.execute(sql, &params))
    }

    /// Drop `owner`'s least recently used entries until it's inside its limit.
    fn evict(&self, owner: &str, now: i64) -> code_sql::Result<()> {
        self.0.write(|c| {
            let mut over = owner_bytes(c, owner)? - OWNER_BYTES as i64;
            while over > 0 {
                let oldest = c.query("SELECT id, size FROM ci_cache_entries WHERE owner = ? AND state = 1 ORDER BY last_used LIMIT ?", params![owner, BATCH], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })?;
                if oldest.is_empty() {
                    break;
                }
                let mut drop = Vec::new();
                for (id, size) in oldest {
                    if over <= 0 {
                        break;
                    }
                    over -= size;
                    drop.push([now + ms(DOWNLOAD_URL), id]);
                }
                c.execute_many("UPDATE ci_cache_entries SET state = 2, delete_at = ? WHERE id = ?", drop)?;
            }
            Ok(())
        })
    }
}

impl Index for SqlIndex {
    fn reserve(&self, e: &EntryKey, token: &str, now: i64) -> anyhow::Result<bool> {
        let name = [&e.owner, &e.repo, &e.scope, &e.version, &e.key];
        let stale = now - ms(RESERVED);
        // Hundreds of jobs of one push save the same key: all but the first only read.
        let taken = self.0.query_row(
            "SELECT 1 FROM ci_cache_entries WHERE owner = ? AND repo = ? AND scope = ? AND version = ? AND key = ? AND state < 2 AND (state = 1 OR created_at > ?)",
            params![name[0], name[1], name[2], name[3], name[4], stale],
            |_| Ok(()),
        );
        if taken.optional()?.is_some() {
            return Ok(false);
        }
        let won = self.0.write_with(Isolation::ReadCommitted, |c| {
            c.execute(
                "UPDATE ci_cache_entries SET state = 2, delete_at = ? WHERE owner = ? AND repo = ? AND scope = ? AND version = ? AND key = ? AND state < 2 AND state = 0 AND created_at <= ?",
                params![now, name[0], name[1], name[2], name[3], name[4], stale],
            )?;
            c.execute(
                "INSERT INTO ci_cache_entries (owner, repo, scope, version, key, token, state, created_at, last_used) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?7) ON CONFLICT DO NOTHING",
                params![name[0], name[1], name[2], name[3], name[4], token, now],
            )
        })?;
        Ok(won == 1)
    }

    fn admit(&self, token: &str, objects: usize) -> anyhow::Result<bool> {
        let n = self.execute(
            "UPDATE ci_cache_entries SET admitted = admitted + ?1 WHERE token = ?2 AND state = 0 AND admitted + ?1 <= ?3",
            params![objects, token, 2 * MAX_BLOCKS],
        )?;
        Ok(n == 1)
    }

    fn uploaded(&self, token: &str, object: &str, size: u64) -> anyhow::Result<bool> {
        let n = self.execute("UPDATE ci_cache_entries SET object = ?, size = ? WHERE token = ? AND state = 0", params![object, size, token])?;
        Ok(n == 1)
    }

    fn finalize(&self, e: &EntryKey, size: u64, now: i64) -> anyhow::Result<Finalized> {
        let done = self.0.write_with(Isolation::ReadCommitted, |c| {
            let live = c.query_row(
                "SELECT id, state, size FROM ci_cache_entries WHERE owner = ? AND repo = ? AND scope = ? AND version = ? AND key = ? AND state < 2",
                [&e.owner, &e.repo, &e.scope, &e.version, &e.key],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<u64>>(2)?)),
            );
            let Some((id, state, uploaded)) = live.optional()? else { return Ok(Finalized::NotReserved) };
            if uploaded != Some(size) {
                return Ok(Finalized::WrongSize(uploaded));
            }
            if state == 1 {
                return Ok(Finalized::Done(id));
            }
            match c.execute("UPDATE ci_cache_entries SET state = 1, last_used = ? WHERE id = ? AND state = 0 AND size = ?", params![now, id, size])? {
                1 => Ok(Finalized::Done(id)),
                _ => Ok::<_, code_sql::Error>(Finalized::NotReserved),
            }
        })?;
        Ok(done)
    }

    fn lookup(&self, l: &Lookup, now: i64) -> anyhow::Result<Option<Hit>> {
        let (sql, params) = lookup_sql(l);
        let found = self.0.query_row(&sql, params.as_slice(), |r| {
            let hit = Hit { key: r.get(1)?, token: r.get(2)?, object: r.get(3)?, size: r.get(4)? };
            Ok((r.get::<_, i64>(0)?, hit, r.get::<_, i64>(5)?))
        });
        let Some((id, hit, last_used)) = found.optional()? else { return Ok(None) };
        let before = now - ms(TOUCH_EVERY);
        if last_used <= before {
            self.execute("UPDATE ci_cache_entries SET last_used = ? WHERE id = ? AND state = 1 AND last_used <= ?", params![now, id, before])?;
        }
        Ok(Some(hit))
    }

    fn usage(&self, owner: &str) -> anyhow::Result<u64> {
        Ok(self.0.read(|c| owner_bytes(c, owner))? as u64)
    }

    fn retire(&self, now: i64) -> anyhow::Result<()> {
        // Nobody was ever given a download URL of a reservation: its bytes go at once.
        self.execute("UPDATE ci_cache_entries SET state = 2, delete_at = ?1 WHERE state = 0 AND created_at <= ?2", [now, now - ms(RESERVED)])?;
        self.execute("UPDATE ci_cache_entries SET state = 2, delete_at = ?1 WHERE state = 1 AND last_used <= ?2", [now + ms(DOWNLOAD_URL), now - ms(UNUSED)])?;
        let over = format!("SELECT owner FROM ci_cache_entries WHERE state = 1 GROUP BY owner HAVING SUM(size) > {OWNER_BYTES}");
        for owner in self.0.query(&over, (), |r| r.get::<_, String>(0))? {
            self.evict(&owner, now)?;
        }
        Ok(())
    }

    fn retired(&self, now: i64, after: i64) -> anyhow::Result<Vec<Retired>> {
        Ok(self.0.query("SELECT id, token FROM ci_cache_entries WHERE state = 2 AND id > ? AND delete_at <= ? ORDER BY id LIMIT ?", [after, now, BATCH], |r| {
            Ok(Retired { id: r.get(0)?, token: r.get(1)? })
        })?)
    }

    fn forget(&self, ids: &[i64]) -> anyhow::Result<()> {
        self.0.write_with(Isolation::ReadCommitted, |c| c.execute_many("DELETE FROM ci_cache_entries WHERE id = ? AND state = 2", ids.iter().map(|id| [*id])))?;
        Ok(())
    }
}

fn owner_bytes(c: &code_sql::Conn<'_>, owner: &str) -> code_sql::Result<i64> {
    c.query_row("SELECT COALESCE(SUM(size), 0) FROM ci_cache_entries WHERE owner = ? AND state = 1", [owner], |r| r.get(0))
}

/// One statement for the whole search: an index probe or a range of `ci_cache_find` per scope and
/// key, ranked in the order they're tried.
fn lookup_sql(l: &Lookup) -> (String, Vec<String>) {
    const WITHIN: &str = "FROM ci_cache_entries WHERE owner = ?1 AND repo = ?2 AND version = ?3 AND state = 1";
    let mut params = vec![l.owner.clone(), l.repo.clone(), l.version.clone()];
    let mut param = |v: String| {
        params.push(v);
        params.len()
    };
    // The greatest string that starts with the key, near enough: no key holds this code point.
    let keys: Vec<(usize, usize)> = l.keys.iter().map(|k| (param(k.clone()), param(format!("{k}\u{10FFFF}")))).collect();
    let mut arms = Vec::new();
    for scope in &l.scopes {
        let scope = param(scope.clone());
        for (key, end) in &keys {
            arms.push(format!("SELECT {} AS rank, id AS id {WITHIN} AND scope = ?{scope} AND key = ?{key}", arms.len()));
            // `id + 0`: Postgres would otherwise be free to walk every entry from the newest
            // until one matches.
            arms.push(format!("SELECT {} AS rank, MAX(id + 0) AS id {WITHIN} AND scope = ?{scope} AND key >= ?{key} AND key < ?{end}", arms.len()));
        }
    }
    let sql = format!(
        "SELECT e.id, e.key, e.token, e.object, e.size, e.last_used FROM (SELECT id FROM ({}) AS found WHERE id IS NOT NULL ORDER BY rank LIMIT 1) AS best JOIN ci_cache_entries AS e ON e.id = best.id",
        arms.join(" UNION ALL ")
    );
    (sql, params)
}

fn ms(d: Duration) -> i64 {
    d.as_millis() as i64
}
