//! A server with two databases in memory and three tokens.
#![allow(dead_code)]

#[path = "../../../sqlite-worker/tests/common/mod.rs"]
pub mod storage;

use sqlite_server::*;
use sqlite_worker::store::Db as Store;
use storage::bucket::Bucket;
use sqlite_worker::{Awake, Db, Pool, Program, Who};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

pub struct Node {
    pub pool: Arc<Pool>,
    pub bucket: Arc<Bucket>,
    pub a: Arc<One>,
    pub b: Arc<One>,
    /// Requests asked about, and a token that was revoked.
    pub asked: AtomicUsize,
    pub revoked: parking_lot::Mutex<Option<String>>,
    pub intake: std::sync::OnceLock<Arc<Intake>>,
    pub server: std::sync::OnceLock<Arc<Server>>,
}

/// A database, which goes to sleep as sqlite-control makes it.
pub struct One {
    id: &'static str,
    pub store: Store,
    pool: Arc<Pool>,
    open: Arc<tokio::sync::Mutex<Option<Arc<Db>>>>,
    pub read: Arc<AtomicU64>,
    pub written: Arc<AtomicU64>,
    /// Working time, in microseconds.
    pub worked: Arc<AtomicU64>,
    /// The number of the lease that this node has.
    pub lease: std::sync::atomic::AtomicI64,
}

impl One {
    pub async fn awake(&self) -> bool {
        self.open.lock().await.is_some()
    }
}

#[async_trait::async_trait]
impl Database for One {
    fn id(&self) -> &str {
        self.id
    }

    fn lease(&self) -> Option<i64> {
        Some(self.lease.load(Relaxed)).filter(|n| *n > 0)
    }

    async fn open(&self) -> Result<Awake, Refused> {
        let mut open = self.open.lock().await;
        if let Some(db) = &*open {
            return Ok(db.awake()?);
        }
        let (read, written, worked) = (self.read.clone(), self.written.clone(), self.worked.clone());
        let meter = move |u: sqlite_worker::Used| {
            read.fetch_add(u.rows_read, Relaxed);
            written.fetch_add(u.rows_written, Relaxed);
            worked.fetch_add(u.work_us, Relaxed);
        };
        let db = Db::open_of(&self.pool, Who::new(self.id, self.id), self.store.clone(), meter)?;
        *open = Some(db.clone());
        let awake = db.awake()?;
        let (slot, it) = (self.open.clone(), db.clone());
        tokio::spawn(async move {
            loop {
                it.idle(Duration::from_millis(300)).await;
                let mut open = slot.lock().await;
                if it.try_close() {
                    *open = None;
                    return;
                }
            }
        });
        Ok(awake)
    }
}

#[async_trait::async_trait]
impl Databases for Node {
    async fn find(&self, _: Option<&str>, token: Option<&str>) -> Result<Caller, Refused> {
        self.asked.fetch_add(1, Relaxed);
        if token.is_some() && token == self.revoked.lock().as_deref() {
            return Err(Refused::unauthorized());
        }
        match token {
            Some("full") => Ok(Caller { database: self.a.clone(), read_only: false }),
            Some("reader") => Ok(Caller { database: self.a.clone(), read_only: true }),
            Some("other") => Ok(Caller { database: self.b.clone(), read_only: false }),
            _ => Err(Refused::unauthorized()),
        }
    }
}

pub async fn start(change: impl FnOnce(&mut Config)) -> (Arc<Node>, SocketAddr) {
    let mut worker = sqlite_worker::Config::new(Program::test());
    worker.warm = Duration::ZERO;
    worker.settle = Duration::from_millis(1500);
    let pool = Pool::new(worker);
    let bucket = storage::new_bucket(Duration::from_millis(3));
    let store = storage::node(&bucket).await;
    let (first, second) = (storage::create(&store, "sqlite/a").await, storage::create(&store, "sqlite/b").await);
    let one = |id, store| Arc::new(One { id, store, pool: pool.clone(), open: Arc::default(), read: Arc::default(), written: Arc::default(), worked: Arc::default(), lease: 1.into() });
    let node = Arc::new(Node { a: one("a", first), b: one("b", second), bucket, pool: pool.clone(), asked: AtomicUsize::new(0), revoked: Default::default(), intake: Default::default(), server: Default::default() });
    let mut cfg = Config::default();
    change(&mut cfg);
    let server = Server::new(node.clone(), &pool, cfg);
    let _ = (node.intake.set(server.intake().clone()), node.server.set(server.clone()));
    let router = server.router();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    (node, at)
}
