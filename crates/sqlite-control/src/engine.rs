//! The databases in use on this node: opened from object storage by their first request, their SQL
//! run by sqlite-worker, let go a few seconds after their last. Nothing is kept for one that isn't
//! open.

use crate::tokens::{self, Access, Tokens};
use parking_lot::Mutex;
use sqlite_server::{Caller, Databases, Refused, Server};
use sqlite_store::Store;
use sqlite_worker::{Db, PAGE, Pool, Who};
use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tenant_control::{Catalog, Database, Error, Fut, Result, Usage, Used};
use tenant_log::At;

/// How long a database stays open after its last request, unless told otherwise. Waking one takes a
/// few requests to object storage; keeping one takes a process.
pub const IDLE: Duration = Duration::from_secs(10);

/// One database's place: whoever holds its lock opens or closes it, and others wait.
type Slot = Arc<tokio::sync::Mutex<Option<Open>>>;

struct Open {
    /// Where its data is. A restore puts the database elsewhere.
    tenant: String,
    db: Arc<Db>,
}

pub struct Engine {
    me: Weak<Engine>,
    store: Arc<Store>,
    pool: Arc<Pool>,
    usage: Arc<Usage>,
    pub(crate) tokens: Tokens,
    open: Mutex<HashMap<String, Slot>>,
    idle: Duration,
    pub(crate) cfg: sqlite_server::Config,
}

impl Engine {
    pub fn start(store: Arc<Store>, worker: sqlite_worker::Config, usage: Arc<Usage>, catalog: Catalog, idle: Duration) -> Result<Arc<Self>> {
        let tokens = Tokens::open(catalog)?;
        Ok(Arc::new_cyclic(|me| Self { me: me.clone(), store, pool: Pool::new(worker), usage, tokens, open: Mutex::default(), idle, cfg: Default::default() }))
    }

    /// The data API of every database.
    pub(crate) fn router(self: &Arc<Self>) -> axum::Router {
        Server::new(Arc::new(Here(self.clone())), &self.pool, self.cfg.clone()).router()
    }

    /// How many databases are open here.
    pub fn open_now(&self) -> usize {
        self.open.lock().len()
    }

    fn slot(&self, id: &str) -> Slot {
        self.open.lock().entry(id.to_string()).or_default().clone()
    }

    /// Forget a place that is empty, unless somebody waits for it.
    fn tidy(&self, id: &str, slot: Slot) {
        let mut open = self.open.lock();
        // The map's and this one.
        if Arc::strong_count(&slot) == 2 && slot.try_lock().is_ok_and(|o| o.is_none()) {
            open.remove(id);
        }
    }

    /// Database `d`, opened if it isn't.
    pub(crate) async fn db(&self, d: &Database) -> Result<Arc<Db>> {
        let slot = self.slot(&d.id);
        let mut place = slot.lock().await;
        if let Some(o) = place.as_ref().filter(|o| o.tenant == d.tenant) {
            return Ok(o.db.clone());
        }
        // It was restored since.
        if let Some(old) = place.take() {
            self.let_go(&d.id, old, true).await;
        }
        let opened = match self.store.open(&d.tenant).await {
            Ok(store) => {
                let (usage, id) = (self.usage.clone(), d.id.clone());
                let meter = move |u: sqlite_worker::Used| usage.add(&id, Used { queries: u.queries as i64, rows_read: u.rows_read as i64, rows_written: u.rows_written as i64, ..Default::default() });
                Db::open_of(&self.pool, Who::new(&d.id, &d.id), store, meter).map_err(|e| Error::Busy(e.to_string()))
            }
            Err(e) => Err(stored(e)),
        };
        let db = match opened {
            Ok(db) => db,
            Err(e) => {
                drop(place);
                self.tidy(&d.id, slot);
                return Err(e);
            }
        };
        *place = Some(Open { tenant: d.tenant.clone(), db: db.clone() });
        if let Some(me) = self.me.upgrade() {
            tokio::spawn(me.watch(d.id.clone(), db.clone()));
        }
        Ok(db)
    }

    /// Close a database once nobody used it for a while, or when it can't go on here.
    async fn watch(self: Arc<Self>, id: String, db: Arc<Db>) {
        loop {
            // Unused for a while, and its layers merged: it goes on answering meanwhile.
            let unused = async {
                db.idle(self.idle).await;
                db.store().settled().await;
            };
            let lost = tokio::select! {
                () = unused => false,
                () = db.store().lost() => true,
            };
            let slot = self.slot(&id);
            let mut place = slot.lock().await;
            let ours = place.as_ref().is_some_and(|o| Arc::ptr_eq(&o.db, &db));
            if ours && !lost && !db.try_close() {
                // It is used again.
                continue;
            }
            if ours && let Some(o) = place.take() {
                self.let_go(&id, o, lost).await;
            }
            drop(place);
            return self.tidy(&id, slot);
        }
    }

    /// Everything acknowledged is stored already: closing makes the next open quick. `soon`: somebody
    /// waits for it (a restore, another node), so merges at work are given up.
    async fn let_go(&self, id: &str, o: Open, soon: bool) {
        o.db.close();
        let size_bytes = o.db.store().snapshot().ok().map(|s| s.pages() as i64 * PAGE as i64);
        let store = o.db.store();
        if let Err(e) = if soon { store.close_soon().await } else { store.close().await } {
            tracing::debug!(id, error = %e, "a database was closed without storing its last state: the next open replays its log");
            return;
        }
        let stored_bytes = self.store.log().stored_bytes(&o.tenant).await.ok().map(|(own, _)| own as i64);
        self.usage.add(id, Used { size_bytes, stored_bytes, ..Default::default() });
    }
}

fn stored(e: sqlite_store::Error) -> Error {
    use sqlite_store::Error as E;
    match e {
        E::OutOfHistory(why) => Error::OutOfHistory(why),
        E::Fenced | E::Closed | E::Busy => Error::Busy("the database is moving to another node; try again".into()),
        e => Error::Internal(e.into()),
    }
}

impl tenant_control::Engine for Engine {
    fn create<'a>(&'a self, tenant: &'a str, keep: Duration) -> Fut<'a, Result<()>> {
        Box::pin(async move { self.store.create(tenant, keep).await.map_err(stored) })
    }

    fn branch<'a>(&'a self, from: &'a str, to: &'a str, at: At, keep: Duration) -> Fut<'a, Result<()>> {
        Box::pin(async move { self.store.branch(from, to, at, keep).await.map_err(stored) })
    }

    fn close<'a>(&'a self, id: &'a str) -> Fut<'a, anyhow::Result<()>> {
        Box::pin(async move {
            if self.is_open(id) {
                let slot = self.slot(id);
                let mut place = slot.lock().await;
                if let Some(o) = place.take() {
                    self.let_go(id, o, true).await;
                }
                drop(place);
                self.tidy(id, slot);
            }
            Ok(())
        })
    }

    fn is_open(&self, id: &str) -> bool {
        self.open.lock().contains_key(id)
    }

    fn forget(&self, c: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<()> {
        tokens::forget(c, id)
    }
}

/// This node's databases as the data API asks for them.
struct Here(Arc<Engine>);

#[async_trait::async_trait]
impl Databases for Here {
    /// The host is `data`'s to check, on the way here.
    async fn find(&self, _: Option<&str>, token: Option<&str>) -> Result<Caller, Refused> {
        let found = self.0.tokens.check(token.ok_or_else(Refused::unauthorized)?).map_err(refused)?;
        let (d, access) = found.ok_or_else(Refused::unauthorized)?;
        Ok(Caller { database: Arc::new(One { engine: self.0.clone(), d }), read_only: access != Access::Full })
    }
}

/// A database as a request found it in the catalog.
struct One {
    engine: Arc<Engine>,
    d: Database,
}

#[async_trait::async_trait]
impl sqlite_server::Database for One {
    fn id(&self) -> &str {
        &self.d.id
    }

    async fn open(&self) -> Result<Arc<Db>, Refused> {
        self.engine.db(&self.d).await.map_err(refused)
    }
}

fn refused(e: Error) -> Refused {
    use axum::http::StatusCode;
    match e {
        Error::Busy(why) => Refused::new(StatusCode::SERVICE_UNAVAILABLE, "busy", why),
        e => {
            tracing::error!(error = %e, "a database's request failed");
            Refused::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", "something went wrong inside roll; try again")
        }
    }
}
