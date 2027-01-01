//! The catalog: one row for each database, on `code-sql` (a SQLite file on one node; the system
//! database, in the product's own schema, in a cluster).

use crate::batch::{self, PART, each, json, lock, table};
use crate::together::Together;
use crate::{Closed, DAY_MS, Day, Error, Product, RECOVER_DAYS, Result, Used};
use code_sql::{Db, OptionalExtension, Row, now_ms, params};
use serde::Serialize;
use std::collections::HashMap;
use tenant_log::Kept;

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
    /// How far back it goes if that's less than `history_days`: its account's databases store as much with their history as
    /// they may.
    pub history_ms: Option<i64>,
    /// It was made of an earlier moment, by a restore or as a branch of then, and isn't ready yet: since when (`restoring.rs`).
    pub restoring_ms: Option<i64>,
    /// Getting it ready failed, and when that was the last time. It's tried again.
    pub restoring_failed_ms: Option<i64>,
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

const COLS: &str = "id, name, region, tenant, parent_id, parent_at_ms, history_days, protected, size_bytes, created_ms, last_used_ms, deleted_ms, purge_ms, history_ms, restoring_ms, restoring_failed_ms";

/// `kept`: what a tenant's branches need of what it doesn't need itself any more, and on whose bill it is
/// (docs/databases/README.md, "Who pays for what is stored"). Both are tenants, which a restore moves from one
/// database to another. `stops`: [`Catalog::stops`]. `notices`: when an account was last mailed, whether that is sure
/// (`confirmed`), and how often it was tried.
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
CREATE INDEX IF NOT EXISTS databases_tenant ON databases (tenant);
CREATE TABLE IF NOT EXISTS usage_days (
  id TEXT NOT NULL, day INTEGER NOT NULL, queries INTEGER NOT NULL, rows_read INTEGER NOT NULL,
  rows_written INTEGER NOT NULL, commits INTEGER NOT NULL, wakes INTEGER NOT NULL, stored_bytes INTEGER NOT NULL,
  PRIMARY KEY (id, day)
);
CREATE TABLE IF NOT EXISTS kept (made_by TEXT NOT NULL, payer TEXT NOT NULL, bytes INTEGER NOT NULL, PRIMARY KEY (made_by, payer));
CREATE INDEX IF NOT EXISTS kept_payer ON kept (payer);
CREATE TABLE IF NOT EXISTS jobs (name TEXT PRIMARY KEY, at_ms INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS stops (account TEXT NOT NULL, bytes INTEGER NOT NULL, until_ms INTEGER, PRIMARY KEY (account, bytes));
CREATE TABLE IF NOT EXISTS notices (account TEXT PRIMARY KEY, sent_ms INTEGER NOT NULL);
";

/// In `jobs`: how far a process has [counted](Catalog::record).
const COUNTED: &str = "counted/";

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
        history_ms: r.get(13)?,
        restoring_ms: r.get(14)?,
        restoring_failed_ms: r.get(15)?,
    })
}

fn alive(d: Database) -> Result<Database> {
    match d.deleted_ms {
        None => Ok(d),
        Some(_) => Err(Error::conflict("deleted", format!("{} is deleted: undelete it first", d.name))),
    }
}

/// One statement for each [`PART`] of these. `None`: it isn't there. What goes wrong is said to all.
fn entries(db: &Db, ids: &[String]) -> HashMap<String, Result<Option<Entry>, Unread>> {
    let sql = format!("SELECT {COLS}, account FROM databases WHERE id IN ({})", each(db.backend(), 1));
    let read = || {
        let mut all: HashMap<_, _> = ids.iter().map(|id| (id.clone(), Ok(None))).collect();
        for part in ids.chunks(PART) {
            let rows = db.query(&sql, [json(part)], |r| Ok(Entry { database: database(r)?, account: r.get(16)? }))?;
            all.extend(rows.into_iter().map(|e| (e.database.id.clone(), Ok(Some(e)))));
        }
        Ok::<_, Error>(all)
    };
    read().unwrap_or_else(|e| {
        let why = match e {
            Error::Busy(why) => Unread::Busy(why),
            e => Unread::Internal(format!("reading databases of the catalog: {e:#}")),
        };
        ids.iter().map(|id| (id.clone(), Err(why.clone()))).collect()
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

/// What a collection of garbage found out about databases of both products, by tenant.
#[derive(Debug, Default)]
pub struct Found {
    /// What is kept for branches, and who pays for it ([`Catalog::keep`]).
    pub kept: Vec<Kept>,
    /// Those that sleep and whose history got shorter by it, with what they store of their own now. Each is said twice, by
    /// two collections.
    pub shorter: Vec<(String, u64)>,
    pub began_ms: i64,
}

#[derive(Clone)]
pub struct Catalog {
    db: Db,
    product: Product,
    entries: Together<Result<Option<Entry>, Unread>>,
}

/// A database, and the account that its bill last went to.
#[derive(Clone, Debug)]
pub struct Entry {
    pub database: Database,
    pub account: Option<String>,
}

/// Why entries couldn't be read: everybody's who asked for one.
#[derive(Clone)]
enum Unread {
    Busy(String),
    Internal(String),
}

impl Catalog {
    /// The catalog on `db`, its tables made if they aren't there.
    pub fn open(db: Db, product: Product) -> Result<Self> {
        db.ensure_schema(SCHEMA)?;
        db.add_column("usage_days", "kept_bytes", "BIGINT NOT NULL DEFAULT 0")?;
        db.add_column("usage_days", "growing_bytes", "BIGINT NOT NULL DEFAULT 0")?;
        db.add_column("usage_days", "account", "TEXT")?;
        db.add_column("usage_days", "work_us", "BIGINT NOT NULL DEFAULT 0")?;
        Self::add_accounts(&db)?;
        Self::add_history(&db)?;
        Self::add_notices(&db)?;
        Self::add_restoring(&db)?;
        let entries = Together::new(PART, {
            let db = db.clone();
            move |ids| entries(&db, &ids)
        });
        Ok(Self { db, product, entries })
    }

    /// For the product's own tables (tokens, users).
    pub fn sql(&self) -> &Db {
        &self.db
    }

    pub fn product(&self) -> Product {
        self.product
    }

    /// The database `id`, deleted ones too.
    pub fn find(&self, id: &str) -> Result<Option<Database>> {
        Ok(self.db.query_row(&format!("SELECT {COLS} FROM databases WHERE id = ?1"), [id], database).optional()?)
    }

    /// The database `id`, to use or change.
    pub fn live(&self, id: &str) -> Result<Database> {
        alive(self.find(id)?.ok_or_else(|| no_such(id))?)
    }

    /// The same for one that is to be opened, or is open: all who ask at the same time are in one question. What it says is of a moment
    /// after this was asked, never before.
    pub async fn entry(&self, id: &str) -> Result<Entry> {
        let Entry { database, account } = match self.entries.ask(id).await {
            Some(Ok(Some(e))) => e,
            Some(Ok(None)) => return Err(no_such(id)),
            Some(Err(Unread::Busy(why))) => return Err(Error::Busy(why)),
            Some(Err(Unread::Internal(why))) => return Err(Error::Internal(anyhow::anyhow!(why))),
            None => return Err(Error::Internal(anyhow::anyhow!("reading databases of the catalog ended without an answer"))),
        };
        Ok(Entry { database: alive(database)?, account })
    }

    /// How often [`Catalog::entry`] has asked so far: for tests.
    #[doc(hidden)]
    pub fn entries_asked(&self) -> u64 {
        self.entries.asked()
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
        Ok(self.db.write(|c| undelete(c, id))?)
    }

    /// Swap the data of `d` and `other` (a deleted database): what `d` held goes to the trash with
    /// `other`, for as long as a deletion does. False: `d` changed meanwhile (another restore was
    /// first, or it was deleted), or `other` is due to be purged, and nothing was done. An error:
    /// it may have been done.
    pub fn swap(&self, d: &Database, other: &Database) -> Result<bool> {
        let now = now_ms();
        Ok(self.db.write(|c| {
            let there = c.query_row("SELECT COUNT(*) FROM databases WHERE id = ?1 AND tenant = ?2 AND purge_ms > ?3", params![other.id, other.tenant, now], |r| r.get::<_, i64>(0))?;
            if there == 0 || c.execute("UPDATE databases SET tenant = ?3, history_ms = NULL, restoring_ms = ?4, restoring_failed_ms = NULL WHERE id = ?1 AND tenant = ?2 AND deleted_ms IS NULL", params![d.id, d.tenant, other.tenant, other.restoring_ms])? == 0 {
                return Ok(false);
            }
            c.execute(
                "UPDATE databases SET tenant = ?2, size_bytes = ?3, deleted_ms = ?4, purge_ms = ?5, history_ms = ?6, restoring_ms = ?7 WHERE id = ?1",
                params![other.id, d.tenant, d.size_bytes, now, now + RECOVER_DAYS * DAY_MS, d.history_ms, d.restoring_ms],
            )?;
            move_bill(c, &d.id, &other.id)?;
            Ok::<_, code_sql::Error>(true)
        })?)
    }

    /// Those of which `these` holds.
    pub(crate) fn some(&self, these: &str) -> Result<Vec<Database>> {
        Ok(self.db.query(&format!("SELECT {COLS} FROM databases WHERE {these}"), (), database)?)
    }

    /// Deleted databases whose days in the trash are over.
    pub fn due(&self, limit: usize) -> Result<Vec<Database>> {
        Ok(self.db.query(&format!("SELECT {COLS} FROM databases WHERE purge_ms <= ?1 ORDER BY purge_ms LIMIT {limit}"), [now_ms()], database)?)
    }

    /// `d` is purged now, if it's deleted still, holds what it held, and its time in the trash ends at `due_ms` at the latest. Nobody
    /// can undelete it from here on, and it's due until it's forgotten.
    pub fn condemn(&self, d: &Database, due_ms: i64) -> Result<bool> {
        let sql = "UPDATE databases SET purge_ms = 0 WHERE id = ?1 AND tenant = ?2 AND deleted_ms IS NOT NULL AND purge_ms <= ?3";
        Ok(self.db.execute(sql, params![d.id, d.tenant, due_ms])? > 0)
    }

    /// Forget a deleted database. Its days stay, for the bills they are on ([`Control::bill`](crate::Control::bill)). `also`
    /// deletes the product's own rows of it, in the same transaction.
    pub fn forget(&self, id: &str, also: impl Fn(&code_sql::Conn<'_>) -> code_sql::Result<()>) -> Result<()> {
        self.db.write(|c| {
            also(c)?;
            mark(c, "written")?;
            // (Who pays for it from now on says the next collection.)
            c.execute("DELETE FROM kept WHERE payer = (SELECT tenant FROM databases WHERE id = ?1)", [id])?;
            if has_days(c, id)? {
                stores(c, id, Some(0))?;
            }
            c.execute("DELETE FROM databases WHERE id = ?1", [id])?;
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    /// Something was written: there may be garbage to collect.
    pub(crate) fn wrote(&self) -> code_sql::Result<()> {
        self.db.write(|c| mark(c, "written"))
    }

    /// Add what these databases did to today, all of it or nothing: [`PART`] of them at most, in the order of their ids. Those
    /// that were purged meanwhile are left out. `by` is the process that counted it, and `nth` larger than with its last: done
    /// again with the same one, as after an error that doesn't tell whether it was done, it counts once. Four statements.
    pub(crate) fn record(&self, by: &str, nth: i64, used: &[(String, Used)]) -> code_sql::Result<()> {
        debug_assert!(used.len() <= PART && used.is_sorted_by(|a, b| a.0 < b.0));
        let ids: Vec<&str> = used.iter().map(|u| u.0.as_str()).collect();
        let closed: HashMap<&str, &Closed> = used.iter().flat_map(|u| &u.1.closed).map(|c| (c.tenant.as_str(), c)).collect();
        let tenants: Vec<&str> = closed.keys().copied().collect();
        let (now, none) = (now_ms(), Used::default());
        batch::write(&self.db, |c| {
            let news = "INSERT INTO jobs (name, at_ms) VALUES (?1, ?2) ON CONFLICT (name) DO UPDATE SET at_ms = excluded.at_ms WHERE jobs.at_ms < excluded.at_ms";
            if c.execute(news, params![format!("{COUNTED}{by}"), nth])? == 0 {
                return Ok(());
            }
            let mut there = lock(c, &ids, &tenants)?;
            // (A restore that ended while this waited gave it to a database that wasn't asked for. Or none has it any more.)
            if tenants.iter().any(|t| !there.iter().any(|d| d.1 == *t)) {
                there = lock(c, &ids, &tenants)?;
            }
            let size = |tenant: &String| closed.get(tenant.as_str());
            let did = |id: &String| used.binary_search_by(|u| u.0.cmp(id)).ok().map(|i| &used[i].1);
            // (One in the trash that only got the size of its data wasn't used.)
            let rows: Vec<_> = there.iter().map(|(id, t)| (id, size(t).and_then(|c| c.size_bytes), did(id).map(|_| now))).collect();
            let n = table(c.backend(), &["size", "used_ms"]);
            c.execute(
                &format!("{n} UPDATE databases SET last_used_ms = COALESCE(n.used_ms, databases.last_used_ms), size_bytes = COALESCE(n.size, databases.size_bytes) FROM n WHERE databases.id = n.id"),
                [json(&rows)],
            )?;
            add(c, there.iter().map(|(id, t)| (id.as_str(), did(id).unwrap_or(&none), size(t).and_then(|c| c.stored_bytes))))
        })
    }

    /// Forget how far processes counted that ended long ago.
    pub(crate) fn forget_counters(&self, before_ms: i64) -> Result<()> {
        self.db.execute("DELETE FROM jobs WHERE at_ms < ?1 AND substr(name, 1, 8) = ?2", params![before_ms, COUNTED])?;
        Ok(())
    }

    /// What a collection of garbage found, of either product: this one's part of it.
    pub fn found(&self, f: &Found) -> Result<()> {
        self.keep(&f.kept)?;
        self.slept(&f.shorter, f.began_ms)
    }

    /// Databases that slept while a collection of garbage that began at `began_ms` made their history shorter, by tenant, and
    /// what they store of their own now: until then their bill had what they last closed with. (One that was used since says
    /// something newer when it closes.)
    fn slept(&self, shorter: &[(String, u64)], began_ms: i64) -> Result<()> {
        let mine = format!("{}/", self.product.name);
        let shorter: Vec<_> = shorter.iter().filter(|s| s.0.starts_with(&mine)).collect();
        for part in shorter.chunks(500) {
            self.db.write(|c| {
                for (tenant, own) in part {
                    let sql = "SELECT id FROM databases WHERE tenant = ?1 AND COALESCE(last_used_ms, 0) < ?2";
                    for id in c.query(sql, params![tenant, began_ms], |r| r.get::<_, String>(0))? {
                        if has_days(c, &id)? {
                            stores(c, &id, Some(crate::count(*own)))?;
                        }
                    }
                }
                Ok::<_, code_sql::Error>(())
            })?;
        }
        Ok(())
    }

    /// What a collection of garbage found: of each tenant named here, the bytes that others need and it doesn't,
    /// and who pays for them. Tenants of another product are that one's to take.
    pub fn keep(&self, found: &[Kept]) -> Result<()> {
        let mine = format!("{}/", self.product.name);
        let found: Vec<_> = found.iter().filter(|k| k.of.starts_with(&mine)).collect();
        if found.is_empty() {
            return Ok(());
        }
        self.db.write(|c| {
            for Kept { of, by } in &found {
                let mut payers = c.query("SELECT payer FROM kept WHERE made_by = ?1", [of], |r| r.get::<_, String>(0))?;
                c.execute("DELETE FROM kept WHERE made_by = ?1", [of])?;
                for (payer, bytes) in by {
                    c.execute("INSERT INTO kept (made_by, payer, bytes) VALUES (?1, ?2, ?3)", params![of, payer, *bytes as i64])?;
                    payers.push(payer.clone());
                }
                for payer in payers {
                    for id in c.query("SELECT id FROM databases WHERE tenant = ?1", [&payer], |r| r.get::<_, String>(0))? {
                        stores(c, &id, None)?;
                    }
                }
            }
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    /// The days from `from` (days since 1970) on which `id` was used, and before them the last day
    /// it was, which says what it stored when the first began.
    pub(crate) fn days(&self, id: &str, from: i64) -> Result<Vec<Day>> {
        Ok(self.db.query(
            "SELECT day, queries, rows_read, rows_written, commits, wakes, work_us, stored_bytes + growing_bytes + kept_bytes FROM usage_days
             WHERE id = ?1 AND day >= COALESCE((SELECT MAX(b.day) FROM usage_days b WHERE b.id = ?1 AND b.day < ?2), ?2) ORDER BY day",
            params![id, from],
            |r| Ok(Day { day: r.get(0)?, queries: r.get(1)?, rows_read: r.get(2)?, rows_written: r.get(3)?, commits: r.get(4)?, wakes: r.get(5)?, work_us: r.get(6)?, stored_bytes: r.get(7)? }),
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

    /// There is garbage worth collecting before the day is over.
    pub(crate) fn collect_soon(&self) -> Result<()> {
        self.db.write(|c| mark_at(c, "garbage_next", 1))?;
        Ok(())
    }

    pub(crate) fn account_of(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT account FROM databases WHERE id = ?1", [id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
    }

    /// `account`'s databases that may be open.
    pub(crate) fn used_lately(&self, account: &str) -> Result<Vec<String>> {
        Ok(self.db.query("SELECT id FROM databases WHERE account = ?1 AND last_used_ms > ?2", params![account, now_ms() - DAY_MS], |r| r.get(0))?)
    }

    /// `id` stores `own` bytes.
    pub(crate) fn weighed(&self, id: &str, own: i64) -> Result<()> {
        self.db.write(|c| if has_days(c, id)? { stores(c, id, Some(own)) } else { Ok(()) })?;
        Ok(())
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

/// What `id` stored is `was`'s from now on: `id` was restored, and has nothing of its own yet. (Until the old data closes, and
/// [says so itself](crate::Closed).)
fn move_bill(c: &code_sql::Conn<'_>, id: &str, was: &str) -> code_sql::Result<()> {
    let stored = c.query_row("SELECT stored_bytes + growing_bytes FROM usage_days WHERE id = ?1 ORDER BY day DESC LIMIT 1", [id], |r| r.get::<_, i64>(0)).optional()?;
    if let Some(stored) = stored.filter(|b| *b > 0) {
        stores(c, was, Some(stored))?;
    }
    stores(c, id, Some(0))
}

pub(crate) fn insert(c: &code_sql::Conn<'_>, d: &Database) -> code_sql::Result<()> {
    c.execute(
        &format!("INSERT INTO databases ({COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)"),
        params![d.id, d.name, d.region, d.tenant, d.parent_id, d.parent_at_ms, d.history_days, d.protected, d.size_bytes, d.created_ms, d.last_used_ms, d.deleted_ms, d.purge_ms, d.history_ms, d.restoring_ms, d.restoring_failed_ms],
    )
    .map(drop)
}

/// False: it isn't there, or its time in the trash is over.
pub(crate) fn undelete(c: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<bool> {
    Ok(c.execute("UPDATE databases SET deleted_ms = NULL, purge_ms = NULL WHERE id = ?1 AND purge_ms > ?2", params![id, now_ms()])? > 0)
}

/// From today on database `id` stores `own` bytes of its own (`None`: what it did, and what it has
/// [grown by](Catalog::grow) since), and pays for what is [kept](Catalog::keep) for its tenant. Whoever pays for it
/// has the whole day on their bill.
pub(crate) fn stores(c: &code_sql::Conn<'_>, id: &str, own: Option<i64>) -> code_sql::Result<()> {
    lock(c, &[id], &[])?;
    add(c, [(id, &Used::default(), own)])
}

/// Add these to today, by id: what they did, and what they store as [`stores`] says. They are [`lock`]ed.
fn add<'a>(c: &code_sql::Conn<'_>, used: impl IntoIterator<Item = (&'a str, &'a Used, Option<i64>)>) -> code_sql::Result<()> {
    let day = now_ms().div_euclid(DAY_MS);
    let row = |(id, u, own): (&'a str, &'a Used, Option<i64>)| (id, day, u.queries, u.rows_read, u.rows_written, u.commits, u.wakes, u.work_us, own);
    let rows: Vec<_> = used.into_iter().map(row).collect();
    let n = table(c.backend(), &["day", "queries", "rows_read", "rows_written", "commits", "wakes", "work_us", "stored"]);
    // (`u` is its last day, today's too.)
    c.execute(
        &format!(
            "{n} INSERT INTO usage_days (id, day, queries, rows_read, rows_written, commits, wakes, work_us, stored_bytes, growing_bytes, kept_bytes, account)
             SELECT d.id, n.day, n.queries, n.rows_read, n.rows_written, n.commits, n.wakes, n.work_us, COALESCE(n.stored, u.stored_bytes, 0),
               CASE WHEN n.stored IS NULL THEN COALESCE(u.growing_bytes, 0) ELSE 0 END,
               COALESCE((SELECT CAST(SUM(k.bytes) AS BIGINT) FROM kept k WHERE k.payer = d.tenant), 0), d.account
             FROM n JOIN databases d ON d.id = n.id
               LEFT JOIN usage_days u ON u.id = d.id AND u.day = (SELECT MAX(l.day) FROM usage_days l WHERE l.id = d.id AND l.day <= n.day)
             WHERE TRUE
             ON CONFLICT (id, day) DO UPDATE SET queries = usage_days.queries + excluded.queries, rows_read = usage_days.rows_read + excluded.rows_read,
               rows_written = usage_days.rows_written + excluded.rows_written, commits = usage_days.commits + excluded.commits,
               wakes = usage_days.wakes + excluded.wakes, work_us = usage_days.work_us + excluded.work_us,
               stored_bytes = excluded.stored_bytes, growing_bytes = excluded.growing_bytes, kept_bytes = excluded.kept_bytes, account = excluded.account"
        ),
        [json(&rows)],
    )?;
    Ok(())
}

/// Whether database `id` ever did anything: only then it is on a bill.
pub(crate) fn has_days(c: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<bool> {
    Ok(c.query_row("SELECT 1 FROM usage_days WHERE id = ?1 LIMIT 1", [id], |r| r.get::<_, i64>(0)).optional()?.is_some())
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
