//! A node: which databases are loaded here, for as long as somebody needs them.

use crate::engine::{Database, Engine};
use crate::io::Io;
use crate::peers::{ByDatabase, Why};
use futures::StreamExt;
use futures::future::BoxFuture;
use mysql_proto::auth::Secret;
use parking_lot::Mutex;
use roll_crypto::legacy::{OaepSha1Key, Protects};
use std::collections::HashMap;
use std::net::IpAddr;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{OnceCell, Semaphore, SemaphorePermit};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

pub struct Config {
    /// What clients are told; many decide by it what they may ask.
    pub version: String,
    /// What follows a database's id in its host name (`mysql.eu.example.com`).
    pub domain: Option<String>,
    /// The database of clients that name none: a server for just one.
    pub default_database: Option<String>,
    pub require_tls: bool,
    /// A session with nothing open sleeps after this long without a command.
    pub sleep_after: Duration,
    /// A database unloads this long after its last session went to sleep.
    pub unload_after: Duration,
    /// For everything up to the password.
    pub handshake_timeout: Duration,
    /// Clients logging in at once; more are turned away.
    pub max_handshakes: usize,
    /// Of those, from one address: nobody alone can keep everybody else out.
    pub max_handshakes_each: usize,
    /// How long statements and transactions may go on when their database moves to another node or
    /// this one stops.
    pub grace: Duration,
    /// Idle connections of a stopping node close over this long, so that not all come back at once.
    pub spread: Duration,
    /// The rows one database's open cursors may hold on this node's disk.
    pub cursor_bytes: u64,
    /// What the sleeping sessions of one database may hold in this node's memory (variables, prepared
    /// statements); the connection of one that goes over it closes.
    pub asleep_bytes: u64,
    /// Where cursors' files go (they have no name, and end with the process).
    pub scratch: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            version: "8.4.13".into(),
            domain: None,
            default_database: None,
            require_tls: false,
            sleep_after: Duration::from_secs(10),
            unload_after: Duration::from_secs(5),
            handshake_timeout: Duration::from_secs(10),
            max_handshakes: 1024,
            max_handshakes_each: 256,
            grace: Duration::from_secs(10),
            spread: Duration::from_secs(2),
            cursor_bytes: 1 << 30,
            asleep_bytes: 64 << 20,
            scratch: std::env::temp_dir(),
        }
    }
}

/// A database's user, as the control plane keeps it.
#[derive(Clone, Debug)]
pub struct Account {
    pub secret: Secret,
    pub read_only: bool,
    /// Connections its database may have on one node.
    pub max_connections: u32,
}

/// The control plane's users.
pub trait Catalog: Send + Sync + 'static {
    /// `user` of the database `db`; `None` when there is no such database, no such user, or the
    /// database is deleted. Asked at every login and every time a session wakes: never cached.
    fn lookup<'a>(&'a self, db: &'a str, user: &'a str) -> BoxFuture<'a, anyhow::Result<Option<Account>>>;
}

/// Which node serves a database: roll's cluster layer in a fleet (`mysql-control`). A node without
/// one serves every database it is asked for.
pub trait Owner: Send + Sync + 'static {
    /// Hold `db` on this node for as long as the tenure lives, waiting out a move in progress.
    fn claim<'a>(&'a self, db: &'a str) -> BoxFuture<'a, Result<Box<dyn Tenure>, Refused>>;
}

/// Why a database isn't served here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Another node serves it.
    Elsewhere(String),
    /// It is still moving between nodes after waiting a lease's length.
    Moving,
}

/// A database's stay on this node.
pub trait Tenure: Send + Sync + 'static {
    /// Resolves when the database must leave this node.
    fn ending(&self) -> BoxFuture<'static, ()>;
}

/// Why a database couldn't be opened.
#[derive(Debug)]
pub enum OpenError {
    Elsewhere(String),
    Moving,
    Failed(anyhow::Error),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::Elsewhere(node) => write!(f, "the database is served by node {node}"),
            OpenError::Moving => f.write_str("the database is moving between nodes: try again"),
            OpenError::Failed(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for OpenError {}

/// A loaded database, held: it stays loaded until every lease on it is dropped.
pub struct Lease<E: Engine> {
    node: Arc<Node<E>>,
    slot: Arc<Slot<E>>,
    db: Arc<E::Database>,
    leaving: CancellationToken,
}

impl<E: Engine> Deref for Lease<E> {
    type Target = E::Database;
    fn deref(&self) -> &E::Database {
        &self.db
    }
}

impl<E: Engine> Lease<E> {
    /// Resolves when the database is about to leave this node.
    pub async fn leaving(&self) {
        self.leaving.cancelled().await
    }
}

impl<E: Engine> Drop for Lease<E> {
    fn drop(&mut self) {
        if self.slot.uses.fetch_sub(1, Ordering::SeqCst) > 1 {
            return;
        }
        *self.slot.released.lock() = Instant::now();
        let (node, slot) = (self.node.clone(), self.slot.clone());
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let idle = node.cfg.unload_after;
                tokio::time::sleep(idle).await;
                if slot.released.lock().elapsed() >= idle {
                    node.close(&slot, Close::IfUnused).await;
                }
            });
        }
    }
}

struct Slot<E: Engine> {
    id: String,
    /// Held while the database loads and closes.
    state: tokio::sync::Mutex<State<E>>,
    uses: AtomicUsize,
    released: Mutex<Instant>,
}

enum State<E: Engine> {
    New,
    Open {
        db: Arc<E::Database>,
        tenure: Option<Box<dyn Tenure>>,
        /// It is on its way to another node: nobody new uses it here.
        leaving: CancellationToken,
        /// Ends whoever watches over it.
        closed: CancellationToken,
    },
    /// Not this slot any more: the next opening makes one.
    Over,
}

#[derive(Clone, Copy, PartialEq)]
enum Close {
    IfUnused,
    /// Whoever still uses it loses it.
    Now,
    /// Another node has it already: there is nothing left to write.
    Lost,
}

pub struct Node<E: Engine> {
    pub cfg: Config,
    pub engine: E,
    pub(crate) catalog: Arc<dyn Catalog>,
    owner: OnceLock<Arc<dyn Owner>>,
    loaded: Mutex<HashMap<String, Arc<Slot<E>>>>,
    pub(crate) peers: Arc<ByDatabase>,
    handshakes: Semaphore,
    /// How many of them each address has.
    handshakes_from: Mutex<HashMap<IpAddr, usize>>,
    pub(crate) hashing: Semaphore,
    rsa: OnceCell<OaepSha1Key>,
    /// The node is stopping.
    pub(crate) stopping: CancellationToken,
    pub(crate) started: Instant,
    pub(crate) questions: AtomicU64,
}

impl<E: Engine> Node<E> {
    pub fn new(cfg: Config, catalog: Arc<dyn Catalog>, engine: E) -> Arc<Node<E>> {
        Arc::new(Node {
            handshakes: Semaphore::new(cfg.max_handshakes),
            handshakes_from: Mutex::default(),
            hashing: Semaphore::new(4),
            cfg,
            engine,
            catalog,
            owner: OnceLock::new(),
            loaded: Mutex::default(),
            peers: Arc::default(),
            rsa: OnceCell::new(),
            stopping: CancellationToken::new(),
            started: Instant::now(),
            questions: AtomicU64::new(0),
        })
    }

    /// Serve databases only while `owner` says they are this node's (a cluster). Set once, before
    /// the first connection.
    pub fn set_owner(&self, owner: Arc<dyn Owner>) {
        let _ = self.owner.set(owner);
    }

    /// Hold the database `id` open, loading it if it isn't.
    pub async fn open(self: &Arc<Self>, id: &str) -> Result<Lease<E>, OpenError> {
        loop {
            if self.stopping.is_cancelled() {
                return Err(OpenError::Moving);
            }
            let slot = self.loaded.lock().entry(id.to_string()).or_insert_with(|| Arc::new(Slot { id: id.to_string(), state: tokio::sync::Mutex::new(State::New), uses: AtomicUsize::new(0), released: Mutex::new(Instant::now()) })).clone();
            let state = slot.state.lock().await;
            match &*state {
                State::Open { db, leaving, .. } if !leaving.is_cancelled() => return Ok(self.lease(&slot, db, leaving)),
                State::Open { .. } => {
                    // Moving away. Once it is gone, ask where it is now.
                    drop(state);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                State::Over => {}
                State::New => {
                    // On a task of its own: a caller that gives up leaves nothing half loaded.
                    let (node, slot) = (self.clone(), slot.clone());
                    drop(state);
                    let opened = tokio::spawn(async move { node.load(&slot).await }).await;
                    match opened {
                        Ok(Ok(Some(lease))) => return Ok(lease),
                        Ok(Ok(None)) => {}
                        Ok(Err(e)) => return Err(e),
                        Err(e) => return Err(OpenError::Failed(e.into())),
                    }
                }
            }
        }
    }

    fn lease(self: &Arc<Self>, slot: &Arc<Slot<E>>, db: &Arc<E::Database>, leaving: &CancellationToken) -> Lease<E> {
        slot.uses.fetch_add(1, Ordering::SeqCst);
        Lease { node: self.clone(), slot: slot.clone(), db: db.clone(), leaving: leaving.clone() }
    }

    /// Load the database of a new slot. `None`: somebody else did, or the slot is over.
    async fn load(self: &Arc<Self>, slot: &Arc<Slot<E>>) -> Result<Option<Lease<E>>, OpenError> {
        let mut state = slot.state.lock().await;
        if !matches!(*state, State::New) {
            return Ok(None);
        }
        let began = Instant::now();
        let opened = async {
            let tenure = match self.owner.get() {
                Some(o) => Some(o.claim(&slot.id).await.map_err(|e| match e {
                    Refused::Elsewhere(node) => OpenError::Elsewhere(node),
                    Refused::Moving => OpenError::Moving,
                })?),
                None => None,
            };
            let db = self.engine.open(&slot.id, self.peers.of(&slot.id)).await.map_err(OpenError::Failed)?;
            Ok((Arc::new(db), tenure))
        }
        .await;
        let (db, tenure) = match opened {
            Ok(o) => o,
            Err(e) => {
                *state = State::Over;
                self.forget(slot);
                return Err(e);
            }
        };
        tracing::info!(db = slot.id, ms = began.elapsed().as_millis() as u64, "mysql: database loaded");
        let (leaving, closed) = (CancellationToken::new(), CancellationToken::new());
        let ending = tenure.as_ref().map(|t| t.ending());
        let lease = self.lease(slot, &db, &leaving);
        let (node, watched, watching, done) = (self.clone(), slot.clone(), Arc::downgrade(&db), closed.clone());
        *state = State::Open { db, tenure, leaving: leaving.clone(), closed };
        tokio::spawn(async move {
            let Some(db) = watching.upgrade() else { return };
            let ending = async {
                match ending {
                    Some(e) => e.await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = done.cancelled() => {}
                _ = ending => {
                    drop(db);
                    node.move_away(&watched, leaving).await
                }
                _ = db.lost() => {
                    tracing::warn!(db = watched.id, "mysql: another node took the database over");
                    leaving.cancel();
                    node.disconnect_awake(&watched.id, Why::Shutdown);
                    node.close(&watched, Close::Lost).await;
                }
            }
        });
        Ok(Some(lease))
    }

    fn forget(&self, slot: &Arc<Slot<E>>) {
        let mut loaded = self.loaded.lock();
        if loaded.get(&slot.id).is_some_and(|s| Arc::ptr_eq(s, slot)) {
            loaded.remove(&slot.id);
        }
    }

    /// Unload a database: what it holds goes to storage, then its tenure ends.
    async fn close(&self, slot: &Arc<Slot<E>>, how: Close) -> bool {
        let mut state = slot.state.lock().await;
        if how == Close::IfUnused && slot.uses.load(Ordering::SeqCst) > 0 {
            return false;
        }
        if !matches!(*state, State::Open { .. }) {
            return false;
        }
        let State::Open { db, tenure, closed, .. } = std::mem::replace(&mut *state, State::Over) else { return false };
        closed.cancel();
        if how != Close::Lost
            && let Err(e) = db.close().await
        {
            // What it acknowledged is in the log: the next to open it reads it there.
            tracing::warn!(db = slot.id, error = %e, "mysql: the database didn't close cleanly");
        }
        drop(db);
        self.forget(slot);
        drop(tenure);
        tracing::info!(db = slot.id, "mysql: database unloaded");
        true
    }

    /// The database goes to another node: its sessions sleep (they wake there), what is open may
    /// end within `grace`, and the rest is closed.
    async fn move_away(&self, slot: &Arc<Slot<E>>, leaving: CancellationToken) {
        leaving.cancel();
        if !unused(slot, self.cfg.grace).await {
            self.disconnect_awake(&slot.id, Why::Shutdown);
            unused(slot, Duration::from_secs(5)).await;
        }
        self.close(slot, Close::Now).await;
    }

    /// Close the connections that hold a database open; those asleep stay.
    fn disconnect_awake(&self, id: &str, why: Why) {
        if let Some(c) = self.peers.get(id) {
            c.shut(None, true, why);
        }
    }

    /// Close every connection of a database, or of one of its users (deleted, say).
    pub fn disconnect(&self, id: &str, user: Option<&str>) {
        if let Some(c) = self.peers.get(id) {
            c.shut(user, false, Why::Killed);
        }
    }

    /// Unload a database and close its connections: it is about to be deleted or restored.
    pub async fn evict(&self, id: &str) {
        self.disconnect(id, None);
        let Some(slot) = self.loaded.lock().get(id).cloned() else { return };
        unused(&slot, Duration::from_secs(5)).await;
        self.close(&slot, Close::Now).await;
    }

    /// The node stops: idle connections close, statements and transactions get `grace`, and every
    /// database is unloaded.
    pub async fn shutdown(&self) {
        self.stopping.cancel();
        let until = Instant::now() + self.cfg.grace.max(self.cfg.spread);
        while self.peers.connections() > 0 && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        for c in self.peers.all() {
            c.shut(None, false, Why::Shutdown);
        }
        let slots: Vec<_> = self.loaded.lock().values().cloned().collect();
        futures::stream::iter(slots)
            .for_each_concurrent(32, |slot| async move {
                unused(&slot, Duration::from_secs(5)).await;
                self.close(&slot, Close::Now).await;
            })
            .await;
    }

    /// Whether the database is loaded here.
    pub fn is_loaded(&self, id: &str) -> bool {
        self.loaded.lock().contains_key(id)
    }

    pub fn loaded(&self) -> usize {
        self.loaded.lock().len()
    }

    /// The database's connections on this node.
    pub fn connections(&self, id: &str) -> usize {
        self.peers.get(id).map_or(0, |c| c.count())
    }

    /// A place among the clients logging in, until it is dropped; `None` if there is none left.
    pub(crate) fn handshake(&self, from: IpAddr) -> Option<Handshake<'_>> {
        let _place = self.handshakes.try_acquire().ok()?;
        let mut each = self.handshakes_from.lock();
        let n = each.entry(from).or_default();
        if *n >= self.cfg.max_handshakes_each {
            return None;
        }
        *n += 1;
        Some(Handshake { _place, from, each: &self.handshakes_from })
    }

    /// The key clients without TLS send their password under; made when the first one asks.
    pub(crate) async fn rsa_key(&self) -> anyhow::Result<&OaepSha1Key> {
        self.rsa
            .get_or_try_init(|| async { tokio::task::spawn_blocking(|| OaepSha1Key::generate(Protects::MysqlRsa)).await?.map_err(anyhow::Error::msg) })
            .await
    }

    /// Accept connections on `listener` for good, each served here: a node on its own. In a
    /// cluster the control plane goes between [`Node::accept`] and [`Node::serve`].
    pub async fn serve_listener(self: Arc<Self>, listener: tokio::net::TcpListener, tls: Option<TlsAcceptor>) -> std::io::Result<()> {
        loop {
            let (socket, peer) = tokio::select! {
                a = listener.accept() => match a {
                    Ok(a) => a,
                    Err(e) => {
                        // Out of file descriptors, most likely.
                        tracing::warn!(error = %e, "mysql: accept failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                },
                _ = self.stopping.cancelled() => return Ok(()),
            };
            let _ = socket.set_nodelay(true);
            let (node, tls) = (self.clone(), tls.clone());
            tokio::spawn(async move {
                let io: Io = Box::new(socket);
                if let Some((io, resume)) = node.accept(io, peer, tls.as_ref()).await {
                    node.serve(io, resume).await;
                }
            });
        }
    }
}

pub(crate) struct Handshake<'n> {
    _place: SemaphorePermit<'n>,
    from: IpAddr,
    each: &'n Mutex<HashMap<IpAddr, usize>>,
}

impl Drop for Handshake<'_> {
    fn drop(&mut self) {
        let mut each = self.each.lock();
        if let Some(n) = each.get_mut(&self.from) {
            *n -= 1;
            if *n == 0 {
                each.remove(&self.from);
            }
        }
    }
}

async fn unused<E: Engine>(slot: &Slot<E>, within: Duration) -> bool {
    let until = Instant::now() + within;
    while slot.uses.load(Ordering::SeqCst) > 0 {
        if Instant::now() > until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

/// A TLS acceptor from a PEM certificate chain and its key.
pub fn tls_acceptor(cert_pem: &[u8], key_pem: &[u8]) -> anyhow::Result<TlsAcceptor> {
    use tokio_rustls::rustls::pki_types::pem::PemObject;
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let certs = CertificateDer::pem_slice_iter(cert_pem).collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_slice(key_pem)?;
    let provider = roll_tls::provider(tokio_rustls::rustls::crypto::ring::default_provider);
    let config = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions()?.with_no_client_auth().with_single_cert(certs, key)?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}
