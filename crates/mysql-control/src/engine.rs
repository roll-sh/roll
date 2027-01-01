//! The databases in use on this node: mysql-server's connections and the console's queries, both on
//! mysql-engine. A database is opened by its first use and let go a few seconds after its last.

use crate::users::{self, Login, Users};
use crate::{PRODUCT, SCHEMA, console, held};
use crate::sql::{Answer, Query};
use budget::Who;
use budget::cores::Tells;
use futures::future::BoxFuture;
use kv_store::Store;
use mysql_engine::{Before, Options, Work};
use mysql_proto::response::Change;
use mysql_server::engine::Interrupt;
use mysql_server::{Config, Connections, Field, Known, Node, OpenError, Prepared, Results, Sent, Served, Settings, SqlError, Start};
use parking_lot::Mutex;
use roll_cluster::Cluster;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;
use tenant_control::{Catalog, Closed, Control, Database, Entry, Error, Fut, Payer, Result, Room, RoomNow, SizeNow, Usage, Used, count, lease_key};
use tenant_log::{At, Log};
use tokio::sync::Semaphore;

/// A database's connections on one node.
const MAX_CONNECTIONS: u32 = 1000;
/// And its queries over HTTP: one that nobody waits for any more goes on until its commit is stored, however long storage is away.
/// (Of small ones that wait some 900 fill the memory that a database's statements have. Half of it stays for others.)
const MAX_QUERIES: usize = 500;
/// Places of roll's own ([`Query::own`]): whoever holds all the others can still be thrown out.
const OWN_QUERIES: usize = 16;

pub struct Engine {
    log: Arc<Log>,
    store: Arc<Store>,
    work: Arc<Work>,
    pub node: Arc<Node<Stored>>,
    users: Users,
    pays: Pays,
    control: Limits,
    /// [`MAX_QUERIES`], but in tests.
    queries: Arc<AtomicUsize>,
    opened: Opened,
    cluster: Leases,
}

/// How this node's databases are.
#[derive(Clone, Copy, Debug, Default)]
pub struct Signals {
    /// Since the process started.
    pub told: mysql_server::Told,
    /// Databases that are loaded.
    pub open: usize,
    /// Of what their clients may hold of the node's memory, in percent, without what is kept only to spare: that goes before anybody
    /// is refused.
    pub memory: usize,
    /// Of what commits may take until they are in tables, in percent.
    pub unflushed: usize,
    /// From how many networks somebody tried wrong passwords of one user within a day, where it's most.
    pub guessed_from: usize,
}

/// What this node's databases hold of its memory, in bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Holds {
    /// For their clients: statements, answers, sessions.
    pub clients: usize,
    /// Blocks of tables that are kept to be read again.
    pub blocks: usize,
    /// Commits that aren't in tables yet.
    pub unflushed: usize,
}

/// Whose leases say which databases are this node's. Without one all are.
type Leases = Arc<OnceLock<Arc<Cluster>>>;

/// Says what a database may do that is opened, once it's there.
type Limits = Arc<OnceLock<Weak<Control>>>;

/// The databases that are open here.
type Opened = Arc<Mutex<HashMap<String, Here>>>;

struct Here {
    db: Weak<mysql_engine::Engine>,
    /// Its size when it was opened.
    was: i64,
    tenant: String,
    /// The [`stay`] in which it was opened.
    stay: Option<u64>,
}

/// The number of the stay on this node that database `id`'s lease is in; `None`: it has none. Always 0 on a node of its own.
fn stay(cluster: &Leases, id: &str) -> Option<u64> {
    cluster.get().map_or(Some(0), |c| c.tenure(&lease_key(PRODUCT, id)))
}

/// How a database's payer is found, once there is a [`Control`](tenant_control::Control).
type Pays = Arc<OnceLock<Box<dyn Fn(&str) -> Payer + Send + Sync>>>;

impl Engine {
    /// `work` is what all statements of the node sort and keep rows in; `cfg` says where clients connect and what they are told; `usage` counts what databases did.
    pub fn start(log: Arc<Log>, store: Arc<Store>, work: Arc<Work>, cfg: Config, catalog: Catalog, usage: Arc<Usage>, users: Users) -> Arc<Self> {
        let (pays, control, opened, cluster) = (Pays::default(), Limits::default(), Opened::default(), Leases::default());
        let queries = Arc::new(AtomicUsize::new(MAX_QUERIES));
        let stored = Stored { store: store.clone(), work: work.clone(), catalog, usage, users: users.clone(), pays: pays.clone(), control: control.clone(), queries: queries.clone(), opened: opened.clone(), cluster: cluster.clone() };
        Arc::new(Self { log, store, work, node: Node::new(cfg, Arc::new(Logins { users: users.clone(), pays: pays.clone() }), stored), users, pays, control, queries, opened, cluster })
    }

    /// Whose part of the node's memory a database's connections and statements take. Set once.
    pub fn paid_by(&self, f: impl Fn(&str) -> Payer + Send + Sync + 'static) {
        let _ = self.pays.set(Box::new(f));
    }

    /// `control` says what the databases an account pays for may do ([`Control::room_soon`]). Set once.
    pub fn limited_by(&self, control: &Arc<Control>) {
        let _ = self.control.set(Arc::downgrade(control));
    }

    /// So many queries over HTTP at a time for each database that is opened from now on, instead of the usual 500: a test fills them all.
    pub fn queries_at_a_time(&self, most: usize) {
        self.queries.store(most, Ordering::Relaxed);
    }

    /// Whose part of the node a database takes.
    fn who(&self, id: &str) -> Who {
        self.pays.get().map(|f| f(id)).map_or_else(|| Who::new(id, id), |p| Who::new(&p.account, id).with_percent(p.percent))
    }

    /// What whoever runs roll hears of (docs/databases/README.md, "What to watch").
    pub fn signals(&self) -> Signals {
        let part = |b: &Arc<budget::Budget>| {
            let idle = b.spare().saturating_sub(b.nothing(&budget::Who::new("", "")).spare_in_use().node);
            b.held().saturating_sub(idle) * 100 / b.share().node.max(1)
        };
        Signals { told: mysql_server::told_so_far(), open: self.node.loaded(), memory: part(&self.node.cfg.memory), unflushed: part(&self.store.unflushed), guessed_from: self.node.guessed_from() }
    }

    pub fn holds(&self) -> Holds {
        let store = self.store.stats();
        Holds { clients: self.node.cfg.memory.held(), blocks: store.cache.memory_bytes, unflushed: store.unflushed_bytes }
    }

    /// Databases are served here only while this node holds their leases. Once, before any is opened.
    pub(crate) fn join(&self, cluster: Arc<Cluster>) {
        let _ = self.cluster.set(cluster);
    }

    fn opened<T>(&self, id: &str, what: impl FnOnce(&Here, Arc<mysql_engine::Engine>) -> Option<T>) -> Option<T> {
        let opened = self.opened.lock();
        let here = opened.get(id)?;
        what(here, here.db.upgrade()?)
    }
}

/// What a database may do from now on.
fn tell(db: &mysql_engine::Engine, room: Room) {
    db.may_grow(room.left);
    db.is_over(room.over);
    db.may_write(room.writes);
}

/// Who may connect: the control plane's users, and those made in SQL.
struct Logins {
    users: Users,
    pays: Pays,
}

impl mysql_server::Catalog for Logins {
    fn lookup<'a>(&'a self, db: &'a str, user: &'a str) -> BoxFuture<'a, anyhow::Result<Known>> {
        Box::pin(async move {
            let Some(logins) = self.users.records(db, user)? else { return Ok(Known::default()) };
            Ok(Known { logins, max_connections: MAX_CONNECTIONS })
        })
    }

    fn lookups<'a>(&'a self, of: Vec<(String, String)>) -> BoxFuture<'a, anyhow::Result<Vec<Known>>> {
        Box::pin(async move {
            let known = |logins: Option<_>| logins.map_or_else(Known::default, |logins| Known { logins, max_connections: MAX_CONNECTIONS });
            Ok(self.users.records_of(&of)?.into_iter().map(known).collect())
        })
    }

    fn tried_old<'a>(&'a self, db: &'a str, id: u64, before: &'a Before) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Err(e) = self.users.tried_old(db, id, before) {
                tracing::warn!(db, error = %e, "mysql: that an old password is still in use couldn't be written");
            }
        })
    }

    fn payer<'a>(&'a self, db: &'a str) -> BoxFuture<'a, Option<Who>> {
        Box::pin(async move { self.pays.get().map(|f| f(db)).map(|p| Who::new(&p.account, db).with_percent(p.percent)) })
    }
}

/// Opens databases where the catalog says their data is.
pub struct Stored {
    store: Arc<Store>,
    work: Arc<Work>,
    catalog: Catalog,
    usage: Arc<Usage>,
    users: Users,
    pays: Pays,
    control: Limits,
    queries: Arc<AtomicUsize>,
    opened: Opened,
    cluster: Leases,
}

impl Stored {
    /// What a database may do that is opened: `account` is the one that its bill last went to.
    ///
    /// Who pays for it is asked for when a client logs in or wakes, right before it's opened, and a connection from another node brings it
    /// along, where it was looked at every [`PAYER`]. So it isn't asked again if somebody said it within that time and the catalog's row
    /// names the same account. A project that went to another account since, and of which nobody has heard, is heard of as if that were a
    /// moment after the opening: by the look at every open database, and with the minute's count after that its limits are the new one's.
    async fn room(&self, id: &str, account: Option<&str>, connections: &Connections) -> RoomNow {
        let (Some(pays), Some(control)) = (self.pays.get().map(|_| self.pays.clone()), self.control.get().and_then(Weak::upgrade)) else {
            return RoomNow { room: Room::default(), later: None };
        };
        // (A database that nobody pays for is its own payer.)
        let may_pay = account.unwrap_or(id).to_string();
        let known = connections.payer(PAYER).is_some_and(|w| *w.owner == *may_pay);
        let (of, account) = (id.to_string(), may_pay.clone());
        let payer = async move {
            if known {
                return account;
            }
            let asked = tokio::task::spawn_blocking(move || pays.get().map(|f| f(&of).account)).await;
            asked.ok().flatten().unwrap_or(account)
        };
        control.room_soon(&may_pay, payer).await
    }
}

/// How often who pays for an open database is looked at ([`Config::look_again`]), and for so long it's good to know.
const PAYER: Duration = Duration::from_secs(30);

impl mysql_server::Engine for Stored {
    type Database = Open;

    async fn open(&self, id: &str, connections: Arc<Connections>) -> anyhow::Result<Open> {
        let Entry { database: d, account } = self.catalog.entry(id).await?;
        let (keeps, tenant, counted, restoring) = (d.keeps(), d.tenant, d.size_bytes, d.restoring_ms.is_some());
        let directory = Arc::new(users::Logins { users: self.users.clone(), db: id.to_string() });
        // (It is this node's while this runs. If it isn't any more, somebody else may have it: then too it is claimed. The
        // stay is read before what is known of it: only the one that this began in is settled, never one that began since.)
        let stay = self.cluster.get().map(|c| (c.clone(), lease_key(PRODUCT, id)));
        let stay = stay.map(|(c, key)| {
            let tenure = c.tenure(&key);
            (c.unheld(&key) != Some(true), tenure, c, key)
        });
        let opening = async {
            let served = Served::open(self.store.clone(), self.work.clone(), tenant.clone(), connections.clone(), directory, stay.as_ref().is_some_and(|s| s.0)).await?;
            if let Some((_, Some(tenure), c, key)) = &stay {
                c.settle(key, *tenure);
            }
            anyhow::Ok(served)
        };
        // (Both wait: one for storage, the other for the catalog. One that can't be opened waits for nobody.)
        let (served, now) = tokio::try_join!(opening, async { Ok(self.room(id, account.as_deref(), &connections).await) })?;
        if restoring && let Err(e) = self.catalog.restored(id, &tenant) {
            tracing::warn!(id, error = %e, "that a restored database is ready couldn't be written; it's looked at again");
        }
        served.0.keeps(keeps);
        let (usage, of) = (self.usage.clone(), id.to_string());
        served.0.meter(move |u| {
            usage.add(&of, Used { rows_read: count(u.rows_read), rows_written: count(u.rows_written), commits: count(u.commits), ..Default::default() });
        });
        let was = served.0.size_now() as i64;
        let (room, control) = (now.room.after(was - counted), self.control.get().cloned());
        tell(&served.0, room);
        if let Some(c) = control.as_ref().and_then(Weak::upgrade) {
            c.told(id, room);
        }
        if let Some(later) = now.later {
            let (db, id) = (Arc::downgrade(&served.0), id.to_string());
            tokio::spawn(async move {
                if let Ok(room) = later.await && let Some(db) = db.upgrade() {
                    let room = room.after(db.size_now() as i64 - counted);
                    tell(&db, room);
                    if let Some(c) = control.and_then(|c| c.upgrade()) {
                        c.told(&id, room);
                    }
                }
            });
        }
        let here = Here { db: Arc::downgrade(&served.0), was, tenant: tenant.clone(), stay: stay.map_or(Some(0), |s| s.1) };
        self.opened.lock().insert(id.to_string(), here);
        self.usage.add(id, Used { wakes: 1, ..Default::default() });
        let works: Tells = {
            let (usage, id) = (self.usage.clone(), id.to_string());
            Arc::new(move |work| usage.add(&id, Used { work_us: work.as_micros() as i64, ..Default::default() }))
        };
        Ok(Open { served, id: id.to_string(), tenant, usage: self.usage.clone(), works, opened: self.opened.clone(), closed: AtomicBool::new(false), cluster: self.cluster.clone(), control: self.control.get().cloned(), queries: Arc::new(Semaphore::new(self.queries.load(Ordering::Relaxed))), own_queries: Arc::new(Semaphore::new(OWN_QUERIES)) })
    }

    async fn is_current(&self, id: &str, db: &Open) -> bool {
        match self.catalog.entry(id).await {
            Ok(Entry { database: d, .. }) => {
                let same = d.tenant == db.tenant;
                if same {
                    db.served.0.keeps(d.keeps());
                }
                same
            }
            Err(Error::NotFound(_) | Error::Conflict { .. }) => false,
            // Nobody knows: what is open goes on.
            Err(e) => {
                tracing::warn!(id, error = %e, "whether an open database is the catalog's couldn't be read");
                true
            }
        }
    }

    async fn is_restoring(&self, id: &str) -> bool {
        self.catalog.is_restoring(id).await
    }

    fn fits(&self, state: &[u8]) -> std::result::Result<(), String> {
        mysql_server::fits(state)
    }
}

/// An open database.
pub struct Open {
    served: Served,
    id: String,
    /// Where its data was when it was opened.
    tenant: String,
    usage: Arc<Usage>,
    /// Counts its statements' working time.
    works: Tells,
    opened: Opened,
    /// In good order: nothing of it is on its way to storage any more.
    closed: AtomicBool,
    cluster: Leases,
    control: Option<Weak<Control>>,
    /// Places for queries over HTTP.
    queries: Arc<Semaphore>,
    own_queries: Arc<Semaphore>,
}

impl Drop for Open {
    fn drop(&mut self) {
        if !self.closed.load(Ordering::Acquire)
            && let Some(c) = self.cluster.get()
        {
            c.unsettle(&lease_key(PRODUCT, &self.id));
        }
        let mut opened = self.opened.lock();
        // (It may have been opened again already.)
        if opened.get(&self.id).is_some_and(|o| o.db.as_ptr() == Arc::as_ptr(&self.served.0)) {
            opened.remove(&self.id);
        }
        if opened.is_empty() {
            opened.shrink_to_fit();
        }
    }
}

impl mysql_server::Database for Open {
    type Session = Counted;

    async fn start(&self, start: Start<'_>) -> Result<Counted, SqlError> {
        let runs = start.runs;
        let session = self.served.start(start).await?;
        runs.tell(&self.works);
        Ok(self.counted(session))
    }

    async fn wake(&self, start: Start<'_>, state: &[u8]) -> Result<Counted, SqlError> {
        let runs = start.runs;
        let session = self.served.wake(start, state).await?;
        runs.tell(&self.works);
        Ok(self.counted(session))
    }

    fn unwritten(&self) -> usize {
        self.served.unwritten()
    }

    async fn close(&self) -> anyhow::Result<()> {
        self.served.close().await?;
        self.closed.store(true, Ordering::Release);
        // How large it is, and what of what it needs, its history too, is its own.
        let stored_bytes = self.served.0.stored_bytes().map(|(own, _)| own as i64);
        let closed = Closed { tenant: self.tenant.clone(), size_bytes: Some(self.served.0.size_now() as i64), stored_bytes };
        self.usage.add(&self.id, Used { closed: vec![closed], ..Default::default() });
        if let Some(c) = self.control.as_ref().and_then(Weak::upgrade) {
            c.closed(&self.id);
        }
        Ok(())
    }

    fn is_at_work(&self) -> bool {
        self.served.0.makes_room()
    }

    async fn lost(&self) {
        self.served.lost().await
    }
}

impl Open {
    fn counted(&self, session: ServedSession) -> Counted {
        Counted { session, id: self.id.clone(), usage: self.usage.clone() }
    }
}

type ServedSession = <Served as mysql_server::Database>::Session;

/// A client's session, whose queries are counted. What they read and write, the store counts.
pub struct Counted {
    session: ServedSession,
    id: String,
    usage: Arc<Usage>,
}

impl Counted {
    fn count(&self) {
        self.usage.add(&self.id, Used { queries: 1, ..Default::default() });
    }
}

impl mysql_server::Session for Counted {
    fn settings(&self) -> Settings {
        self.session.settings()
    }

    fn interrupt(&self) -> Interrupt {
        self.session.interrupt()
    }

    fn killed(&self) -> BoxFuture<'static, ()> {
        self.session.killed()
    }

    fn new_password(&mut self) -> Option<[u8; 32]> {
        self.session.new_password()
    }

    fn traffic(&mut self, received: u64, sent: u64) {
        self.session.traffic(received, sent)
    }

    async fn query(&mut self, sql: &[u8], sent: &Sent, multi: bool, out: &mut Results<'_>) -> Result<(), SqlError> {
        self.count();
        self.session.query(sql, sent, multi, out).await
    }

    async fn prepare(&mut self, sql: &[u8]) -> Result<Prepared, SqlError> {
        self.session.prepare(sql).await
    }

    async fn execute(&mut self, statement: u32, params: &[mysql_proto::Value<'_>], sent: &Sent, out: &mut Results<'_>) -> Result<(), SqlError> {
        self.count();
        self.session.execute(statement, params, sent, out).await
    }

    fn close(&mut self, statement: u32) {
        self.session.close(statement)
    }

    async fn use_schema(&mut self, name: &[u8]) -> Result<Vec<Change>, SqlError> {
        self.session.use_schema(name).await
    }

    async fn columns(&mut self, table: &[u8], pattern: &[u8]) -> Result<Vec<Field>, SqlError> {
        self.session.columns(table, pattern).await
    }

    async fn reset(&mut self) -> Result<(), SqlError> {
        self.session.reset().await
    }

    async fn sleep(self) -> Result<Vec<u8>, Self> {
        let Counted { session, id, usage } = self;
        session.sleep().await.map_err(|session| Counted { session, id, usage })
    }

    async fn end(self) {
        self.session.end().await
    }
}

fn unopened(e: OpenError) -> Error {
    use console::MOVING;
    match e {
        OpenError::Elsewhere(_) | OpenError::Moving => Error::Busy(MOVING.into()),
        // The catalog's answers (it was deleted just now) are the caller's; the rest is ours.
        OpenError::Failed(e) => e.downcast().unwrap_or_else(|e| match e.downcast_ref::<mysql_types::Error>() {
            Some(e) if e.code == 1053 => Error::Busy(MOVING.into()),
            // (Storage failed: the engine's log says how.)
            Some(e) if e.code == 1030 => Error::Busy(tenant_control::UNOPENED.into()),
            _ => Error::Internal(e),
        }),
    }
}

impl tenant_control::Engine for Engine {
    fn create<'a>(&'a self, tenant: &'a str, keep: Duration) -> Fut<'a, Result<()>> {
        Box::pin(async move {
            let options = Options { store: self.store.clone(), tenant: tenant.to_string(), work: self.work.clone(), directory: None, sleepers: None, room: None };
            mysql_engine::Engine::create(&options, SCHEMA, keep).await.map_err(|e| Error::Internal(e.into()))
        })
    }

    fn branch<'a>(&'a self, from: &'a str, to: &'a str, at: At, keep: Duration) -> Fut<'a, Result<()>> {
        Box::pin(async move { Ok(self.log.branch(from, to, at, keep).await?) })
    }

    fn close<'a>(&'a self, id: &'a str) -> Fut<'a, anyhow::Result<()>> {
        let (node, id) = (self.node.clone(), id.to_string());
        Box::pin(async move { Ok(tokio::spawn(async move { node.evict(&id).await }).await?) })
    }

    /// The node unloads what its lease was lost for, and its connections go on at the new owner.
    fn leave<'a>(&'a self, _: &'a str) -> Fut<'a, anyhow::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn is_open(&self, id: &str) -> bool {
        self.node.is_loaded(id)
    }

    fn room(&self, id: &str, room: Room) {
        if let Some(db) = self.opened(id, |_, db| Some(db)) {
            tell(&db, room);
        }
    }

    fn keeps(&self, id: &str, tenant: &str, keeps: Duration) {
        self.opened(id, |o, db| (o.tenant == tenant).then(|| db.keeps(keeps)));
    }

    fn size_now(&self, id: &str, tenant: &str, keeps: Duration) -> Option<SizeNow> {
        let now = stay(&self.cluster, id)?;
        let (db, was) = self.opened(id, |o, db| (o.stay == Some(now) && o.tenant == tenant).then_some((db, o.was)))?;
        let size = db.size_now() as i64;
        Some(SizeNow { size, grown: size - was, own: db.own_now(keeps).map(count) })
    }

    fn wake<'a>(&'a self, d: &'a Database) -> Fut<'a, Result<()>> {
        Box::pin(async move {
            self.node.open(&d.id).await.map(drop).map_err(|e| match unopened(e) {
                Error::Busy(why) if why == console::MOVING => Error::Elsewhere,
                e => e,
            })
        })
    }

    fn forget(&self, c: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<()> {
        users::forget(c, id)
    }

    fn tidy(&self) -> Result<()> {
        self.users.forget_old()
    }

    fn inherit(&self, from: &str, to: &str) -> Result<()> {
        self.users.inherit(from, to)
    }
}

impl crate::Engine for Engine {
    fn room_for(&self, id: &str) -> held::Room {
        held::Room::new(self.node.cfg.memory.nothing(&self.who(id)))
    }

    fn run_in<'a>(&'a self, d: &'a Database, q: Query, room: held::Room) -> Fut<'a, Result<(Answer, held::Room)>> {
        Box::pin(async move {
            let opening = tokio::time::timeout(console::TIME, self.node.open(&d.id));
            let db = match opening.await {
                Ok(db) => db.map_err(unopened)?,
                Err(_) if self.node.engine.catalog.is_restoring(&d.id).await => return Err(Error::Busy("the database is being restored; try again in a few seconds".into())),
                Err(_) => return Err(Error::Busy("opening the database takes longer than usual; try again".into())),
            };
            let places = if q.own { &db.own_queries } else { &db.queries };
            let place = places.clone().try_acquire_owned().map_err(|_| Error::Busy("as many queries of this database are at work as it may have at a time; try again".into()))?;
            db.usage.add(&d.id, Used { queries: q.statements.len() as i64, ..Default::default() });
            let runs = self.node.cfg.cores.runs(&self.who(&d.id));
            runs.tell(&db.works);
            // Should its database move, it has as long as clients' statements do.
            let db = Arc::new(db);
            let over = {
                let db = db.clone();
                async move { db.over().await }
            };
            console::run(db.served.0.clone(), runs, q, room, (db, place), over).await
        })
    }

    fn end_user<'a>(&'a self, login: &'a Login) -> Fut<'a, ()> {
        Box::pin(async move { self.node.disconnect_account(&login.db, &login.user, login.account) })
    }

    fn users_changed<'a>(&'a self, id: &'a str) -> Fut<'a, ()> {
        Box::pin(async move {
            // (One that isn't loaded reads them when it is.)
            if self.node.is_loaded(id)
                && let Ok(db) = self.node.open(id).await
            {
                db.served.0.users_changed();
            }
        })
    }

    fn info(&self) -> Value {
        json!({
            "mysql_version": self.node.cfg.version,
            "limits": { "max_answer_bytes": console::ANSWER_BYTES, "max_statement_ms": console::TIME.as_millis() as u64, "max_connections": MAX_CONNECTIONS },
        })
    }
}
