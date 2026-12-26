//! The databases in use on this node: mysql-server's connections and the console's queries, both on
//! mysql-engine. A database is opened by its first use and let go a few seconds after its last.

use crate::users::{self, Access, Users};
use crate::{SCHEMA, console};
use crate::sql::{Answer, Query};
use budget::Who;
use futures::future::BoxFuture;
use kv_store::Store;
use mysql_engine::{Options, Verifier, Work};
use mysql_proto::auth::Secret;
use mysql_proto::response::Change;
use mysql_server::engine::Interrupt;
use mysql_server::{Account, Config, Connections, Field, Node, OpenError, Prepared, Results, Served, Settings, SqlError, Start};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tenant_control::{Catalog, Database, Error, Fut, Payer, Result, Usage, Used, count};
use tenant_log::{At, Log};

/// A database's connections on one node.
const MAX_CONNECTIONS: u32 = 1000;

pub struct Engine {
    log: Arc<Log>,
    store: Arc<Store>,
    work: Arc<Work>,
    pub node: Arc<Node<Stored>>,
    users: Users,
    pays: Pays,
}

/// How a database's payer is found, once there is a [`Control`](tenant_control::Control).
type Pays = Arc<OnceLock<Box<dyn Fn(&str) -> Payer + Send + Sync>>>;

impl Engine {
    /// `work` is what all statements of the node sort and keep rows in; `cfg` says where clients connect and what they are told; `usage` counts what databases did.
    pub fn start(log: Arc<Log>, store: Arc<Store>, work: Arc<Work>, cfg: Config, catalog: Catalog, usage: Arc<Usage>, users: Users) -> Arc<Self> {
        let stored = Stored { log: log.clone(), store: store.clone(), work: work.clone(), catalog, usage };
        let pays = Pays::default();
        Arc::new(Self { log, store, work, node: Node::new(cfg, Arc::new(Logins { users: users.clone(), pays: pays.clone() }), stored), users, pays })
    }

    /// Whose part of the node's memory a database's connections and statements take. Set once.
    pub fn paid_by(&self, f: impl Fn(&str) -> Payer + Send + Sync + 'static) {
        let _ = self.pays.set(Box::new(f));
    }
}

/// Who may connect: the control plane's users.
struct Logins {
    users: Users,
    pays: Pays,
}

impl mysql_server::Catalog for Logins {
    fn lookup<'a>(&'a self, db: &'a str, user: &'a str) -> BoxFuture<'a, anyhow::Result<Option<Account>>> {
        Box::pin(async move {
            // (Those made in SQL need mysql-server to choose by the client's address, and to say who it is.)
            let (Some((_, records)), Some(access)) = (self.users.records(db, user)?, self.users.access_of(db, user)?) else { return Ok(None) };
            let Some(Verifier::Is(sha2)) = records.iter().find(|r| r.host == "%" && !r.locked).map(|r| r.verifier) else { return Ok(None) };
            let who = self.pays.get().map(|f| f(db)).map(|p| Who::new(&p.account, db).with_percent(p.percent));
            Ok(Some(Account { secret: Secret { sha2, sha1: None }, read_only: access != Access::Full, who, max_connections: MAX_CONNECTIONS }))
        })
    }
}

/// Opens databases where the catalog says their data is.
pub struct Stored {
    log: Arc<Log>,
    store: Arc<Store>,
    work: Arc<Work>,
    catalog: Catalog,
    usage: Arc<Usage>,
}

impl mysql_server::Engine for Stored {
    type Database = Open;

    async fn open(&self, id: &str, connections: Arc<Connections>) -> anyhow::Result<Open> {
        let tenant = self.catalog.live(id)?.tenant;
        let served = Served::open(self.store.clone(), self.work.clone(), tenant.clone(), connections).await?;
        let (usage, of) = (self.usage.clone(), id.to_string());
        let changed: Arc<AtomicBool> = Arc::default();
        let told = changed.clone();
        served.0.meter(move |u| {
            told.fetch_or(u.commits > 0, Relaxed);
            usage.add(&of, Used { rows_read: count(u.rows_read), rows_written: count(u.rows_written), commits: count(u.commits), ..Default::default() });
        });
        self.usage.add(id, Used { wakes: 1, ..Default::default() });
        Ok(Open { served, id: id.to_string(), tenant, log: self.log.clone(), usage: self.usage.clone(), changed })
    }
}

/// An open database.
pub struct Open {
    served: Served,
    id: String,
    tenant: String,
    log: Arc<Log>,
    usage: Arc<Usage>,
    /// Something was committed since it was opened: what it stores is worth asking about.
    changed: Arc<AtomicBool>,
}

impl mysql_server::Database for Open {
    type Session = Counted;

    async fn start(&self, start: Start<'_>) -> Result<Counted, SqlError> {
        Ok(self.counted(self.served.start(start).await?))
    }

    async fn wake(&self, start: Start<'_>, state: &[u8]) -> Result<Counted, SqlError> {
        Ok(self.counted(self.served.wake(start, state).await?))
    }

    async fn close(&self) -> anyhow::Result<()> {
        self.served.close().await?;
        // What it needs, its history too, and what of that no branch shares. (It costs requests, which a
        // wake that only read isn't worth.)
        if self.changed.load(Relaxed)
            && let Ok((own, all)) = self.log.stored_bytes(&self.tenant).await {
            self.usage.add(&self.id, Used { size_bytes: Some(all as i64), stored_bytes: Some(own as i64), ..Default::default() });
        }
        Ok(())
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

    async fn query(&mut self, sql: &[u8], multi: bool, out: &mut Results<'_>) -> Result<(), SqlError> {
        self.count();
        self.session.query(sql, multi, out).await
    }

    async fn prepare(&mut self, sql: &[u8]) -> Result<Prepared, SqlError> {
        self.session.prepare(sql).await
    }

    async fn execute(&mut self, statement: u32, params: &[mysql_proto::Value<'_>], out: &mut Results<'_>) -> Result<(), SqlError> {
        self.count();
        self.session.execute(statement, params, out).await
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
    const MOVING: &str = "the database is moving to another node; try again";
    match e {
        OpenError::Elsewhere(_) | OpenError::Moving => Error::Busy(MOVING.into()),
        // The catalog's answers (it was deleted just now) are the caller's; the rest is ours.
        OpenError::Failed(e) => e.downcast().unwrap_or_else(|e| match e.downcast_ref::<mysql_types::Error>() {
            Some(e) if e.code == 1053 => Error::Busy(MOVING.into()),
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

    /// Its sleeping connections stay where its lease is: closing a user's connections reaches them.
    fn in_use(&self, id: &str) -> bool {
        self.node.is_loaded(id) || self.node.connections(id) > 0
    }

    fn wake<'a>(&'a self, d: &'a Database) -> Fut<'a, Result<()>> {
        Box::pin(async move { self.node.open(&d.id).await.map(drop).map_err(unopened) })
    }

    fn forget(&self, c: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<()> {
        users::forget(c, id)
    }

    fn inherit(&self, from: &str, to: &str) -> Result<()> {
        self.users.inherit(from, to)
    }
}

impl crate::Engine for Engine {
    fn run<'a>(&'a self, d: &'a Database, q: Query) -> Fut<'a, Result<Answer>> {
        Box::pin(async move {
            let opening = tokio::time::timeout(console::TIME, self.node.open(&d.id));
            let db = opening.await.map_err(|_| Error::Busy("opening the database takes longer than usual; try again".into()))?.map_err(unopened)?;
            db.usage.add(&d.id, Used { queries: q.statements.len() as i64, ..Default::default() });
            // Its lease moves: what runs has as long as clients' statements do.
            let leaving = async {
                db.leaving().await;
                tokio::time::sleep(self.node.cfg.grace).await;
            };
            tokio::select! {
                r = console::run(&db.served.0, q) => r,
                () = leaving => Err(unopened(OpenError::Moving)),
            }
        })
    }

    fn end_user<'a>(&'a self, id: &'a str, user: &'a str) -> Fut<'a, ()> {
        Box::pin(async move { self.node.disconnect(id, Some(user)) })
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
