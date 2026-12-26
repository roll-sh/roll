//! The databases in use on this node: opened from object storage by their first request, their SQL
//! run by sqlite-worker, let go a few seconds after their last. Nothing is kept for one that isn't
//! open.

use crate::Address;
use crate::tokens::{self, Access, Tokens};
use futures::FutureExt;
use parking_lot::Mutex;
use sqlite_server::{Caller, Databases, Refused, Server};
use sqlite_store::Store;
use sqlite_worker::{Awake, Db, PAGE, Pool, Who};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;
use tenant_control::{Catalog, Control, Database, Error, Fut, Payer, Result, Usage, Used, count};
use tenant_log::At;
use tokio::sync::Notify;

/// How long a database stays open after its last request, unless told otherwise. Waking one takes a
/// few requests to object storage; keeping one takes little memory once its process ended.
pub const IDLE: Duration = Duration::from_secs(10);
/// How long its process stays after its last request, at most: it holds SQLite's memory, and another
/// is forked in milliseconds.
const PROCESS_IDLE: Duration = Duration::from_secs(3);
/// How long a request waits for its database to open.
const OPENING: Duration = Duration::from_secs(30);

/// One database's place: whoever holds its lock opens or closes it, and others wait.
type Slot = Arc<tokio::sync::Mutex<Option<Open>>>;

struct Open {
    /// Where its data is. A restore puts the database elsewhere.
    tenant: String,
    /// Changed for another over the same store when its process ends.
    db: Arc<Db>,
    /// Told of each request.
    asked: Arc<Notify>,
    /// As found when it was opened.
    payer: Arc<Payer>,
}

impl Open {
    /// The database for a request. Until that connected, neither its process nor its store goes.
    fn ask(&self) -> Result<Awake> {
        self.asked.notify_one();
        awake(&self.db)
    }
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
    /// Knows who pays for a database.
    control: OnceLock<Weak<Control>>,
}

impl Engine {
    pub fn start(store: Arc<Store>, worker: sqlite_worker::Config, usage: Arc<Usage>, catalog: Catalog, idle: Duration) -> Result<Arc<Self>> {
        let tokens = Tokens::open(catalog)?;
        let pool = Pool::new(worker);
        let mut cfg = sqlite_server::Config::default();
        // (What a node of this size has room for.)
        cfg.answer_bytes = cfg.answer_bytes.min(pool.limits().answer_bytes as usize);
        Ok(Arc::new_cyclic(|me| Self { me: me.clone(), store, pool, usage, tokens, open: Mutex::default(), idle, cfg, control: OnceLock::new() }))
    }

    pub(crate) fn counts_for(&self, control: &Arc<Control>) {
        let _ = self.control.set(Arc::downgrade(control));
    }

    /// Who pays for database `id`. Looked up when it's opened, and by the requests that come before it is.
    fn payer(&self, id: &str) -> Arc<Payer> {
        let open = self.open.lock().get(id).cloned();
        if let Some(p) = open.and_then(|slot| Some(slot.try_lock().ok()?.as_ref()?.payer.clone())) {
            return p;
        }
        match self.control.get().and_then(Weak::upgrade) {
            Some(c) => Arc::new(c.payer(id)),
            None => Arc::new(Payer { account: id.to_string(), percent: 100 }),
        }
    }

    /// The data API of every database.
    pub(crate) fn router(self: &Arc<Self>, address: &Address) -> axum::Router {
        Server::new(Arc::new(Here(self.clone(), address.clone())), &self.pool, self.cfg.clone()).router()
    }

    /// SQLite's processes here, and the one they are forked from.
    pub fn processes(&self) -> usize {
        self.pool.running()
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
            // As many as were ever open at once would keep their room.
            if open.is_empty() {
                *open = HashMap::new();
            }
        }
        // Before the map is let go: the next to tidy counts whoever still has the place.
        drop(slot);
    }

    /// Database `id` if it is open and nobody is opening or closing it. (Whatever puts its data elsewhere
    /// or deletes it closes it before it's done.)
    fn ready(&self, id: &str) -> Option<Awake> {
        let slot = self.open.lock().get(id)?.clone();
        let place = slot.try_lock().ok()?;
        place.as_ref()?.ask().ok()
    }

    /// Database `id`, opened if it isn't. A request that leaves meanwhile, or waited long enough,
    /// leaves the opening to go on.
    ///
    /// It takes an id, not a row of the catalog: whatever a request read there before it waited (for its
    /// body, for a place) may be over. Where the data is, and whether there is any, is read once the
    /// database's place is held.
    pub(crate) async fn db(&self, id: &str) -> Result<Awake> {
        if let Some(db) = self.ready(id) {
            return Ok(db);
        }
        let Some(me) = self.me.upgrade() else { return Err(Error::Busy("this node is stopping; try again".into())) };
        let id = id.to_string();
        match tokio::time::timeout(OPENING, tokio::spawn(async move { me.opened(&id).await })).await {
            Ok(Ok(opened)) => opened,
            Ok(Err(e)) => Err(Error::Internal(e.into())),
            Err(_) => Err(Error::Busy("opening the database takes longer than usual; try again".into())),
        }
    }

    async fn opened(&self, id: &str) -> Result<Awake> {
        let slot = self.slot(id);
        let mut place = slot.lock().await;
        if let Some(o) = place.as_ref() {
            return o.ask();
        }
        let opening = async {
            let d = self.tokens.catalog().live(id)?;
            let payer = self.payer(id);
            let store = self.store.open(&d.tenant).await.map_err(stored)?;
            let db = self.over(id, &payer, store)?;
            Ok(Open { tenant: d.tenant, db, asked: Arc::default(), payer })
        };
        let opened: Result<Open> = opening.await;
        let o = match opened {
            Ok(o) => o,
            Err(e) => {
                drop(place);
                self.tidy(id, slot);
                return Err(e);
            }
        };
        let (db, asked) = (o.db.clone(), o.ask());
        *place = Some(o);
        self.usage.add(id, Used { wakes: 1, ..Default::default() });
        if let Some(me) = self.me.upgrade() {
            tokio::spawn(me.watch(id.to_string(), db));
        }
        asked
    }

    /// SQL for database `id` over its open `store`. Its process starts with the first request.
    fn over(&self, id: &str, payer: &Payer, store: sqlite_store::Db) -> Result<Arc<Db>> {
        let who = Who::new(&payer.account, id).with_percent(payer.percent);
        let (usage, id) = (self.usage.clone(), id.to_string());
        let meter = move |u: sqlite_worker::Used| usage.add(&id, Used { queries: count(u.queries), rows_read: count(u.rows_read), rows_written: count(u.rows_written), commits: count(u.commits), ..Default::default() });
        Db::open_of(&self.pool, who, store, meter).map_err(|e| Error::Busy(e.to_string()))
    }

    /// Let a database go once nobody uses it, or when it can't go on here: its process first, and
    /// after [`Engine::idle`] and its merges, which may wait for other databases', its store. A
    /// request that comes meanwhile is served, and the waiting begins again.
    async fn watch(self: Arc<Self>, id: String, mut db: Arc<Db>) {
        let process = PROCESS_IDLE.min(self.idle);
        loop {
            let lost = tokio::select! {
                () = db.idle(process) => false,
                () = db.store().lost() => true,
            };
            let slot = self.slot(&id);
            let mut place = slot.lock().await;
            let Some(o) = place.as_mut().filter(|o| Arc::ptr_eq(&o.db, &db)) else {
                drop(place);
                return self.tidy(&id, slot);
            };
            if !lost && !db.try_close() {
                // It is used again.
                continue;
            }
            let next = if lost { None } else { self.over(&id, &o.payer, db.store().clone()).ok() };
            if let Some(next) = next {
                (o.db, o.asked) = (next.clone(), Arc::default());
                let asked = o.asked.clone();
                drop(place);
                db = next;
                let unused = async {
                    tokio::time::sleep(self.idle - process).await;
                    db.store().settled().await;
                };
                tokio::select! {
                    () = unused => {}
                    () = db.store().lost() => {}
                    () = asked.notified() => continue,
                }
                place = slot.lock().await;
                let ours = place.as_ref().is_some_and(|o| Arc::ptr_eq(&o.db, &db));
                // (Asked for since: whoever was given it isn't sent away.)
                if ours && asked.notified().now_or_never().is_none() {
                    if let Some(o) = place.take() {
                        self.let_go(&id, o, false).await;
                    }
                } else if ours {
                    continue;
                }
            } else if let Some(o) = place.take() {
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

fn awake(db: &Arc<Db>) -> Result<Awake> {
    db.awake().map_err(|e| Error::Busy(e.to_string()))
}

fn stored(e: sqlite_store::Error) -> Error {
    use sqlite_store::Error as E;
    match e {
        E::OutOfHistory(why) => Error::OutOfHistory(why),
        E::Unknown => Error::Uncertain(e.to_string()),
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
            if let Some(me) = self.me.upgrade().filter(|me| me.is_open(id)) {
                let id = id.to_string();
                let closed = tokio::spawn(async move {
                    let slot = me.slot(&id);
                    let mut place = slot.lock().await;
                    if let Some(o) = place.take() {
                        me.let_go(&id, o, true).await;
                    }
                    drop(place);
                    me.tidy(&id, slot);
                });
                closed.await?;
            }
            Ok(())
        })
    }

    fn is_open(&self, id: &str) -> bool {
        self.open.lock().contains_key(id)
    }

    fn wake<'a>(&'a self, d: &'a Database) -> Fut<'a, Result<()>> {
        Box::pin(async move { self.db(&d.id).await.map(drop) })
    }

    fn forget(&self, c: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<()> {
        tokens::forget(c, id)
    }
}

/// This node's databases as the data API asks for them.
struct Here(Arc<Engine>, Address);

#[async_trait::async_trait]
impl Databases for Here {
    async fn find(&self, host: Option<&str>, token: Option<&str>) -> Result<Caller, Refused> {
        let token = token.ok_or_else(Refused::unauthorized)?;
        let (d, access) = self.0.tokens.check(token).map_err(refused)?.ok_or_else(Refused::unauthorized)?;
        // The host's database is the one that brought the request to this node. Another's token, which
        // a WebSocket says only here, opens nothing there.
        if self.1.names(host).is_some_and(|named| named != d.id) {
            return Err(Refused::unauthorized());
        }
        let payer = self.0.payer(&d.id);
        Ok(Caller { database: Arc::new(One { engine: self.0.clone(), id: d.id, token: token.to_string(), payer }), read_only: access != Access::Full })
    }
}

/// The database a request's token opened when the request began.
struct One {
    engine: Arc<Engine>,
    id: String,
    token: String,
    payer: Arc<Payer>,
}

#[async_trait::async_trait]
impl sqlite_server::Database for One {
    fn id(&self) -> &str {
        &self.id
    }

    fn owner(&self) -> &str {
        &self.payer.account
    }

    fn percent(&self) -> u8 {
        self.payer.percent
    }

    /// Asked right before something runs, which may be long after the request began (its body took a
    /// while, its stream waited): the token has to be good still.
    async fn open(&self) -> Result<Awake, Refused> {
        if !self.engine.tokens.opens(&self.token, &self.id).map_err(refused)? {
            return Err(Refused::unauthorized());
        }
        self.engine.db(&self.id).await.map_err(refused)
    }
}

fn refused(e: Error) -> Refused {
    use axum::http::StatusCode;
    match e {
        Error::Busy(why) => Refused::new(StatusCode::SERVICE_UNAVAILABLE, "busy", why),
        // It was deleted just now: a client isn't told that from a token that opens nothing.
        Error::NotFound(_) | Error::Conflict { .. } => Refused::unauthorized(),
        e => {
            tracing::error!(error = %e, "a database's request failed");
            Refused::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", "something went wrong inside roll; try again")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokens::NewTokenBody;
    use tenant_control::Settings;

    /// A WebSocket says its token only once it is at the node its host's database is served by: another
    /// database's opens nothing there, neither its own nor the host's.
    #[tokio::test]
    async fn a_token_opens_only_the_database_that_the_host_names() {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("sqlite.db")), "sqlite_host").unwrap();
        let catalog = Catalog::open(db, crate::PRODUCT).unwrap();
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
        let store = Store::start(tenant_log::Log::start("test", objects, Default::default()).await.unwrap(), Default::default()).unwrap();
        let worker = sqlite_worker::Config::new(sqlite_worker::Program::this().unwrap());
        let s = crate::Sqlite::new(catalog, store, worker, IDLE, "eu", Address::Domain("sqlite.eu.example".into())).unwrap();
        let mut made = Vec::new();
        for name in ["a", "b"] {
            let d = s.control.create(Settings { name: Some(name.into()), ..Default::default() }).await.unwrap();
            let token = s.tokens().create(&d.id, NewTokenBody::default()).unwrap().token;
            made.push((d.id, token));
        }
        let here = Here(s.engine.clone(), Address::Domain("sqlite.eu.example".into()));
        let host = |i: usize| format!("{}.sqlite.eu.example:443", made[i].0.to_uppercase());
        assert_eq!(here.find(Some(&host(0)), Some(&made[0].1)).await.ok().unwrap().database.id(), made[0].0);
        assert_eq!(here.find(Some(&host(0)), Some(&made[1].1)).await.err().unwrap().code, "unauthorized");
        assert_eq!(s.engine.open_now(), 0);
    }

    /// Its idle time may be over between a request finding a database open and using it. The request is
    /// slow here; the database waits for it, and sleeps right after.
    #[tokio::test]
    async fn a_database_waits_for_the_request_that_found_it_open() {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("sqlite.db")), "sqlite_awake").unwrap();
        let catalog = Catalog::open(db, crate::PRODUCT).unwrap();
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
        let store = Store::start(tenant_log::Log::start("test", objects, Default::default()).await.unwrap(), Default::default()).unwrap();
        let worker = sqlite_worker::Config::new(sqlite_worker::Program::this().unwrap());
        let s = crate::Sqlite::new(catalog, store, worker, Duration::ZERO, "eu", Address::Shared("http://127.0.0.1:1".into())).unwrap();
        let d = s.control.create(Settings { name: Some("a".into()), ..Default::default() }).await.unwrap();
        let found = s.engine.db(&d.id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        // (An import uses it without a process.)
        assert!(found.rewrite().await.is_ok(), "it was closed under the request");
        drop(found);
        let asleep = async {
            while s.engine.open_now() > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), asleep).await.expect("it sleeps once nobody has it");
    }
}
