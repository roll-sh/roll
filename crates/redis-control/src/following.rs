//! Databases that follow a server outside (`REPLICAOF`, docs/redis/following.md) go on doing so when nobody
//! is connected: after a release, or after their node was gone, somebody has to load them. The catalog has
//! a list of them for that. It's a hint: whether a database follows, and whom, is in its own manifest, so
//! a wrong row costs one load.
//!
//! A load that takes its node down with it, or the copy after it, mustn't go around the fleet: each try is
//! counted before it begins, and waits longer than the one before. After [`TRIES`] that nobody heard the end
//! of only a client loads the database. While a copy waits for its turn the try doesn't count: it does again
//! before the copy begins.

use crate::control::{Control, now, spec_for};
use crate::store::Store;
use code_sql::params;
use redis_server::repl::psync;
use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

/// How often a node looks, and at the most while there is nobody on the list.
const EVERY: Duration = Duration::from_secs(30);
const EVERY_WHEN_EMPTY: Duration = Duration::from_secs(300);
const TRIES: i64 = 3;
/// A database that heard nothing of its primary for so long isn't woken for it.
const WITHOUT_S: i64 = 86_400;

/// A database on the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub id: String,
    /// When its primary was last heard, to about [`HEARD_S`] (Unix s); when it was told to follow, before.
    pub heard: i64,
    /// Loads that began, and didn't go well as far as anybody knows.
    pub tries: i64,
    /// How often it was loaded for it since it last went well: how long until the next.
    pub waits: i64,
    /// Not loaded for it before then (Unix s).
    pub next: i64,
}

/// `heard` is written this often at the most.
const HEARD_S: i64 = 600;

/// How long after the load number `waits` the next may begin: two minutes, then twice as long each time, up
/// to about an hour.
fn wait_s(waits: i64) -> i64 {
    60 << waits.clamp(1, 6)
}

impl Store {
    pub(crate) fn followers(&self) -> anyhow::Result<Vec<Row>> {
        Ok(self.sql().query("SELECT db_id, heard, tries, waits, next FROM redis_following ORDER BY db_id", (), |r| Ok(Row { id: r.get(0)?, heard: r.get(1)?, tries: r.get(2)?, waits: r.get(3)?, next: r.get(4)? }))?)
    }

    /// `id` follows somebody, and is loaded; `well`: that went well. (Never one that was deleted meanwhile.)
    fn follows(&self, id: &str, heard: i64, well: bool) -> anyhow::Result<()> {
        self.sql().write(|c| {
            c.execute(
                "INSERT INTO redis_following (db_id, heard, tries, waits, next) SELECT id, ?2, 0, 0, 0 FROM redis_databases WHERE id = ?1
                 ON CONFLICT (db_id) DO UPDATE SET heard = excluded.heard",
                params![id, heard],
            )?;
            if well {
                c.execute("UPDATE redis_following SET tries = 0, waits = 0 WHERE db_id = ?1", [id])?;
            }
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    fn follows_nobody(&self, id: &str) -> anyhow::Result<()> {
        self.sql().execute("DELETE FROM redis_following WHERE db_id = ?1", [id])?;
        Ok(())
    }

    /// Counts a try to load `row`'s database. False: another node was first.
    fn tries(&self, row: &Row, now: i64) -> anyhow::Result<bool> {
        Ok(self.sql().execute(
            "UPDATE redis_following SET tries = tries + 1, waits = waits + 1, next = ?2 WHERE db_id = ?1 AND tries = ?3 AND waits = ?4 AND next = ?5",
            params![row.id, now + wait_s(row.waits + 1), row.tries, row.waits, row.next],
        )? == 1)
    }

    /// The copy that a load is for begins, after it had to wait.
    fn begins(&self, id: &str) -> anyhow::Result<()> {
        self.sql().execute("UPDATE redis_following SET tries = tries + 1 WHERE db_id = ?1", [id])?;
        Ok(())
    }

    /// A try ended, with an error: nothing went down with it.
    fn tried(&self, id: &str) -> anyhow::Result<()> {
        self.sql().execute("UPDATE redis_following SET tries = tries - 1 WHERE db_id = ?1 AND tries > 0", [id])?;
        Ok(())
    }
}

/// A copy that had to wait is a try again once it begins.
pub(crate) fn count_copies(control: &Arc<Control>) {
    let weak = Arc::downgrade(control);
    control.copies.before_one_begins(move |id| {
        let control = weak.upgrade();
        Box::pin(async move {
            let Some(control) = control.filter(|c| c.in_line.lock().unwrap().remove(&id)) else { return };
            let counted = tokio::task::spawn_blocking(move || control.store.begins(&id)).await;
            if let Ok(Err(e)) = counted {
                tracing::warn!(error = %e, "a redis database's copy couldn't be counted before it began");
            }
        })
    });
}

/// Look every now and then, for as long as there's a control plane.
pub(crate) async fn keep(control: Weak<Control>) {
    let mut wait = EVERY;
    loop {
        tokio::time::sleep(wait).await;
        let Some(control) = control.upgrade() else { return };
        wait = match control.look_after_followers().await {
            Ok(false) => (wait * 2).min(EVERY_WHEN_EMPTY),
            Ok(true) => EVERY,
            Err(e) => {
                tracing::warn!(error = %e, "looking after redis databases that follow a server outside failed; trying again");
                EVERY
            }
        };
    }
}

impl Control {
    /// Brings the list up to date with the databases loaded here, and loads those on it that nobody has.
    /// False: there's nobody on it.
    pub async fn look_after_followers(self: &Arc<Self>) -> anyhow::Result<bool> {
        let rows = self.store.followers()?;
        let mut listed: HashMap<&str, &Row> = rows.iter().map(|r| (r.id.as_str(), r)).collect();
        let (mut any, now) = (false, now());
        for db in self.node.loaded() {
            let row = listed.remove(db.id.as_str());
            // (On its way out it follows nobody any more, and is on the list all the same.)
            if db.closed.load(std::sync::atomic::Ordering::SeqCst) {
                any |= row.is_some();
                continue;
            }
            if !psync::follows(&db) {
                if row.is_some() {
                    self.store.follows_nobody(&db.id)?;
                }
                continue;
            }
            any = true;
            let waits = psync::waits(&db);
            if waits && row.is_some_and(|r| r.tries > 0) && self.in_line.lock().unwrap().insert(db.id.clone()) {
                self.store.tried(&db.id)?;
            }
            let heard = match psync::heard_ms(&db) {
                // (In line it's not without its primary.)
                _ if waits => now,
                Some(ms) => ms as i64 / 1000,
                // (Never yet: the day counts from when it was first seen here.)
                None => row.map_or(now, |r| r.heard),
            };
            let well = psync::went_well(&db);
            if row.is_none_or(|r| heard >= r.heard + HEARD_S || well && r.waits > 0) {
                self.store.follows(&db.id, heard, well)?;
            }
        }
        self.in_line.lock().unwrap().retain(|id| self.node.get_loaded(id).is_some());
        for row in listed.into_values() {
            any = true;
            if row.next <= now && row.tries < TRIES && now < row.heard + WITHOUT_S && self.may_load(&row.id).await {
                self.load_follower(row, now).await?;
            }
        }
        Ok(any)
    }

    /// Whether nobody has the database, and this node is the one that takes it.
    async fn may_load(&self, id: &str) -> bool {
        let Some(cluster) = self.cluster() else { return true };
        let Some(key) = self.key_of(id) else { return false };
        matches!(cluster.route_async(&key).await, Ok(roll_cluster::Route::Local(_)))
    }

    /// One at a time, and none of them for a client: what else this node does goes on.
    async fn load_follower(&self, row: &Row, now: i64) -> anyhow::Result<()> {
        let Some(spec) = spec_for(&self.store, &row.id)? else { return self.store.follows_nobody(&row.id) };
        if !self.store.tries(row, now)? {
            return Ok(());
        }
        match self.node.open(&spec).await {
            Ok(_) => tracing::info!(db = row.id, "a redis database goes on following a server outside"),
            Err(e) => {
                tracing::warn!(db = row.id, error = %e, "a redis database that follows a server outside couldn't be loaded");
                self.store.tried(&row.id)?;
            }
        }
        Ok(())
    }
}
