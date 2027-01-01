//! A node: which databases are loaded here, for as long as somebody needs them.

use crate::engine::{Database, Engine};
use crate::logins::Logins;
use crate::peers::{Budgets, ByDatabase, Why, shrink};
use crate::resume::{Rest, Resume};
use crate::scratch::{BLOCK, Scratch};
use crate::socket::Socket;
use crate::together::{MOST, Together};
use budget::cores::Cores;
use budget::{Budget, Share, Who};
use futures::StreamExt;
use futures::future::BoxFuture;
use mysql_engine::{Before, LoginRecord, Verifier};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::IpAddr;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

/// A move that holds clients up for longer is in the node's log.
const A_PAUSE: Duration = Duration::from_millis(100);

/// So many databases leave this node at the same time, when all have to. The others go on serving their clients until it's their turn:
/// if all stopped at once, each one's clients would wait until nearly all are written out.
const LEAVE_AT_ONCE: usize = 8;
/// One with more to write than this, or that nobody is connected to, doesn't take a place from those. They go one after the other.
const MUCH: usize = 1 << 20;
/// So often one that waits looks whether its database is another node's by now: nobody tells that.
const LOOK_AFTER: Duration = Duration::from_millis(100);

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
    /// How often a database that is in use without a break is asked whether it still is where it was opened
    /// ([`Engine::is_current`]), and who pays for it. Others are when somebody opens them.
    pub look_again: Duration,
    /// How long a large command waits for its turn among its database's, before it's read.
    pub turn: Duration,
    /// The longest a connection whose session can't sleep may stay without a command, whatever its
    /// `wait_timeout` says (Rails asks for 25 days): it holds a lock, and with it the database loaded.
    pub max_wait: Duration,
    /// For everything up to the password.
    pub handshake_timeout: Duration,
    /// So long a client waits for a database that is being restored before it's told: many give up by themselves after ten seconds.
    pub restoring_after: Duration,
    /// Clients logging in at once; when one more comes, the oldest is turned away.
    pub max_handshakes: usize,
    /// Of those, from one network (an IPv4 address, an IPv6 /64); its others wait for their turn.
    pub max_handshakes_each: usize,
    /// How long statements and transactions may go on when their database moves to another node or
    /// this one stops. (A move keeps the database's other clients waiting for a third of it at most.)
    pub grace: Duration,
    /// And how long of that a client may say nothing inside its transaction: a move waits for it.
    pub idle_grace: Duration,
    /// Idle connections of a stopping node close over this long, so that not all come back at once.
    pub spread: Duration,
    /// Bytes of the node's memory for whatever clients can make it hold: commands until their statement
    /// is over and what the engine works with for them, parameters sent ahead, rows on their way, and
    /// what awake sessions keep (variables, prepared statements, locks' names). It may be one that
    /// others count in too: roll sqlite, say.
    pub memory: Arc<Budget>,
    /// Who computes when many want to: the node's cores.
    pub cores: Arc<Cores>,
    /// Bytes of the node's memory for sleeping sessions; the connection of one that finds no room closes.
    pub asleep: Share,
    /// Bytes of the node's disk for open cursors' rows.
    pub cursors: Share,
    /// Connections, awake or asleep. (Besides, a database and an account have limits of their own.)
    pub connections: Share,
    /// Where the file they are in goes (it has no name, and ends with the process).
    pub scratch: PathBuf,
}

const MB: usize = 1 << 20;
/// So long a database that nobody uses may go on with what it's at ([`Database::is_at_work`]).
const AT_WORK: Duration = Duration::from_secs(90);

impl Default for Config {
    fn default() -> Self {
        Config {
            version: "8.4.13".into(),
            domain: None,
            default_database: None,
            require_tls: false,
            sleep_after: Duration::from_secs(10),
            unload_after: Duration::from_secs(5),
            look_again: Duration::from_secs(30),
            turn: Duration::from_secs(10),
            max_wait: Duration::from_secs(86_400),
            handshake_timeout: Duration::from_secs(10),
            restoring_after: Duration::from_secs(8),
            max_handshakes: 1024,
            max_handshakes_each: 64,
            grace: Duration::from_secs(10),
            idle_grace: Duration::from_secs(3),
            spread: Duration::from_secs(2),
            memory: Budget::new(Share { node: 2048 * MB, owner: 256 * MB, database: 192 * MB }),
            cores: Cores::of_machine(),
            asleep: Share { node: 512 * MB, owner: 64 * MB, database: 32 * MB },
            cursors: Share { node: 8192 * MB, owner: 1024 * MB, database: 1024 * MB },
            connections: Share { node: 50_000, owner: 5000, database: 5000 },
            scratch: std::env::temp_dir(),
        }
    }
}

/// What the control plane knows of a user's name in a database.
#[derive(Clone, Debug, Default)]
pub struct Known {
    /// The accounts of that name, one a host: the API's user (at `%`), and those made in SQL. Empty when
    /// there is no such user, no such database, or it is deleted.
    pub logins: Vec<LoginRecord>,
    /// Connections the database may have on one node.
    pub max_connections: u32,
}

/// The one of them that a client logs in as.
pub(crate) struct Account {
    pub host: String,
    pub id: u64,
    pub verifier: [u8; 32],
    pub before: Option<Before>,
    /// Connections it may have itself; 0: as many as the database.
    pub most: u32,
    pub who: Option<Who>,
    pub max_connections: u32,
    /// The API made it.
    pub owners: bool,
}

impl Known {
    /// Whom a client from this address logs in as. `None`: nobody, which a client is told as if its
    /// password were wrong.
    pub(crate) fn account(&self, from: IpAddr, tls: bool) -> Option<Account> {
        let l = LoginRecord::choose(&self.logins, from)?;
        let Verifier::Is(verifier) = l.verifier else { return None };
        if l.locked || l.require_tls && !tls {
            return None;
        }
        // The last hundredth of them is for the API's users: whoever else takes all there are doesn't keep the owner out.
        let kept = if l.owners { 0 } else { self.max_connections / 100 };
        Some(Account { host: l.host.clone(), id: l.id, verifier, before: l.before, most: l.max_connections, who: None, max_connections: self.max_connections - kept, owners: l.owners })
    }
}

/// The control plane's users.
pub trait Catalog: Send + Sync + 'static {
    /// What there is of `user` in the database `db`. Asked at every login and every time a session wakes:
    /// never cached.
    fn lookup<'a>(&'a self, db: &'a str, user: &'a str) -> BoxFuture<'a, anyhow::Result<Known>>;

    /// The same of several, each a database and a user, in their order: all who wait are asked for together.
    fn lookups<'a>(&'a self, of: Vec<(String, String)>) -> BoxFuture<'a, anyhow::Result<Vec<Known>>> {
        Box::pin(async move {
            let mut all = Vec::with_capacity(of.len());
            for (db, user) in &of {
                all.push(self.lookup(db, user).await?);
            }
            Ok(all)
        })
    }

    /// Somebody tried the password that user `id` of `db` had before: it's still in use somewhere. Told of every such try.
    fn tried_old<'a>(&'a self, _db: &'a str, _id: u64, _before: &'a Before) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    /// The database and whoever pays for it: all of theirs share an owner's part of the node. `None`: it is
    /// its own. Asked once a password was right: a stranger costs no more than [`Catalog::lookup`].
    fn payer<'a>(&'a self, db: &'a str) -> BoxFuture<'a, Option<Who>>;
}

/// Which node serves a database: roll's cluster layer in a fleet (`mysql-control`). A node without
/// one serves every database it is asked for.
pub trait Owner: Send + Sync + 'static {
    /// Hold `db` on this node for as long as the tenure lives, waiting out a move in progress.
    fn claim<'a>(&'a self, db: &'a str) -> BoxFuture<'a, Result<Box<dyn Tenure>, Refused>>;

    /// Whether another node has `db`, or is to, as far as this one knows without asking anybody. [`Owner::claim`] says it for sure.
    fn is_elsewhere(&self, _db: &str) -> bool {
        false
    }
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

    /// Whether it is this node's still, without a break since it was claimed; also while it is being
    /// handed over. Asked before anything is sent to a client: another node may have newer commits
    /// otherwise. So it looks only at what is in memory.
    fn holds(&self) -> bool;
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
    round: Arc<Round>,
    tenure: Option<Weak<dyn Tenure>>,
}

impl<E: Engine> Deref for Lease<E> {
    type Target = E::Database;
    fn deref(&self) -> &E::Database {
        &self.db
    }
}

impl<E: Engine> Lease<E> {
    /// Resolves when whoever isn't in the middle of something should let go of the database: it is to leave
    /// this node.
    pub async fn leaving(&self) {
        self.round.leaving.cancelled().await
    }

    /// Resolves when it leaves, whatever goes on.
    pub async fn over(&self) {
        self.round.over.cancelled().await
    }

    /// Which of the database's rounds this is of.
    pub(crate) fn round(&self) -> u32 {
        self.round.number
    }

    /// The database's stay here, which is over once this can't be upgraded. `None`: nobody else serves it.
    pub(crate) fn tenure(&self) -> Option<Weak<dyn Tenure>> {
        self.tenure.clone()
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
                while slot.released.lock().elapsed() >= idle {
                    if slot.released.lock().elapsed() < idle + AT_WORK && slot.is_at_work().await {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    node.close(&slot, Close::IfUnused).await;
                    return;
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

/// Those who began to use a loaded database, until it was to leave this node: whoever holds it open holds
/// their round. When it can't leave yet, others begin another ([`Node::clear`]).
struct Round {
    /// From 1 on.
    number: u32,
    /// Nobody new uses the database here, and who can lets go of it.
    leaving: CancellationToken,
    /// And everybody else of this round too.
    over: CancellationToken,
    /// Of every round.
    all_over: CancellationToken,
}

impl Round {
    fn new(number: u32, all_over: CancellationToken) -> Arc<Round> {
        Arc::new(Round { number, leaving: CancellationToken::new(), over: all_over.child_token(), all_over })
    }
}

enum State<E: Engine> {
    New,
    Open {
        db: Arc<E::Database>,
        tenure: Option<Arc<dyn Tenure>>,
        round: Arc<Round>,
        /// Ends whoever watches over it.
        closed: CancellationToken,
    },
    /// Not this slot any more: the next opening makes one.
    Over,
}

impl<E: Engine> Slot<E> {
    /// Nobody uses it, and it's at something for those who did.
    async fn is_at_work(&self) -> bool {
        self.uses.load(Ordering::SeqCst) == 0 && matches!(&*self.state.lock().await, State::Open { db, .. } if db.is_at_work())
    }

    /// From here on nobody new uses the database, and who has nothing open lets go of it.
    async fn turn_away(&self) {
        if let State::Open { round, .. } = &*self.state.lock().await {
            round.leaving.cancel();
        }
    }

    /// Others may use it again. What is left of those who were there: they are gone once that can't be
    /// upgraded. `None`: it isn't open any more.
    async fn let_in(&self) -> Option<Weak<Round>> {
        let mut state = self.state.lock().await;
        let State::Open { round, .. } = &mut *state else { return None };
        let next = Round::new(round.number + 1, round.all_over.clone());
        Some(Arc::downgrade(&std::mem::replace(round, next)))
    }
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
    pub(crate) logins: Arc<Logins>,
    /// Users that are looked up: for those whose password nobody has checked yet, and for sessions that wake. Two lines, so that
    /// the second never stand behind the first.
    pub(crate) strangers: Arc<Together<(String, String), Known>>,
    pub(crate) customers: Arc<Together<(String, String), Known>>,
    /// Who pays for the database of a session that wakes.
    pub(crate) payers: Arc<Together<String, Option<Who>>>,
    /// Cursors' rows.
    pub(crate) disk: Arc<Scratch>,
    /// The node is stopping.
    pub(crate) stopping: CancellationToken,
    /// Places for databases that leave ([`Node::turn_to_leave`]).
    leaving: [tokio::sync::Semaphore; 2],
    /// Says which commands were slow.
    pub(crate) slow: crate::told::Slow,
    /// After too many wrong passwords.
    pub(crate) brake: Arc<crate::brake::Brake>,
    pub(crate) guessed: crate::told::Guessed,
}

impl<E: Engine> Node<E> {
    pub fn new(cfg: Config, catalog: Arc<dyn Catalog>, engine: E) -> Arc<Node<E>> {
        let users = || {
            let catalog = catalog.clone();
            move |of| -> BoxFuture<'static, anyhow::Result<Vec<Known>>> {
                let catalog = catalog.clone();
                Box::pin(async move { catalog.lookups(of).await })
            }
        };
        let pays = catalog.clone();
        Arc::new(Node {
            logins: Arc::new(Logins::new(cfg.max_handshakes, cfg.max_handshakes_each)),
            strangers: Together::new(MOST, |q| &q.0, users()),
            customers: Together::new(MOST, |q| &q.0, users()),
            // (One at a time: that can't be asked about several, and nobody is to wait for the others' answers.)
            payers: Together::new(1, |db: &String| db, move |of| {
                let pays = pays.clone();
                Box::pin(async move {
                    let mut all = Vec::with_capacity(of.len());
                    for db in &of {
                        all.push(pays.payer(db).await);
                    }
                    Ok(all)
                })
            }),
            disk: Arc::new(Scratch::new(cfg.scratch.clone())),
            peers: Arc::new(ByDatabase::new(Budgets {
                memory: cfg.memory.clone(),
                asleep: Budget::new(cfg.asleep),
                cursors: Budget::new(Share { node: cfg.cursors.node / BLOCK, owner: cfg.cursors.owner / BLOCK, database: cfg.cursors.database / BLOCK }),
                connections: Budget::of_parts(cfg.connections, budget::counts::FEW),
            })),
            cfg,
            engine,
            catalog,
            owner: OnceLock::new(),
            loaded: Mutex::default(),
            stopping: CancellationToken::new(),
            leaving: [tokio::sync::Semaphore::new(LEAVE_AT_ONCE), tokio::sync::Semaphore::new(1)],
            slow: Default::default(),
            brake: Default::default(),
            guessed: Default::default(),
        })
    }

    /// Serve databases only while `owner` says they are this node's (a cluster). Set once, before
    /// the first connection.
    pub fn set_owner(&self, owner: Arc<dyn Owner>) {
        let _ = self.owner.set(owner);
        self.peers.cluster.store(true, Ordering::Relaxed);
    }

    /// Hold the database `id` open, loading it if it isn't.
    pub async fn open(self: &Arc<Self>, id: &str) -> Result<Lease<E>, OpenError> {
        loop {
            let stopping = self.stopping.is_cancelled();
            let slot = self.loaded.lock().entry(id.to_string()).or_insert_with(|| Arc::new(Slot { id: id.to_string(), state: tokio::sync::Mutex::new(State::New), uses: AtomicUsize::new(0), released: Mutex::new(Instant::now()) })).clone();
            let state = slot.state.lock().await;
            match &*state {
                State::Open { round, .. } if stopping && !round.leaving.is_cancelled() => return Err(OpenError::Moving),
                State::Open { db, round, tenure, .. } if !round.leaving.is_cancelled() => {
                    let lease = self.lease(&slot, db, round, tenure.as_ref());
                    drop(state);
                    let Some(current) = self.still_current(id, &lease).await else { continue };
                    if current {
                        return Ok(lease);
                    }
                    // On a task of its own too: it isn't left half closed.
                    let (node, slot) = (self.clone(), slot.clone());
                    drop(lease);
                    let _ = tokio::spawn(async move { node.let_go(&slot, "its data is elsewhere now").await }).await;
                }
                State::Open { .. } => {
                    // Moving away. Once it is gone, ask where it is now; or it goes on here for a while.
                    drop(state);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                // (It is forgotten already, unless closing it panicked.)
                State::Over => {
                    drop(state);
                    self.forget(&slot);
                }
                State::New if stopping => {
                    drop(state);
                    self.forget(&slot);
                    return Err(self.next_owner(id).await);
                }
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

    /// Whether what is open is still the database. `None`: it's to leave this node meanwhile, which doesn't wait for the answer.
    async fn still_current(&self, id: &str, lease: &Lease<E>) -> Option<bool> {
        tokio::select! {
            biased;
            current = self.engine.is_current(id, &lease.db) => Some(current),
            () = lease.leaving() => None,
        }
    }

    /// What the database's stay here is told when it's to end, if it's open.
    fn round(&self, id: &str) -> Option<Arc<Round>> {
        let slot = self.loaded.lock().get(id).cloned()?;
        // (One that is being loaded or closed can't be looked at now.)
        match &*slot.state.try_lock().ok()? {
            State::Open { round, .. } => Some(round.clone()),
            _ => None,
        }
    }

    /// Whether the database is on its way to another node, or has gone there, as far as this one knows without asking anybody.
    pub(crate) fn leaves(&self, id: &str) -> bool {
        self.stopping.is_cancelled() || self.round(id).is_some_and(|r| r.leaving.is_cancelled()) || self.owner.get().is_some_and(|o| o.is_elsewhere(id))
    }

    /// Resolves once it [`Node::leaves`].
    pub(crate) async fn left(&self, id: &str) {
        while !self.leaves(id) {
            let told = async {
                match self.round(id) {
                    Some(round) => round.leaving.cancelled().await,
                    None => std::future::pending().await,
                }
            };
            // (Nobody tells that it's elsewhere, nor that it was opened here meanwhile.)
            tokio::select! {
                () = told => {}
                () = self.stopping.cancelled() => {}
                () = tokio::time::sleep(LOOK_AFTER) => {}
            }
        }
    }

    /// [`Node::open`] for whoever hasn't been looked up yet, of a database that [`Node::leaves`]: where it is now, or that it goes on
    /// here. It loads nothing. `None`: it's this node's after all, and not open. To be looked up first, as always.
    pub(crate) async fn follow(self: &Arc<Self>, id: &str) -> Result<Option<Lease<E>>, OpenError> {
        loop {
            let stopping = self.stopping.is_cancelled();
            let slot = self.loaded.lock().get(id).cloned();
            let Some(slot) = slot else {
                let Some(owner) = self.owner.get() else { return if stopping { Err(OpenError::Moving) } else { Ok(None) } };
                return match owner.claim(id).await {
                    Err(Refused::Elsewhere(node)) => Err(OpenError::Elsewhere(node)),
                    Err(Refused::Moving) => Err(OpenError::Moving),
                    Ok(_) if stopping => Err(OpenError::Moving),
                    Ok(_) => Ok(None),
                };
            };
            let state = slot.state.lock().await;
            match &*state {
                State::Open { round, .. } if !round.leaving.is_cancelled() && stopping => return Err(OpenError::Moving),
                State::Open { db, round, tenure, .. } if !round.leaving.is_cancelled() => {
                    let lease = self.lease(&slot, db, round, tenure.as_ref());
                    drop(state);
                    let Some(current) = self.still_current(id, &lease).await else { continue };
                    // (If it isn't, whoever opens it next sees to that.)
                    return Ok(current.then_some(lease));
                }
                // Moving away: gone in a moment, or it goes on here for a while.
                State::Open { .. } => {
                    drop(state);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                // Somebody else loads it.
                State::New if !stopping => return Ok(None),
                State::New | State::Over => {
                    drop(state);
                    self.forget(&slot);
                }
            }
        }
    }

    /// This node stops and loads nothing any more, but whoever waited for a database that has left it is told where it is now.
    async fn next_owner(&self, id: &str) -> OpenError {
        let Some(owner) = self.owner.get() else { return OpenError::Moving };
        match owner.claim(id).await {
            Err(Refused::Elsewhere(node)) => OpenError::Elsewhere(node),
            Ok(_) | Err(Refused::Moving) => OpenError::Moving,
        }
    }

    fn lease(self: &Arc<Self>, slot: &Arc<Slot<E>>, db: &Arc<E::Database>, round: &Arc<Round>, tenure: Option<&Arc<dyn Tenure>>) -> Lease<E> {
        slot.uses.fetch_add(1, Ordering::SeqCst);
        Lease { node: self.clone(), slot: slot.clone(), db: db.clone(), round: round.clone(), tenure: tenure.map(Arc::downgrade) }
    }

    /// Load the database of a new slot. `None`: somebody else did, or the slot is over.
    async fn load(self: &Arc<Self>, slot: &Arc<Slot<E>>) -> Result<Option<Lease<E>>, OpenError> {
        let mut state = slot.state.lock().await;
        if !matches!(*state, State::New) {
            return Ok(None);
        }
        let began = Instant::now();
        let opened = async {
            let tenure: Option<Arc<dyn Tenure>> = match self.owner.get() {
                Some(o) => Some(Arc::from(o.claim(&slot.id).await.map_err(|e| match e {
                    Refused::Elsewhere(node) => OpenError::Elsewhere(node),
                    Refused::Moving => OpenError::Moving,
                })?)),
                None => None,
            };
            let db = self.engine.open(&slot.id, self.peers.of(&slot.id, None)).await.map_err(OpenError::Failed)?;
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
        let (round, closed) = (Round::new(1, CancellationToken::new()), CancellationToken::new());
        let ending = tenure.as_ref().map(|t| t.ending());
        let lease = self.lease(slot, &db, &round, tenure.as_ref());
        let (node, watched, watching, done) = (self.clone(), slot.clone(), Arc::downgrade(&db), closed.clone());
        let weak = tenure.as_ref().map(Arc::downgrade);
        *state = State::Open { db, tenure, round, closed };
        let tenure = weak;
        tokio::spawn(async move {
            let Some(db) = watching.upgrade() else { return };
            let ending = async {
                match ending {
                    Some(e) => e.await,
                    None => std::future::pending().await,
                }
            };
            // Connections that never fall silent ask for nothing anew.
            let looks = async {
                loop {
                    tokio::time::sleep(node.cfg.look_again).await;
                    if !node.engine.is_current(&watched.id, &db).await {
                        return;
                    }
                    if let Some(of) = node.peers.get(&watched.id) {
                        of.belongs_to(node.catalog.payer(&watched.id).await);
                    }
                }
            };
            let moves = async {
                ending.await;
                let began = Instant::now();
                let mut turn = node.turn_to_leave(&watched.id, &db, tenure.as_ref()).await;
                let connections = node.connections(&watched.id);
                (node.clear(&watched, tenure, began, &mut turn).await, connections, turn)
            };
            let went = tokio::select! {
                // In this order: an unload looks to `lost` like a takeover, from when it begins.
                biased;
                _ = done.cancelled() => return,
                moved = moves => Ok(moved),
                _ = db.lost() => Err("it can't go on here: another node took it over, or storage didn't confirm a commit"),
                _ = looks => Err("its data is elsewhere now"),
            };
            drop(db);
            match went {
                // (Until it's closed it has its turn.)
                Ok((held, connections, _turn)) => {
                    let began = Instant::now();
                    node.close(&watched, Close::Now).await;
                    let held = held + began.elapsed();
                    if held > A_PAUSE && connections > 0 {
                        tracing::info!(db = watched.id, connections, ms = held.as_millis() as u64, "mysql: a move held a database's clients up");
                    }
                }
                Err(why) => node.let_go(&watched, why).await,
            }
        });
        Ok(Some(lease))
    }

    /// Wait until a database that has to leave may, which goes on serving its clients meanwhile. `None`: it leaves whoever else does,
    /// as it has waited for two fifths of the `grace`, the node stops, or the database isn't this node's any more.
    async fn turn_to_leave(&self, id: &str, db: &E::Database, tenure: Option<&Weak<dyn Tenure>>) -> Option<tokio::sync::SemaphorePermit<'_>> {
        let apart = db.unwritten() > MUCH || self.connections(id) == 0;
        // (Nobody tells when it's lost: another node may have it then, and newer commits.)
        let lost = async {
            while tenure.is_none_or(|t| t.upgrade().is_some_and(|t| t.holds())) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            biased;
            () = lost => None,
            () = self.stopping.cancelled() => None,
            turn = self.leaving[usize::from(apart)].acquire() => turn.ok(),
            () = tokio::time::sleep(self.cfg.grace * 2 / 5) => None,
        }
    }

    /// What is open isn't the database any more: nothing of it is written, and who is in the middle of
    /// something there hears so.
    async fn let_go(&self, slot: &Arc<Slot<E>>, why: &str) {
        tracing::warn!(db = slot.id, why, "mysql: a database is let go");
        slot.turn_away().await;
        self.end_all(slot).await;
        self.close(slot, Close::Lost).await;
    }

    fn forget(&self, slot: &Arc<Slot<E>>) {
        let mut loaded = self.loaded.lock();
        if loaded.get(&slot.id).is_some_and(|s| Arc::ptr_eq(s, slot)) {
            loaded.remove(&slot.id);
            shrink(&mut loaded);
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
        // Another node may have opened it already: what this one wrote now would throw that one out.
        let ours = how != Close::Lost && tenure.as_ref().is_none_or(|t| t.holds());
        if ours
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

    /// The database goes to another node: until nobody uses it here any more.
    ///
    /// Nobody begins anything, and who has nothing open sleeps, to wake there. That takes milliseconds. If somebody is
    /// in the middle of something for longer, the others don't wait for all of it: after a tenth of `grace` they go
    /// on here as ever, for most of the rest. Then nobody begins anything again, and what isn't over with `grace` is
    /// closed. (Sooner, if its client is silent for `idle_grace`.) First what was in the way from the beginning: the others
    /// may wait for its locks, and end well then. If all that was in the way is over before that, it's tried once more, for a
    /// moment.
    ///
    /// Nobody has any time if it is another node's already.
    ///
    /// Answers for how long in all nobody could begin anything.
    async fn clear(&self, slot: &Arc<Slot<E>>, tenure: Option<Weak<dyn Tenure>>, began: Instant, turn: &mut Option<tokio::sync::SemaphorePermit<'_>>) -> Duration {
        let grace = self.cfg.grace;
        let goes_on = || slot.uses.load(Ordering::SeqCst) > 0 && tenure.as_ref().is_none_or(|t| t.upgrade().is_some_and(|t| t.holds()));
        let a_moment = async || {
            if began.elapsed() >= self.cfg.idle_grace && let Some(c) = self.peers.get(&slot.id) {
                c.shut_idle(self.cfg.idle_grace, Why::Shutdown);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let (mut tries, last) = ([grace / 10, grace / 40].into_iter(), grace * 4 / 5);
        let (mut earlier, mut held) = (Vec::new(), Duration::ZERO);
        let away = loop {
            let away = Instant::now();
            slot.turn_away().await;
            let until = tries.next().map(|long| began.elapsed() + long).filter(|until| *until < last).unwrap_or(grace);
            while goes_on() && began.elapsed() < until {
                a_moment().await;
            }
            if !goes_on() || until == grace {
                break away;
            }
            // (Others needn't wait for that transaction. This one leaves without a turn once it's over.)
            drop(turn.take());
            let let_in = slot.let_in().await;
            held += away.elapsed();
            let Some(in_the_way) = let_in else { return held };
            while goes_on() && began.elapsed() < last && (tries.len() == 0 || in_the_way.strong_count() > 0) {
                a_moment().await;
            }
            earlier.push(in_the_way);
        };
        if goes_on() && !earlier.is_empty() {
            for round in earlier.iter().filter_map(Weak::upgrade) {
                round.over.cancel();
            }
            if let Some(c) = self.peers.get(&slot.id) {
                // (Rounds count from 1.)
                c.shut_awake(earlier.len() as u32, Why::Shutdown);
            }
            while goes_on() && began.elapsed() < grace + grace / 10 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        if slot.uses.load(Ordering::SeqCst) > 0 {
            self.end_all(slot).await;
            unused(slot, Duration::from_secs(5)).await;
        }
        held + away.elapsed()
    }

    /// Whoever still uses a database is to end now, whatever they do.
    async fn end_all(&self, slot: &Slot<E>) {
        if let State::Open { round, .. } = &*slot.state.lock().await {
            round.all_over.cancel();
        }
        self.disconnect_awake(&slot.id, Why::Shutdown);
    }

    /// Whether a connection that comes from another node is served here although this one's lease ends: the
    /// database is loaded, and its clients go on for now. While nobody may begin anything, it waits for what comes.
    pub async fn goes_on(&self, id: &str) -> bool {
        loop {
            let Some(slot) = self.loaded.lock().get(id).cloned() else { return false };
            match &*slot.state.lock().await {
                State::Open { tenure, .. } if self.stopping.is_cancelled() || tenure.as_ref().is_some_and(|t| !t.holds()) => return false,
                State::Open { round, .. } if !round.leaving.is_cancelled() => return true,
                State::Open { .. } => {}
                State::New | State::Over => return false,
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Close the connections that hold a database open; those asleep stay.
    fn disconnect_awake(&self, id: &str, why: Why) {
        if let Some(c) = self.peers.get(id) {
            c.shut_awake(u32::MAX, why);
        }
    }

    /// Close every connection of a database, or of one of its users (deleted, say).
    pub fn disconnect(&self, id: &str, user: Option<&str>) {
        if let Some(c) = self.peers.get(id) {
            c.shut(user, Why::Killed);
        }
    }

    /// Close every connection of one account: others may have the same name, at other hosts.
    pub fn disconnect_account(&self, id: &str, user: &str, account: u64) {
        if let Some(c) = self.peers.get(id) {
            c.shut_if(Why::Killed, |h| {
                let of = h.user.lock();
                of.0 == user && of.1 == account
            });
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
            c.shut(None, Why::Shutdown);
        }
        let slots: Vec<_> = self.loaded.lock().values().cloned().collect();
        futures::stream::iter(slots)
            .for_each_concurrent(32, |slot| async move {
                unused(&slot, Duration::from_secs(5)).await;
                self.close(&slot, Close::Now).await;
            })
            .await;
    }

    /// Whether a connection that another node offers can go on here with all it had; why not, if it can't. To be asked before
    /// it's taken: until then that node still has it.
    pub fn fits(&self, resume: &Resume) -> Result<(), String> {
        match &resume.session {
            Rest::Asleep { state, .. } => self.engine.fits(state),
            Rest::New { .. } => Ok(()),
        }
    }

    /// Whether the database is loaded here.
    pub fn is_loaded(&self, id: &str) -> bool {
        self.loaded.lock().contains_key(id)
    }

    /// From how many networks somebody tried wrong passwords of one user within a day, where it's most.
    pub fn guessed_from(&self) -> usize {
        self.brake.networks()
    }

    pub fn loaded(&self) -> usize {
        self.loaded.lock().len()
    }

    /// The database's connections on this node.
    pub fn connections(&self, id: &str) -> usize {
        self.peers.get(id).map_or(0, |c| c.count())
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
            let (node, tls) = (self.clone(), tls.clone());
            tokio::spawn(async move {
                let (socket, link) = Socket::new(socket);
                if let Some((io, resume)) = node.accept(Box::new(socket), peer, tls.as_ref()).await {
                    node.serve(io, resume, link).await;
                }
            });
        }
    }
}

/// How a client's socket is set up: answers go out at once, and a client that vanished without a word
/// (its machine or network gone) is noticed within two minutes, so that its locks and its transaction
/// don't stay until `wait_timeout`. (While an answer is on its way: by [`crate::Link`], within two and a half.)
pub fn prepare_socket(socket: &tokio::net::TcpStream) {
    let _ = socket.set_nodelay(true);
    let keepalive = socket2::TcpKeepalive::new().with_time(Duration::from_secs(60)).with_interval(Duration::from_secs(15)).with_retries(4);
    if let Err(e) = socket2::SockRef::from(socket).set_tcp_keepalive(&keepalive) {
        tracing::warn!(error = %e, "mysql: a connection has no keepalive");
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

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn a_silent_client_is_asked_whether_it_is_there() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _client = tokio::net::TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        super::prepare_socket(&socket);
        let s = socket2::SockRef::from(&socket);
        assert!(s.keepalive().unwrap() && s.tcp_keepalive_time().unwrap().as_secs() == 60);
    }
}
