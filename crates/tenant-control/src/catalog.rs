//! The catalog: one row for each database, on `code-sql` (a SQLite file on one node; the system
//! database, in the product's own schema, in a cluster).

use crate::{DAY_MS, Day, Error, Product, RECOVER_DAYS, Result, Used};
use code_sql::{Db, OptionalExtension, Row, now_ms, params};
use serde::Serialize;

/// A database, as every node knows it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Database {
    pub id: String,
    pub name: String,
    pub region: String,
    /// Where its data is (tenant-log's id). A restore puts the database on another one, so its own
    /// id never says.
    #[serde(skip)]
    pub tenant: String,
    pub parent_id: Option<String>,
    pub parent_at_ms: Option<i64>,
    pub history_days: i64,
    /// Changed only by its workspace project's admins (docs/members.md). A branch never is.
    pub protected: bool,
    /// Its data when it was last used.
    pub size_bytes: i64,
    pub created_ms: i64,
    pub last_used_ms: Option<i64>,
    pub deleted_ms: Option<i64>,
    /// When a deleted database is gone for good.
    pub purge_ms: Option<i64>,
}

/// Which databases a list wants.
#[derive(Clone, Debug, Default)]
pub struct Page {
    /// In the name, or a whole id.
    pub q: Option<String>,
    pub deleted: bool,
    pub parent: Option<String>,
    /// The cursor the page before ended with.
    pub after: Option<String>,
}

const COLS: &str = "id, name, region, tenant, parent_id, parent_at_ms, history_days, protected, size_bytes, created_ms, last_used_ms, deleted_ms, purge_ms";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS databases (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, region TEXT NOT NULL, tenant TEXT NOT NULL,
  parent_id TEXT, parent_at_ms INTEGER, history_days INTEGER NOT NULL, protected INTEGER NOT NULL,
  size_bytes INTEGER NOT NULL, created_ms INTEGER NOT NULL, last_used_ms INTEGER,
  deleted_ms INTEGER, purge_ms INTEGER
);
CREATE INDEX IF NOT EXISTS databases_created ON databases (created_ms, id);
CREATE INDEX IF NOT EXISTS databases_parent ON databases (parent_id, created_ms);
CREATE INDEX IF NOT EXISTS databases_purge ON databases (purge_ms);
CREATE TABLE IF NOT EXISTS usage_days (
  id TEXT NOT NULL, day INTEGER NOT NULL, queries INTEGER NOT NULL, rows_read INTEGER NOT NULL,
  rows_written INTEGER NOT NULL, commits INTEGER NOT NULL, wakes INTEGER NOT NULL, stored_bytes INTEGER NOT NULL,
  PRIMARY KEY (id, day)
);
CREATE TABLE IF NOT EXISTS jobs (name TEXT PRIMARY KEY, at_ms INTEGER NOT NULL);
";

fn database(r: &Row) -> code_sql::Result<Database> {
    Ok(Database {
        id: r.get(0)?,
        name: r.get(1)?,
        region: r.get(2)?,
        tenant: r.get(3)?,
        parent_id: r.get(4)?,
        parent_at_ms: r.get(5)?,
        history_days: r.get(6)?,
        protected: r.get(7)?,
        size_bytes: r.get(8)?,
        created_ms: r.get(9)?,
        last_used_ms: r.get(10)?,
        deleted_ms: r.get(11)?,
        purge_ms: r.get(12)?,
    })
}

/// `created_ms.id`: a list's place, which later databases don't move.
fn cursor(d: &Database) -> String {
    format!("{}.{}", d.created_ms, d.id)
}

fn parse_cursor(c: &str) -> Result<(i64, String)> {
    let parsed = c.split_once('.').and_then(|(ms, id)| Some((ms.parse().ok()?, id.to_string())));
    parsed.ok_or_else(|| Error::Invalid("after: not a cursor this list answered".into()))
}

#[derive(Clone)]
pub struct Catalog {
    db: Db,
    product: Product,
}

impl Catalog {
    /// The catalog on `db`, its tables made if they aren't there.
    pub fn open(db: Db, product: Product) -> Result<Self> {
        db.ensure_schema(SCHEMA)?;
        Ok(Self { db, product })
    }

    /// For the product's own tables (tokens, users).
    pub fn sql(&self) -> &Db {
        &self.db
    }

    pub fn product(&self) -> Product {
        self.product
    }

    pub fn insert(&self, d: &Database) -> Result<()> {
        self.db.execute(
            &format!("INSERT INTO databases ({COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"),
            params![d.id, d.name, d.region, d.tenant, d.parent_id, d.parent_at_ms, d.history_days, d.protected, d.size_bytes, d.created_ms, d.last_used_ms, d.deleted_ms, d.purge_ms],
        )?;
        Ok(())
    }

    /// The database `id`, deleted ones too.
    pub fn find(&self, id: &str) -> Result<Option<Database>> {
        Ok(self.db.query_row(&format!("SELECT {COLS} FROM databases WHERE id = ?1"), [id], database).optional()?)
    }

    /// The database `id`, to use or change.
    pub fn live(&self, id: &str) -> Result<Database> {
        let d = self.find(id)?.ok_or_else(|| no_such(id))?;
        match d.deleted_ms {
            None => Ok(d),
            Some(_) => Err(Error::conflict("deleted", format!("{} is deleted: undelete it first", d.name))),
        }
    }

    /// Whether `id` is protected; `None`: no such database. What the gate asks (docs/members.md).
    pub fn protected_of(&self, id: &str) -> Result<Option<bool>> {
        Ok(self.db.query_row("SELECT protected FROM databases WHERE id = ?1", [id], |r| r.get(0)).optional()?)
    }

    /// Up to `limit` databases, newest first, that `keep` says the caller may see, and the cursor
    /// of the next page if there may be one. A caller who sees few of very many gets short pages.
    pub fn list(&self, p: &Page, limit: usize, keep: impl Fn(&Database) -> bool) -> Result<(Vec<Database>, Option<String>)> {
        const BATCH: usize = 200;
        let mut out = Vec::new();
        let mut after = p.after.as_deref().map(parse_cursor).transpose()?;
        for _ in 0..10 {
            let rows = self.batch(p, after.as_ref(), BATCH)?;
            let more = rows.len() == BATCH;
            for d in rows {
                if out.len() == limit {
                    let next = out.last().map(cursor);
                    return Ok((out, next));
                }
                after = Some((d.created_ms, d.id.clone()));
                if keep(&d) {
                    out.push(d);
                }
            }
            if !more {
                return Ok((out, None));
            }
        }
        Ok((out, after.map(|(ms, id)| format!("{ms}.{id}"))))
    }

    /// [`Catalog::list`] of these databases only (a project's).
    pub fn list_of(&self, ids: &[String], p: &Page, limit: usize, keep: impl Fn(&Database) -> bool) -> Result<(Vec<Database>, Option<String>)> {
        let after = p.after.as_deref().map(parse_cursor).transpose()?;
        let q = p.q.as_deref().unwrap_or_default().to_lowercase();
        let mut found = Vec::new();
        for part in ids.chunks(200) {
            let marks: Vec<String> = (1..=part.len()).map(|i| format!("?{i}")).collect();
            found.extend(self.db.query(&format!("SELECT {COLS} FROM databases WHERE id IN ({})", marks.join(", ")), part, database)?);
        }
        found.retain(|d| d.deleted_ms.is_some() == p.deleted && (d.name.to_lowercase().contains(&q) || d.id == q) && after.as_ref().is_none_or(|a| (d.created_ms, &d.id) < (a.0, &a.1)) && keep(d));
        found.sort_by(|a, b| (b.created_ms, &b.id).cmp(&(a.created_ms, &a.id)));
        found.dedup_by(|a, b| a.id == b.id);
        let next = (found.len() > limit).then(|| cursor(&found[limit - 1]));
        found.truncate(limit);
        Ok((found, next))
    }

    fn batch(&self, p: &Page, after: Option<&(i64, String)>, n: usize) -> Result<Vec<Database>> {
        let mut sql = format!("SELECT {COLS} FROM databases WHERE deleted_ms IS {}NULL", if p.deleted { "NOT " } else { "" });
        let mut args: Vec<code_sql::Value> = Vec::new();
        let mut arg = |v: code_sql::Value| {
            args.push(v);
            format!("?{}", args.len())
        };
        if let Some(q) = p.q.as_deref().filter(|q| !q.is_empty()) {
            let like = format!("%{}%", q.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
            sql += &format!(" AND (LOWER(name) LIKE {} ESCAPE '\\' OR id = {})", arg(code_sql::Value::Text(like)), arg(code_sql::Value::Text(q.to_string())));
        }
        if let Some(parent) = &p.parent {
            sql += &format!(" AND parent_id = {}", arg(code_sql::Value::Text(parent.clone())));
        }
        if let Some((ms, id)) = after {
            let (a, b, c) = (arg(code_sql::Value::Int(*ms)), arg(code_sql::Value::Int(*ms)), arg(code_sql::Value::Text(id.clone())));
            sql += &format!(" AND (created_ms < {a} OR (created_ms = {b} AND id < {c}))");
        }
        sql += &format!(" ORDER BY created_ms DESC, id DESC LIMIT {n}");
        Ok(self.db.query(&sql, args.as_slice(), database)?)
    }

    pub fn branches(&self, id: &str) -> Result<i64> {
        Ok(self.db.query_row("SELECT COUNT(*) FROM databases WHERE parent_id = ?1 AND deleted_ms IS NULL", [id], |r| r.get(0))?)
    }

    /// Store `d`'s name, history and protection.
    pub fn update(&self, d: &Database) -> Result<()> {
        self.db.execute("UPDATE databases SET name = ?2, history_days = ?3, protected = ?4 WHERE id = ?1", params![d.id, d.name, d.history_days, d.protected])?;
        Ok(())
    }

    /// To the trash. A database deleted twice at once is deleted once.
    pub fn delete(&self, id: &str) -> Result<()> {
        let now = now_ms();
        self.db.execute("UPDATE databases SET deleted_ms = ?2, purge_ms = ?3 WHERE id = ?1 AND deleted_ms IS NULL", params![id, now, now + RECOVER_DAYS * DAY_MS])?;
        Ok(())
    }

    /// Out of the trash; false when it isn't there (or its days there are over).
    pub fn undelete(&self, id: &str) -> Result<bool> {
        Ok(self.db.execute("UPDATE databases SET deleted_ms = NULL, purge_ms = NULL WHERE id = ?1 AND purge_ms > ?2", params![id, now_ms()])? > 0)
    }

    /// Swap the data of `d` and `other` (a deleted database): what `d` held goes to the trash with
    /// `other`, for as long as a deletion does. False: `d` changed meanwhile (another restore was
    /// first, or it was deleted), or `other` is due to be purged, and nothing was done. An error:
    /// it may have been done.
    pub fn swap(&self, d: &Database, other: &Database) -> Result<bool> {
        let now = now_ms();
        Ok(self.db.write(|c| {
            let there = c.query_row("SELECT COUNT(*) FROM databases WHERE id = ?1 AND tenant = ?2 AND purge_ms > ?3", params![other.id, other.tenant, now], |r| r.get::<_, i64>(0))?;
            if there == 0 || c.execute("UPDATE databases SET tenant = ?3 WHERE id = ?1 AND tenant = ?2 AND deleted_ms IS NULL", params![d.id, d.tenant, other.tenant])? == 0 {
                return Ok(false);
            }
            c.execute(
                "UPDATE databases SET tenant = ?2, size_bytes = ?3, deleted_ms = ?4, purge_ms = ?5 WHERE id = ?1",
                params![other.id, d.tenant, d.size_bytes, now, now + RECOVER_DAYS * DAY_MS],
            )?;
            Ok::<_, code_sql::Error>(true)
        })?)
    }

    /// Deleted databases whose days in the trash are over.
    pub fn due(&self, limit: usize) -> Result<Vec<Database>> {
        Ok(self.db.query(&format!("SELECT {COLS} FROM databases WHERE purge_ms <= ?1 ORDER BY purge_ms LIMIT {limit}"), [now_ms()], database)?)
    }

    /// Forget a deleted database: its row and its usage. `also` deletes the product's own rows of
    /// it, in the same transaction.
    pub fn forget(&self, id: &str, also: impl Fn(&code_sql::Conn<'_>) -> code_sql::Result<()>) -> Result<()> {
        self.db.write(|c| {
            also(c)?;
            mark(c, "written")?;
            c.execute("DELETE FROM usage_days WHERE id = ?1", [id])?;
            c.execute("DELETE FROM databases WHERE id = ?1", [id])?;
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    /// Add what databases did to today. Rows of databases that were purged meanwhile are dropped.
    pub(crate) fn record(&self, used: &[(String, Used)]) -> Result<()> {
        let now = now_ms();
        let day = now.div_euclid(DAY_MS);
        self.db.write(|c| {
            mark(c, "written")?;
            for (id, u) in used {
                let known = c.execute(
                    "UPDATE databases SET last_used_ms = ?2, size_bytes = COALESCE(?3, size_bytes) WHERE id = ?1",
                    params![id, now, u.size_bytes],
                )?;
                if known == 0 {
                    continue;
                }
                // A day without a size of its own starts from the last one known.
                c.execute(
                    "INSERT INTO usage_days (id, day, queries, rows_read, rows_written, commits, wakes, stored_bytes)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?7, ?8, COALESCE(?6, (SELECT u.stored_bytes FROM usage_days u WHERE u.id = ?1 AND u.day < ?2 ORDER BY u.day DESC LIMIT 1), 0))
                     ON CONFLICT (id, day) DO UPDATE SET queries = usage_days.queries + excluded.queries,
                       rows_read = usage_days.rows_read + excluded.rows_read, rows_written = usage_days.rows_written + excluded.rows_written,
                       commits = usage_days.commits + excluded.commits, wakes = usage_days.wakes + excluded.wakes,
                       stored_bytes = COALESCE(?6, usage_days.stored_bytes)",
                    params![id, day, u.queries, u.rows_read, u.rows_written, u.stored_bytes, u.commits, u.wakes],
                )?;
            }
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    /// The days from `from` (days since 1970) on which `id` was used, and before them the last day
    /// it was, which says what it stored when the first began.
    pub(crate) fn days(&self, id: &str, from: i64) -> Result<Vec<Day>> {
        Ok(self.db.query(
            "SELECT day, queries, rows_read, rows_written, commits, wakes, stored_bytes FROM usage_days
             WHERE id = ?1 AND day >= COALESCE((SELECT MAX(b.day) FROM usage_days b WHERE b.id = ?1 AND b.day < ?2), ?2) ORDER BY day",
            params![id, from],
            |r| Ok(Day { day: r.get(0)?, queries: r.get(1)?, rows_read: r.get(2)?, rows_written: r.get(3)?, commits: r.get(4)?, wakes: r.get(5)?, stored_bytes: r.get(6)? }),
        )?)
    }

    /// Whether garbage may be left to collect: something was written or purged since the last
    /// collection, once a day at most; or the last one said that it's time.
    pub(crate) fn garbage_due(&self) -> Result<bool> {
        const EVERY_MS: i64 = DAY_MS;
        let at = |name: &str| Ok::<i64, code_sql::Error>(self.db.query_row("SELECT at_ms FROM jobs WHERE name = ?1", [name], |r| r.get(0)).optional()?.unwrap_or(0));
        let (written, collected, next) = (at("written")?, at("garbage")?, at("garbage_next")?);
        Ok(written > collected && collected + EVERY_MS < now_ms() || next > 0 && next < now_ms())
    }

    /// A collection that began at `began` ended, and has more to do at `next_ms`. `all`: it left nothing
    /// alone that it should have looked at.
    pub(crate) fn collected(&self, began: i64, next_ms: Option<i64>, all: bool) -> Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM jobs WHERE name = 'garbage_next'", params![])?;
            if all {
                c.execute("DELETE FROM jobs WHERE name = 'garbage_stopped'", params![])?;
            }
            mark_at(c, "garbage", began)?;
            next_ms.map_or(Ok(()), |at| mark_at(c, "garbage_next", at.max(began + DAY_MS / 4)))
        })?;
        Ok(())
    }

    /// It failed, or left something alone until somebody has looked (docs/databases/garbage.md).
    pub(crate) fn garbage_stopped(&self) -> Result<()> {
        self.db.execute("INSERT INTO jobs (name, at_ms) VALUES ('garbage_stopped', ?1) ON CONFLICT (name) DO NOTHING", params![now_ms()])?;
        Ok(())
    }

    /// Since when some garbage hasn't been collected (Unix ms): for whoever runs roll, until it's put
    /// right. A failure of storage counts from the first, so an alarm should wait for a day.
    pub fn garbage_stopped_ms(&self) -> Result<Option<i64>> {
        Ok(self.db.query_row("SELECT at_ms FROM jobs WHERE name = 'garbage_stopped'", params![], |r| r.get(0)).optional()?)
    }

}

/// `written`: a database was; `garbage`: it was collected.
fn mark(c: &code_sql::Conn<'_>, job: &str) -> code_sql::Result<()> {
    mark_at(c, job, now_ms())
}

fn mark_at(c: &code_sql::Conn<'_>, job: &str, at_ms: i64) -> code_sql::Result<()> {
    c.execute("INSERT INTO jobs (name, at_ms) VALUES (?1, ?2) ON CONFLICT (name) DO UPDATE SET at_ms = excluded.at_ms", params![job, at_ms])?;
    Ok(())
}

pub(crate) fn no_such(id: &str) -> Error {
    Error::NotFound(format!("no database {id}"))
}
