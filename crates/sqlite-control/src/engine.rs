//! The databases in use on this node: opened from object storage by their first request, their SQL
//! run by sqlite-worker, let go a few seconds after their last. Nothing is kept for one that isn't
//! open.

use crate::Address;
use crate::tokens::{self, Access, Tokens};
use futures::FutureExt;
use parking_lot::Mutex;
use roll_cluster::{Cluster, Route};
use sqlite_server::{Caller, Databases, Refused, Server};
use sqlite_store::Store;
use sqlite_worker::{Awake, Db, PAGE, Pool, Share, Who};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
use tenant_control::{Catalog, Closed, Control, Database, Entry, Error, Fut, Payer, Result, Room, RoomNow, SizeNow, Usage, Used, count};
use tenant_log::At;
use tokio::sync::Notify;

/// How long a database stays open after its last request, unless told otherwise. Waking one takes a
/// few requests to object storage; keeping one takes little memory once its process ended.
pub const IDLE: Duration = Duration::from_secs(10);
/// How long its process stays after its last request, at most: it holds SQLite's memory, and another
/// is forked in milliseconds.
const PROCESS_IDLE: Duration = Duration::from_secs(3);
/// How often it's asked who pays for a database that is in use: an account may change its plan.
const PAYERS: Duration = Duration::from_secs(60);

/// The lease of a database (docs/code/cluster.md).
fn db_key(id: &str) -> String {
    tenant_control::lease_key(crate::PRODUCT, id)
}

/// How long a request waits for its database to open.
const OPENING: Duration = Duration::from_secs(30);

/// One database's place: whoever holds its lock opens or closes it, and others wait.
type Slot = Arc<tokio::sync::Mutex<Option<Open>>>;

struct Open {
    /// Changed for another over the same store when its process ends.
    db: Arc<Db>,
    /// Told of each request.
    asked: Arc<Notify>,
    /// Where its data is ([`Database::tenant`]). A restore puts it elsewhere.
    tenant: String,
    /// As found when it was opened, and by a request about every [`PAYERS`] since.
    payer: Arc<Payer>,
    /// When it's to be found again.
    payer_until: Instant,
    /// What [`Engine::lease`] said when it was opened.
    lease: i64,
    /// Its size when it was opened.
    was: i64,
}

fn size_of(store: &sqlite_store::Db) -> Option<i64> {
    Some(store.snapshot().ok()?.pages() as i64 * PAGE as i64)
}

impl Open {
    /// The database for a request. Until that connected, neither its process nor its store goes.
    fn ask(&self) -> Result<Awake> {
        self.asked.notify_one();
        awake(&self.db)
    }
}

/// What this node's databases hold of its memory, in bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Holds {
    /// What clients sent and are told.
    pub clients: usize,
    /// Pages that are kept to be read again.
    pub pages: usize,
    /// Commits that aren't in layers yet.
    pub unflushed: usize,
    /// Its workers, which are processes of their own.
    pub workers: usize,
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
    pub fn start(store: Arc<Store>, worker: sqlite_worker::Config, usage: Arc<Usage>, catalog: Catalog, idle: Duration, sockets: Share) -> Result<Arc<Self>> {
        let tokens = Tokens::open(catalog)?;
        let pool = Pool::new(worker);
        let mut cfg = sqlite_server::Config { sockets, ..Default::default() };
        // (What a node of this size has room for.)
        cfg.answer_bytes = cfg.answer_bytes.min(pool.limits().answer_bytes as usize);
        Ok(Arc::new_cyclic(|me| Self { me: me.clone(), store, pool, usage, tokens, open: Mutex::default(), idle, cfg, control: OnceLock::new() }))
    }

    pub fn holds(&self) -> Holds {
        Holds { clients: self.pool.memory().held(), pages: self.store.cached(), unflushed: self.store.unflushed().0, workers: self.pool.held() }
    }

    pub(crate) fn counts_for(&self, control: &Arc<Control>) {
        let _ = self.control.set(Arc::downgrade(control));
    }

    /// Who pays for database `id`. Looked up when it's opened, by the requests that come before it is, and by one now and then
    /// while it's in use.
    fn payer(&self, id: &str) -> Arc<Payer> {
        let control = self.control.get().and_then(Weak::upgrade);
        let now = Instant::now();
        let known = self.look(id, |o| {
            // (By one request: the others go on with what is known.)
            let again = o.payer_until <= now;
            if again {
                o.payer_until = now + PAYERS;
            }
            Some((o.payer.clone(), again))
        });
        match (known, control) {
            (Some((payer, true)), Some(c)) => match c.find_payer(id) {
                Ok(new) if new != *payer => {
                    let new = Arc::new(new);
                    self.look(id, |o| {
                        o.payer = new.clone();
                        o.db.counts_for(who(id, &new));
                        o.db.store().counts_for(who(id, &new));
                        Some(())
                    });
                    new
                }
                Ok(_) => payer,
                Err(e) => {
                    tracing::warn!(id, error = %e, "finding who pays for a database failed: it stays with who did");
                    payer
                }
            },
            (Some((payer, _)), _) => payer,
            (None, Some(c)) => Arc::new(c.payer(id)),
            (None, None) => Arc::new(Payer { account: id.to_string(), percent: 100 }),
        }
    }

    /// For whom what database `id` takes of the node is counted.
    pub(crate) fn who(&self, id: &str) -> Who {
        who(id, &self.payer(id))
    }

    /// The data API of every database.
    pub(crate) fn server(self: &Arc<Self>, address: &Address) -> Arc<Server> {
        Server::new(Arc::new(Here(self.clone(), address.clone())), &self.pool, self.cfg.clone())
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

    /// The number of the stay on this node that database `id`'s lease is in, as far as the node knows
    /// without asking anybody; `None`: it has none. Another one each time the lease was away, so what was
    /// open or read under one number is good only while that is still the number. Always 0 on a node of its own.
    fn lease(&self, id: &str) -> Option<i64> {
        match self.cluster() {
            Some(c) => c.tenure(&db_key(id)).map(|n| n as i64),
            None => Some(0),
        }
    }

    fn cluster(&self) -> Option<Arc<Cluster>> {
        self.control.get()?.upgrade()?.cluster().cloned()
    }

    /// Database `id`, whose data is `tenant`, if it is open and nobody is opening or closing it. One that was
    /// opened under an older lease isn't: another node may have written to it since. Nor is what it was before
    /// a restore. (That closes it, but only on the node that ran it: the lease may have gone to another
    /// meanwhile, which opened what was still the database's data then.)
    fn ready(&self, id: &str, tenant: &str) -> Option<(Awake, i64, String)> {
        let lease = self.lease(id)?;
        self.look(id, |o| if o.lease == lease && o.tenant == tenant { Some((o.ask().ok()?, lease, o.tenant.clone())) } else { None })
    }

    /// `what` of database `id`, if it is open and nobody is opening or closing it. The map is held
    /// meanwhile, so `what` is quick and asks nobody: whoever tidies just then would take a place held
    /// for a moment for one that somebody waits for, and leave it, and with it the lease, for good.
    fn look<T>(&self, id: &str, what: impl FnOnce(&mut Open) -> Option<T>) -> Option<T> {
        let open = self.open.lock();
        let mut place = open.get(id)?.try_lock().ok()?;
        what(place.as_mut()?)
    }

    /// Database `id`, opened if it isn't. A request that leaves meanwhile, or waited long enough,
    /// leaves the opening to go on.
    ///
    /// It takes an id, not a row of the catalog: whatever a request read there before it waited (for its
    /// body, for a place) may be over. Where the data is, and whether there is any, is read once the
    /// database's place is held.
    pub(crate) async fn db(&self, id: &str) -> Result<Awake> {
        let tenant = self.tokens.catalog().live(id)?.tenant;
        Ok(self.held(id, &tenant).await?.0)
    }

    /// The same for whoever just read where its data is. And what [`Engine::lease`] said when it was opened, and
    /// where the data of what is open is: a restore may have put it elsewhere since that was read.
    async fn held(&self, id: &str, tenant: &str) -> Result<(Awake, i64, String)> {
        if let Some(db) = self.ready(id, tenant) {
            return Ok(db);
        }
        let Some(me) = self.me.upgrade() else { return Err(Error::Moving) };
        let of = id.to_string();
        match tokio::time::timeout(OPENING, tokio::spawn(async move { me.opened(&of).await })).await {
            Ok(Ok(opened)) => opened,
            Ok(Err(e)) => Err(Error::Internal(e.into())),
            Err(_) if self.tokens.catalog().is_restoring(id).await => Err(Error::Busy("the database is being restored; try again in a few seconds".into())),
            Err(_) => Err(Error::Busy("opening the database takes longer than usual; try again".into())),
        }
    }

    async fn opened(&self, id: &str) -> Result<(Awake, i64, String)> {
        let slot = self.slot(id);
        let mut place = slot.lock().await;
        // A WebSocket that said nothing for a while finds the lease given back: it's taken again, or the
        // database is another node's.
        let guard = match self.cluster() {
            None => None,
            Some(c) => match c.route_async(&db_key(id)).await {
                Ok(Route::Local(guard)) => Some(guard),
                other => {
                    drop(place);
                    self.tidy(id, slot);
                    return Err(match other {
                        Ok(Route::Forward(_)) => Error::Elsewhere,
                        _ => Error::Moving,
                    });
                }
            },
        };
        let Entry { database: d, .. } = match self.tokens.catalog().entry(id).await {
            Ok(e) => e,
            Err(e) => {
                drop(place);
                self.tidy(id, slot);
                return Err(e);
            }
        };
        let lease = guard.as_ref().map_or(0, |g| g.tenure() as i64);
        if let Some(o) = place.as_ref().filter(|o| o.lease == lease && o.tenant == d.tenant) {
            o.db.store().keeps(d.keeps());
            return Ok((o.ask()?, lease, d.tenant));
        }
        if let Some(old) = place.take() {
            self.let_go(id, old, true).await;
        }
        let opening = async {
            // (The place is held here, so this looks it up.)
            let payer = self.payer(id);
            let room = async {
                match self.control.get().and_then(Weak::upgrade) {
                    Some(c) => c.room_soon(&payer.account, std::future::ready(payer.account.clone())).await,
                    None => RoomNow { room: Room::default(), later: None },
                }
            };
            let store = async {
                let store = self.store.open_claiming(&d.tenant, guard.as_ref().is_some_and(|g| !g.unheld())).await.map_err(|e| unopened(id, e))?;
                if let Some(g) = &guard {
                    g.settle();
                }
                Ok::<_, Error>(store)
            };
            // (Both wait: one for storage, the other for the catalog. One that can't be opened waits for nobody.)
            let (store, now) = tokio::try_join!(store, async { Ok(room.await) })?;
            if d.restoring_ms.is_some() && let Err(e) = self.tokens.catalog().restored(id, &d.tenant) {
                tracing::warn!(id, error = %e, "that a restored database is ready couldn't be written; it's looked at again");
            }
            store.keeps(d.keeps());
            store.counts_for(who(id, &payer));
            let was = size_of(&store).unwrap_or_default();
            let (room, control) = (now.room.after(was - d.size_bytes), self.control.get().cloned());
            let db = self.over(id, &payer, store, room)?;
            if let Some(c) = control.as_ref().and_then(Weak::upgrade) {
                c.told(id, room);
            }
            if let Some(later) = now.later {
                // (Once its process has gone and come back it has asked again.)
                let (db, counted, id) = (Arc::downgrade(&db), d.size_bytes, id.to_string());
                tokio::spawn(async move {
                    if let Ok(room) = later.await && let Some(db) = db.upgrade() {
                        let room = room.after(size_of(db.store()).unwrap_or(counted) - counted);
                        tell(&db, room);
                        if let Some(c) = control.and_then(|c| c.upgrade()) {
                            c.told(&id, room);
                        }
                    }
                });
            }
            Ok(Open { was, db, asked: Arc::default(), tenant: d.tenant, payer, payer_until: Instant::now() + PAYERS, lease })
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
        let (db, asked, tenant) = (o.db.clone(), o.ask(), o.tenant.clone());
        *place = Some(o);
        self.usage.add(id, Used { wakes: 1, ..Default::default() });
        if let Some(me) = self.me.upgrade() {
            tokio::spawn(me.watch(id.to_string(), db));
        }
        drop(guard);
        Ok((asked?, lease, tenant))
    }

    /// SQL for database `id` over its open `store`, which may do what `room` says. Its process starts with the first request.
    fn over(&self, id: &str, payer: &Payer, store: sqlite_store::Db, room: Room) -> Result<Arc<Db>> {
        let who = who(id, payer);
        let (usage, id) = (self.usage.clone(), id.to_string());
        let meter = move |u: sqlite_worker::Used| {
            usage.add(&id, Used { queries: count(u.queries), rows_read: count(u.rows_read), rows_written: count(u.rows_written), commits: count(u.commits), work_us: count(u.work_us), ..Default::default() });
        };
        let db = Db::open_of(&self.pool, who, store, meter).map_err(|e| Error::Busy(e.to_string()))?;
        tell(&db, room);
        Ok(db)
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
            let room = || {
                let control = self.control.get().and_then(Weak::upgrade)?;
                let grown = || Some(size_of(db.store())? - control.catalog.live(&id).ok()?.size_bytes);
                Some(control.room(&o.payer.account).after(grown().unwrap_or(0)))
            };
            let next = if lost { None } else { self.over(&id, &o.payer, db.store().clone(), room().unwrap_or_default()).ok() };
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
        let size_bytes = size_of(o.db.store());
        let store = o.db.store();
        if let Err(e) = if soon { store.close_soon().await } else { store.close().await } {
            tracing::debug!(id, error = %e, "a database was closed without storing its last state: the next open replays its log");
            // (Its last write may still be on its way.)
            if let Some(c) = self.cluster() {
                c.unsettle(&db_key(id));
            }
            return;
        }
        let stored_bytes = store.stored_bytes().map(|(own, _)| own as i64);
        self.usage.add(id, Used { closed: vec![Closed { tenant: o.tenant, size_bytes, stored_bytes }], ..Default::default() });
        if let Some(c) = self.control.get().and_then(Weak::upgrade) {
            c.closed(id);
        }
    }
}

/// What a database may do from now on.
fn tell(db: &Db, room: Room) {
    db.may_grow(room.left);
    db.may_write(room.writes);
}

fn who(id: &str, payer: &Payer) -> Who {
    Who::new(&payer.account, id).with_percent(payer.percent)
}

fn awake(db: &Arc<Db>) -> Result<Awake> {
    db.awake().map_err(|e| Error::Busy(e.to_string()))
}

/// Database `id` couldn't be opened, so whoever asked for something has had nothing done.
fn unopened(id: &str, e: sqlite_store::Error) -> Error {
    use sqlite_store::Error as E;
    match e {
        E::Storage(why) => tenant_control::unopened(id, &why),
        E::Corrupt(_) => tenant_control::unopened(id, &e.into()),
        E::Unknown | E::Fenced | E::Closed => Error::Moving,
        e => stored(e),
    }
}

fn stored(e: sqlite_store::Error) -> Error {
    use sqlite_store::Error as E;
    match e {
        E::OutOfHistory(why) => Error::OutOfHistory(why),
        E::Unknown => Error::Uncertain(e.to_string()),
        E::Fenced | E::Closed => Error::Busy("the database is moving to another node; try again".into()),
        // (More is to be written than it can: it would only be more if it was asked again at once.)
        E::Busy => Error::Busy("the database has more to store than it can just now; try again".into()),
        E::Storage(why) if tenant_log::is_newer(&why) => tenant_control::newer(&why),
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

    fn room(&self, id: &str, room: Room) {
        self.look(id, |o| {
            tell(&o.db, room);
            Some(())
        });
    }

    fn keeps(&self, id: &str, tenant: &str, keeps: Duration) {
        self.look(id, |o| (o.tenant == tenant).then(|| o.db.store().keeps(keeps)));
    }

    fn size_now(&self, id: &str, tenant: &str, keeps: Duration) -> Option<SizeNow> {
        let lease = self.lease(id)?;
        self.look(id, |o| {
            if o.lease != lease || o.tenant != tenant {
                return None;
            }
            let size = size_of(o.db.store())?;
            Some(SizeNow { size, grown: size - o.was, own: o.db.store().own_now(keeps).map(count) })
        })
    }

    fn wake<'a>(&'a self, d: &'a Database) -> Fut<'a, Result<()>> {
        Box::pin(async move {
            let Some(me) = self.me.upgrade() else { return Err(Error::Elsewhere) };
            let id = d.id.clone();
            // (However long it takes: no client waits for this. On a task of its own: it's never left half open.)
            let opened = tokio::spawn(async move { me.opened(&id).await.map(drop) }).await;
            opened.map_err(|e| Error::Internal(e.into()))?
        })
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
        Ok(Caller { database: Arc::new(One { engine: self.0.clone(), id: d.id, tenant: Mutex::new(d.tenant), token: token.to_string(), payer, under: AtomicI64::new(NEVER) }), read_only: access != Access::Full })
    }
}

/// The database a request's token opened when the request began.
struct One {
    engine: Arc<Engine>,
    id: String,
    /// Where its data was when the request began, or when it was last opened for it.
    tenant: Mutex<String>,
    token: String,
    payer: Arc<Payer>,
    /// What [`Engine::lease`] said when it was last opened for this caller.
    under: AtomicI64,
}

/// (Before the first time.)
const NEVER: i64 = i64::MIN;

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
        let tenant = self.engine.tokens.opens(&self.token, &self.id).map_err(refused)?.ok_or_else(Refused::unauthorized)?;
        let (db, lease, tenant) = self.engine.held(&self.id, &tenant).await.map_err(refused)?;
        self.under.store(lease, Relaxed);
        *self.tenant.lock() = tenant;
        Ok(db)
    }

    /// (Not a lease that came after what it has open: that was read under the one before.) The number is of where the data is too:
    /// for a request that began after a restore it's another than for the connection its stream has from before.
    fn lease(&self) -> Option<i64> {
        let under = self.under.load(Relaxed);
        let now = self.engine.lease(&self.id).filter(|now| under == NEVER || under == *now)?;
        let mut number = std::hash::DefaultHasher::new();
        (now, &*self.tenant.lock()).hash(&mut number);
        Some(number.finish() as i64)
    }
}

fn refused(e: Error) -> Refused {
    use axum::http::StatusCode;
    match e {
        Error::Busy(why) => Refused::new(StatusCode::SERVICE_UNAVAILABLE, "busy", why),
        Error::Elsewhere => Refused::elsewhere(),
        e @ Error::Moving => Refused::new(StatusCode::SERVICE_UNAVAILABLE, "busy", e.to_string()),
        // It was deleted just now: a client isn't told that from a token that opens nothing.
        Error::NotFound(_) | Error::Conflict { .. } => Refused::unauthorized(),
        Error::Uncertain(why) => Refused::new(StatusCode::INTERNAL_SERVER_ERROR, "uncertain", why),
        e => {
            tracing::error!(error = %e, "a database's request failed");
            Refused::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", "something went wrong inside roll")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokens::NewTokenBody;
    use tenant_control::Settings;

    const SOCKETS: Share = Share { node: 1000, owner: 1000, database: 1000 };

    /// Whoever asks for a database that can't be opened may ask again, whatever is wrong with it: nothing was done.
    #[test]
    fn an_opening_that_failed_did_nothing() {
        use sqlite_store::Error as E;
        for e in [E::Storage(Arc::new(anyhow::anyhow!("away"))), E::Corrupt("a gap in the commits".into()), E::Unknown, E::Fenced] {
            assert!(matches!(unopened("sq-1", e.clone()), Error::Busy(_) | Error::Moving), "{e:?}");
        }
    }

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
        let s = crate::Sqlite::new(catalog, store, worker, IDLE, "eu", Address::Domain("sqlite.eu.example".into()), SOCKETS).unwrap();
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

    /// An account that changes its plan has its new part of the node soon, also for a database that is never idle.
    #[tokio::test]
    async fn a_busy_database_gets_its_new_plan() {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("sqlite.db")), "sqlite_plan").unwrap();
        let catalog = Catalog::open(db, crate::PRODUCT).unwrap();
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
        let store = Store::start(tenant_log::Log::start("test", objects, Default::default()).await.unwrap(), Default::default()).unwrap();
        let worker = sqlite_worker::Config::new(sqlite_worker::Program::this().unwrap());
        let s = crate::Sqlite::new(catalog, store, worker, IDLE, "eu", Address::Shared("http://127.0.0.1:1".into()), SOCKETS).unwrap();
        // What the account's plan gives it; 0: nobody knows just now. And how often that was asked.
        let plan = Arc::new((AtomicI64::new(50), AtomicI64::new(0)));
        let said = plan.clone();
        s.control.paid_by(Box::new(move |_| {
            said.1.fetch_add(1, Relaxed);
            match said.0.load(Relaxed) {
                0 => Err("the accounts can't be read".into()),
                percent => Ok(Some(Payer { account: "a".into(), percent: percent as u8 })),
            }
        }));
        let d = s.control.create(Settings { name: Some("a".into()), ..Default::default() }).await.unwrap();
        let found = s.engine.db(&d.id).await.unwrap();
        let before = plan.1.load(Relaxed);
        for (now, later, percent, asked) in [(25, false, 50, 0), (25, true, 25, 1), (25, false, 25, 1), (0, true, 25, 2), (100, true, 100, 3)] {
            plan.0.store(now, Relaxed);
            if later {
                s.engine.look(&d.id, |o| Some(std::mem::replace(&mut o.payer_until, Instant::now()))).unwrap();
            }
            for _ in 0..3 {
                assert_eq!((s.engine.who(&d.id).percent, found.who().percent), (percent, percent), "{now}, {later}");
            }
            assert_eq!(plan.1.load(Relaxed) - before, asked, "{now}, {later}");
        }
        assert_eq!(&*found.who().owner, "a");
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
        let s = crate::Sqlite::new(catalog, store, worker, Duration::ZERO, "eu", Address::Shared("http://127.0.0.1:1".into()), SOCKETS).unwrap();
        let d = s.control.create(Settings { name: Some("a".into()), ..Default::default() }).await.unwrap();
        let found = s.engine.db(&d.id).await.unwrap();
        // (Whoever read where its data was before a restore hears where it is.)
        assert_eq!(s.engine.held(&d.id, "sqlite/before").await.unwrap().2, d.tenant);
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
