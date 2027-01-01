//! Getting a database ready that was made of an earlier moment: a restored one, or a branch of then.
//!
//! Its data is there at once, as what was written before that moment: the last tables and the log since. The first open puts that in order,
//! and the longer the log the longer it takes, tens of seconds at most. So nobody's first connection is to be that open: the database is opened
//! once in the background as soon as it's made.
//!
//! **Until then the catalog says so** ([`Database::restoring_ms`], written with the swap or with the branch), whatever becomes of this node:
//! every open that goes through takes the mark away, and every ten seconds each node sees to those whose lease it has or can get. (A new
//! branch's lease mostly goes to another node than the one that made it.) One that fails
//! says since when ([`Database::restoring_failed_ms`]), and is tried again, less and less often.

use crate::{Catalog, Control, Database, Error, Result, lease_key};
use code_sql::{now_ms, params};
use roll_cluster::Route;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::Semaphore;

const LOOKS: Duration = Duration::from_secs(10);
/// So many at once on a node, of both products: what an open reads of the log takes memory that everybody's commits need too.
static PLACES: Semaphore = Semaphore::const_new(2);
/// One that takes longer counts as failed, and others have their turn. (Its open goes on.)
const LONGEST: Duration = Duration::from_secs(300);
/// The longest until one that failed is tried again. Whoever has waited longer than this is named in the log, once a minute at most.
const AGAIN_MS: i64 = 600_000;

impl Database {
    /// It has to be got ready, and isn't to wait any longer since it last failed: as long as it had been failing by then.
    fn is_due(&self, now: i64) -> bool {
        let Some(since) = self.restoring_ms else { return false };
        self.deleted_ms.is_none() && self.restoring_failed_ms.is_none_or(|failed| now - failed >= (failed - since).clamp(0, AGAIN_MS))
    }
}

impl Catalog {
    pub(crate) fn add_restoring(db: &code_sql::Db) -> Result<()> {
        db.add_column("databases", "restoring_ms", "BIGINT")?;
        db.add_column("databases", "restoring_failed_ms", "BIGINT")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS databases_restoring ON databases (restoring_ms) WHERE restoring_ms IS NOT NULL;")?;
        Ok(())
    }

    /// Database `id` was opened with the data it has in `tenant`: it's ready.
    pub fn restored(&self, id: &str, tenant: &str) -> Result<()> {
        self.sql().execute("UPDATE databases SET restoring_ms = NULL, restoring_failed_ms = NULL WHERE id = ?1 AND tenant = ?2 AND restoring_ms IS NOT NULL", params![id, tenant])?;
        Ok(())
    }

    fn not_restored(&self, d: &Database) -> Result<()> {
        self.sql().execute("UPDATE databases SET restoring_failed_ms = ?3 WHERE id = ?1 AND tenant = ?2 AND restoring_ms IS NOT NULL", params![d.id, d.tenant, now_ms()])?;
        Ok(())
    }

    /// How many aren't ready, and since when the one that has waited longest (Unix ms): for whoever runs roll.
    pub fn restoring_now(&self) -> Result<(i64, Option<i64>)> {
        let sql = "SELECT COUNT(*), MIN(restoring_ms) FROM databases WHERE restoring_ms IS NOT NULL AND deleted_ms IS NULL";
        Ok(self.sql().query_row(sql, (), |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    fn restoring(&self) -> Result<Vec<Database>> {
        self.some("restoring_ms IS NOT NULL AND deleted_ms IS NULL ORDER BY restoring_ms")
    }

    /// Whether `id` is being restored: for who waits for it.
    pub async fn is_restoring(&self, id: &str) -> bool {
        self.entry(id).await.is_ok_and(|e| e.database.restoring_ms.is_some())
    }
}

impl Control {
    /// Get `d` ready in the background, if it has to be.
    pub(crate) fn prepare_soon(&self, d: &Database) {
        if let (Some(_), Some(me)) = (d.restoring_ms, self.me.upgrade()) {
            let d = d.clone();
            tokio::spawn(async move { me.prepare(&d).await });
        }
    }

    /// Open `d` once, unless its lease is another node's: that one does it.
    async fn prepare(&self, d: &Database) {
        if !self.preparing.lock().insert(d.id.clone()) {
            return;
        }
        let _over = Over(self, &d.id);
        if let Some(c) = self.cluster()
            && !matches!(c.route_async(&lease_key(self.product(), &d.id)).await, Ok(Route::Local(_)))
        {
            return;
        }
        let Ok(_place) = PLACES.acquire().await else { return };
        // (A client may have opened it meanwhile, or somebody restored it again or deleted it.)
        if !self.catalog.find(&d.id).is_ok_and(|now| now.is_some_and(|now| now.tenant == d.tenant && now.is_due(now_ms()))) {
            return;
        }
        let began = std::time::Instant::now();
        let woken = tokio::time::timeout(LONGEST, self.engine().wake(d)).await;
        let done = match woken.unwrap_or_else(|_| Err(Error::Busy("it takes too long".into()))) {
            Ok(()) => {
                tracing::info!(id = d.id, ms = began.elapsed().as_millis() as u64, "a restored database is ready");
                self.catalog.restored(&d.id, &d.tenant)
            }
            // (It moved meanwhile, or is gone.)
            Err(Error::Elsewhere | Error::Moving | Error::NotFound(_) | Error::Conflict { .. }) => Ok(()),
            Err(e) => {
                tracing::warn!(id = d.id, error = %e, "getting a restored database ready failed; it's tried again");
                self.catalog.not_restored(d)
            }
        };
        if let Err(e) = done {
            tracing::warn!(id = d.id, error = %e, "whether a restored database is ready couldn't be written");
        }
    }

    /// See to those that are due: their node may have ended, or it failed there.
    pub async fn prepare_due(&self) -> Result<()> {
        let (now, all) = (now_ms(), self.catalog.restoring()?);
        // (One that keeps moving fails nowhere, and nothing else would say which it is.)
        let late: Vec<&str> = all.iter().filter(|d| d.restoring_ms.is_some_and(|since| now - since > AGAIN_MS)).map(|d| &*d.id).collect();
        if !late.is_empty() && now - self.named_ms.load(Relaxed) >= 60_000 {
            self.named_ms.store(now, Relaxed);
            tracing::warn!(product = self.product().name, count = late.len(), ids = ?&late[..late.len().min(10)], "restored databases still aren't ready");
        }
        for d in all.into_iter().filter(|d| d.is_due(now)) {
            self.prepare(&d).await;
        }
        Ok(())
    }
}

/// It isn't being got ready here any more when this is dropped.
struct Over<'a>(&'a Control, &'a str);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.preparing.lock().remove(self.1);
    }
}

pub(crate) fn spawn(controls: Vec<Weak<Control>>) {
    for c in controls {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(LOOKS).await;
                let Some(c): Option<Arc<Control>> = c.upgrade() else { return };
                if let Err(e) = c.prepare_due().await {
                    tracing::warn!(product = c.product().name, error = %e, "looking for restored databases that aren't ready failed; trying again in a moment");
                }
            }
        });
    }
}
