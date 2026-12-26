//! A database in use, and its connections.

use crate::budget::{Budget, Full, Hold, Who};
use crate::control::Order;
use crate::process::{Pool, Worker};
use crate::store::{self, Snapshot, Writer};
use crate::wire::{self, Bounds, Column, Description, Done, FromWorker, MAX_READ, PAGE, Ran, SqlError, State, Statement, ToWorker, Value, Version, columns_size, row_size};
use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashSet};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{Notify, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

/// How long after a statement's time a worker may take to say that it stopped.
const GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// SQLite refused.
    #[error(transparent)]
    Sql(#[from] SqlError),
    /// Too much at once: try again in a moment.
    #[error("{0}")]
    Busy(&'static str),
    /// The node, or its part for this database or its owner, holds no more. Nothing ran: try again in a moment.
    #[error(transparent)]
    Full(#[from] Full),
    /// The database isn't open here any more: open it again.
    #[error("the database was closed")]
    Closed,
    /// The connection is gone, and with it the transaction it had open.
    #[error("{0}")]
    Lost(&'static str),
    /// Object storage is slow, or away.
    #[error("object storage didn't answer in time: whether the last changes are kept isn't known")]
    Unsure,
    /// (What went wrong is for roll's log, not for clients: see [`Error::source`](std::error::Error::source).)
    #[error("the database can't be started right now: try again in a moment")]
    Start(#[source] io::Error),
    #[error("{}", say(.0))]
    Storage(#[source] store::Error),
}

impl From<store::Error> for Error {
    fn from(e: store::Error) -> Self {
        Error::Storage(e)
    }
}

/// An error of the store in words for a client: nothing of what is behind it.
fn say(e: &store::Error) -> String {
    use store::Error::*;
    match e {
        Busy | Stale | TooBig => e.to_string(),
        Fenced | Closed => "the database is moving to another node: try again in a moment".into(),
        NotFound | Exists | OutOfHistory(_) | Invalid(_) | Corrupt(_) | Storage(_) => "the database's storage doesn't work right now: whether the last change is kept isn't known".into(),
    }
}

const CRASHED: Error = Error::Lost("SQLite's process ended: what wasn't committed was rolled back");

/// A database in use here. Its worker starts with the first connection and ends with this.
pub struct Db {
    pool: Arc<Pool>,
    who: Who,
    store: store::Db,
    slots: Arc<Semaphore>,
    state: Mutex<In>,
    /// A worker is being started, or the database is rewritten: connections wait.
    starting: Arc<tokio::sync::Mutex<()>>,
    /// One commit at a time.
    commits: tokio::sync::Mutex<()>,
    /// `users` became zero, or more.
    used: Notify,
    meter: Box<dyn Fn(Used) + Send + Sync>,
}

/// What a request did, for metering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Used {
    pub queries: u64,
    pub rows_read: u64,
    pub rows_written: u64,
    pub commits: u64,
}

/// A page of a file that goes in or out whole counts as this many rows: of about 100 bytes each.
const ROWS_A_PAGE: u64 = 40;

struct In {
    worker: Option<Arc<Worker>>,
    idle: Vec<Link>,
    /// The newest version, and those before it that connections still read.
    snapshots: BTreeMap<Version, Snapshot>,
    next: u64,
    users: usize,
    /// How many keep it awake without using it yet ([`Awake`]).
    awake: usize,
    last_used: Instant,
    closed: bool,
}

/// A connection in the worker.
struct Link {
    id: u64,
    /// How many requests it had: the last one's number.
    requests: u64,
    socket: BufReader<UnixStream>,
    worker: Arc<Worker>,
}

impl Db {
    /// `store` is this database's alone: nothing else writes to it. Whoever opened it closes it, after this, and gives both up
    /// once [`store::Db::lost`] says so: from then on every answer is an error.
    ///
    /// `meter` hears of all that is done with it: each statement once it ended, failed ones too. One that was cut off, by a client
    /// that left or by the end of its process, counts a row for each microsecond it ran, since nobody knows what it read.
    pub fn open(pool: &Arc<Pool>, store: store::Db, meter: impl Fn(Used) + Send + Sync + 'static) -> Result<Arc<Self>, Error> {
        let who = Who::new(store.id(), store.id());
        Self::open_of(pool, who, store, meter)
    }

    /// The same, and for whom: whoever pays for it has a share of the node for all their databases together. (What the server in
    /// front of it holds for its clients is counted under the same names.)
    pub fn open_of(pool: &Arc<Pool>, who: Who, store: store::Db, meter: impl Fn(Used) + Send + Sync + 'static) -> Result<Arc<Self>, Error> {
        let newest = store.snapshot()?;
        let state = In { worker: None, idle: vec![], snapshots: BTreeMap::from([(newest.version(), newest)]), next: 1, users: 0, awake: 0, last_used: Instant::now(), closed: false };
        let slots = Arc::new(Semaphore::new(pool.cfg.limits.connections as usize));
        Ok(Arc::new(Db { pool: pool.clone(), who, store, slots, state: Mutex::new(state), starting: Arc::default(), commits: Default::default(), used: Notify::new(), meter: Box::new(meter) }))
    }

    /// For whom what this database takes is held.
    pub fn who(&self) -> &Who {
        &self.who
    }

    /// What counts the bytes that rolld holds for its clients ([`Pool::memory`]).
    pub fn memory(&self) -> &Arc<Budget> {
        self.pool.memory()
    }

    pub fn store(&self) -> &store::Db {
        &self.store
    }

    /// Count pages that were read for a client without SQLite: a dump.
    pub fn read_pages(&self, pages: usize) {
        (self.meter)(Used { rows_read: pages as u64 * ROWS_A_PAGE, ..Used::default() });
    }

    pub fn limits(&self) -> &crate::Limits {
        &self.pool.cfg.limits
    }

    /// Keep it open for whoever is about to connect.
    pub fn awake(self: &Arc<Self>) -> Result<Awake, Error> {
        let mut s = self.state.lock();
        if s.closed {
            return Err(Error::Closed);
        }
        s.awake += 1;
        drop(s);
        self.used.notify_waiters();
        Ok(Awake(self.clone()))
    }

    /// A connection of one's own, with no transaction open.
    pub async fn connect(self: &Arc<Self>) -> Result<Conn, Error> {
        let slot = tokio::time::timeout(self.pool.cfg.wait, self.slots.clone().acquire_owned()).await.map_err(|_| Error::Busy("the database has too many connections in use"))?.expect("never closed");
        // (An import that begins now waits for those who are here, not for those who come.)
        drop(tokio::time::timeout(self.pool.cfg.wait, self.starting.lock()).await.map_err(|_| Error::Busy("the database is being changed"))?);
        // From here on the database is in use, so that it isn't closed under it.
        let user = User::new(self)?;
        let link = self.link().await?;
        Ok(Conn::new(link, user, Some(slot)))
    }

    async fn link(&self) -> Result<Link, Error> {
        loop {
            let link = self.state.lock().idle.pop();
            let Some(link) = link else { break };
            // (A socket with nothing to say is a worker that's there.)
            if !link.worker.dead() && matches!(link.socket.get_ref().try_read(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock) {
                return Ok(link);
            }
            link.worker.kill();
        }
        let _one = self.starting.lock().await;
        let mut again = true;
        loop {
            let worker = self.state.lock().worker.clone().filter(|w| !w.dead());
            let worker = match worker {
                Some(w) => w,
                None => {
                    let w = Arc::new(self.pool.take(&self.who).await?);
                    let mut s = self.state.lock();
                    let newest = s.snapshots.values().next_back().expect("there is always one");
                    let _ = w.order(Order::Start { version: newest.version(), pages: newest.pages() }, None);
                    s.idle.clear();
                    s.worker = Some(w.clone());
                    w
                }
            };
            let id = {
                let mut s = self.state.lock();
                s.next += 1;
                s.next
            };
            match worker.connect(id) {
                Ok(socket) => return Ok(Link { id, requests: 0, socket: BufReader::with_capacity(16 << 10, socket), worker }),
                Err(_) if again => again = false,
                Err(e) => return Err(Error::Start(e)),
            }
        }
    }

    /// Returns once nobody has used the database for `after`.
    pub async fn idle(&self, after: Duration) {
        loop {
            let used = self.used.notified();
            let (users, last) = {
                let s = self.state.lock();
                (s.users + s.awake, s.last_used)
            };
            if users > 0 {
                used.await;
                continue;
            }
            if last.elapsed() >= after {
                return;
            }
            tokio::select! {
                _ = used => {}
                _ = tokio::time::sleep_until(last + after) => {}
            }
        }
    }

    /// End its worker and refuse connections from now on, unless it's in use. The store stays open.
    pub fn try_close(&self) -> bool {
        let mut s = self.state.lock();
        if s.users + s.awake > 0 {
            return false;
        }
        s.closed = true;
        s.idle.clear();
        s.worker = None;
        true
    }

    /// The same whoever uses it: their connections are lost.
    pub fn close(&self) {
        let mut s = self.state.lock();
        s.closed = true;
        s.idle.clear();
        if let Some(w) = s.worker.take() {
            w.kill();
        }
    }

    /// Replace all of the database's pages: an import. Waits until nobody uses it, and keeps others out.
    pub async fn rewrite(self: &Arc<Self>) -> Result<Rewrite, Error> {
        let one = tokio::time::timeout(self.pool.cfg.wait, self.starting.clone().lock_owned()).await.map_err(|_| Error::Busy("the database is being changed"))?;
        let user = User::new(self)?;
        let until = Instant::now() + self.pool.cfg.wait;
        loop {
            let used = self.used.notified();
            {
                let mut s = self.state.lock();
                s.idle.clear();
                if s.users == 1 {
                    s.worker = None;
                    break;
                }
            }
            if tokio::time::timeout_at(until, used).await.is_err() {
                return Err(Error::Busy("the database is in use"));
            }
        }
        let writer = self.store.write(None, self.pool.cfg.wait).await?;
        Ok(Rewrite { writer: Some(writer), user, _one: one })
    }

    /// The inner error: nothing was committed. The outer one: that isn't known, or what is there can't be read.
    async fn commit(&self, writer: Result<Writer, String>, base: Version, count: u32, pages: &[u32], in_use: Vec<Version>, raw: Bytes) -> Result<Result<Version, String>, Error> {
        let _one = self.commits.lock().await;
        let max = self.pool.cfg.limits.max_pages;
        if count == 0 || count > max {
            return Ok(Err(format!("the database would be larger than {} MB", (max as u64 * PAGE as u64) >> 20)));
        }
        let (writer, pages) = match (writer, images(pages, raw, count)) {
            (Ok(w), Ok(p)) => (w, p),
            (Err(e), _) | (_, Err(e)) => return Ok(Err(e)),
        };
        let version = match writer.commit(pages, count).await {
            Ok(c) => c.version,
            Err(e) => return Ok(Err(refused(e))),
        };
        (self.meter)(Used { commits: 1, ..Used::default() });
        let newest = self.store.newest()?;
        let in_use: HashSet<Version> = in_use.into_iter().collect();
        let mut s = self.state.lock();
        // (A connection may begin to read `base` until the worker hears of the new version.)
        s.snapshots.retain(|v, _| *v == base || in_use.contains(v));
        s.snapshots.insert(version, newest);
        Ok(Ok(version))
    }

    async fn stored(&self, version: Version) -> Result<(), Error> {
        Ok(tokio::time::timeout(self.pool.cfg.settle, self.store.durable(version)).await.map_err(|_| Error::Unsure)??)
    }
}

/// The database stays open while somebody has this ([`Db::awake`]): what finds it open can still connect a moment later. An import
/// ([`Db::rewrite`]) doesn't wait for it.
pub struct Awake(Arc<Db>);

impl std::ops::Deref for Awake {
    type Target = Arc<Db>;
    fn deref(&self) -> &Arc<Db> {
        &self.0
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        let mut s = self.0.state.lock();
        s.awake -= 1;
        s.last_used = Instant::now();
        drop(s);
        self.0.used.notify_waiters();
    }
}

/// Counts as using the database.
struct User(Arc<Db>);

impl User {
    fn new(db: &Arc<Db>) -> Result<Self, Error> {
        let mut s = db.state.lock();
        if s.closed {
            return Err(Error::Closed);
        }
        s.users += 1;
        drop(s);
        db.used.notify_waiters();
        Ok(User(db.clone()))
    }
}

impl Drop for User {
    fn drop(&mut self) {
        let mut s = self.0.state.lock();
        s.users -= 1;
        s.last_used = Instant::now();
        drop(s);
        self.0.used.notify_waiters();
    }
}

/// See [`Db::rewrite`]. Dropping it changes nothing.
pub struct Rewrite {
    /// Lent to a connection while SQLite looks at it.
    writer: Option<Writer>,
    user: User,
    _one: OwnedMutexGuard<()>,
}

impl Rewrite {
    /// The version that it replaces.
    pub fn version(&self) -> Version {
        self.writer.as_ref().map_or(0, |w| w.snapshot().version())
    }

    pub async fn put(&mut self, pages: store::Pages) -> Result<(), Error> {
        Ok(self.writer.as_mut().ok_or(CRASHED)?.put(pages).await?)
    }

    /// Ask SQLite something about the database as it will be, with `count` pages, before any of it counts.
    pub async fn ask(&mut self, count: u32, sql: &str, bounds: Bounds) -> Result<Answer, Error> {
        let db = self.user.0.clone();
        let worker = Arc::new(db.pool.take(&db.who).await?);
        worker.order(Order::Start { version: self.version() + 1, pages: count }, None).map_err(Error::Start)?;
        let socket = worker.connect(1).map_err(Error::Start)?;
        let link = Link { id: 1, requests: 0, socket: BufReader::with_capacity(16 << 10, socket), worker };
        let mut c = Conn::new(link, User::new(&db)?, None);
        (c.whole, c.writer) = (true, self.writer.take());
        let answer = c.execute(Statement::new(sql, vec![]), Bounds { read_only: true, ..bounds }).await;
        // (Gone with a worker that failed: then this can't be finished any more, and nothing changed.)
        self.writer = c.writer.take();
        answer
    }

    /// Returns once it's stored. It goes on to its end whether that is waited for or not.
    pub async fn finish(mut self, count: u32) -> Result<(), Error> {
        let whole = async move {
            let db = &self.user.0;
            let version = self.writer.take().ok_or(CRASHED)?.commit(vec![], count).await?.version;
            (db.meter)(Used { queries: 1, rows_written: count as u64 * ROWS_A_PAGE, commits: 1, ..Used::default() });
            let newest = db.store.newest()?;
            db.state.lock().snapshots = BTreeMap::from([(newest.version(), newest)]);
            db.stored(version).await
        };
        tokio::spawn(whole).await.map_err(|_| CRASHED)?
    }
}

/// One connection. When it's dropped, a transaction it has open is rolled back.
///
/// What it answers may rest on a commit that isn't stored yet, its own or another's: tell a client only after [`Conn::settle`].
pub struct Conn {
    link: Option<Link>,
    /// Holds the pages that a large transaction handed over before its commit.
    writer: Option<Writer>,
    state: State,
    /// A request is running.
    busy: bool,
    /// Since when, and whether it counts as a query: BEGIN and COMMIT around others don't.
    began: Instant,
    counts: bool,
    /// Nothing ran on it since `connect`.
    fresh: bool,
    read_only: bool,
    /// Every page it reads is the writer's: a database that is about to be there ([`Rewrite::ask`]).
    whole: bool,
    /// How much its answer may still take. The worker keeps to it by itself; one that doesn't is ended.
    room: usize,
    /// When its worker is told to stop the request, and when it's ended because it didn't.
    stop_at: Instant,
    kill_at: Instant,
    /// It was told.
    stopped: bool,
    user: User,
    slot: Option<OwnedSemaphorePermit>,
}

/// What a connection has read or written ([`Conn::told`]).
pub struct Told {
    db: Arc<Db>,
    version: Version,
}

impl Told {
    /// As [`Conn::settle`].
    pub async fn settle(&self) -> Result<(), Error> {
        let newest = self.db.state.lock().snapshots.last_key_value().map_or(0, |(v, _)| *v);
        self.db.stored(self.version.min(newest)).await
    }
}

/// What a running statement says next.
#[derive(Debug)]
pub enum Event {
    /// First, if the statement has columns.
    Columns(Vec<Column>, Hold),
    /// They're counted as long as the `Hold` is kept.
    Rows(Vec<Vec<Value>>, Hold),
    End(Result<Ran, SqlError>),
}

#[derive(Debug, Default)]
pub struct Answer {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
    pub ran: Ran,
    /// What it takes of rolld's memory, counted until this is dropped.
    pub hold: Option<Hold>,
}

impl Conn {
    fn new(link: Link, user: User, slot: Option<OwnedSemaphorePermit>) -> Self {
        let now = Instant::now();
        let state = State { autocommit: true, ..State::default() };
        Conn { link: Some(link), writer: None, state, busy: false, began: now, counts: false, fresh: true, read_only: true, whole: false, room: 0, stop_at: now, kill_at: now, stopped: false, user, slot }
    }

    /// How the last request left it.
    pub fn state(&self) -> State {
        self.state
    }

    pub async fn execute(&mut self, statement: Statement, bounds: Bounds) -> Result<Answer, Error> {
        self.start(statement, bounds).await?;
        let mut answer = Answer::default();
        loop {
            match self.next().await? {
                Event::Columns(columns, hold) => {
                    answer.columns = columns;
                    answer.hold = Some(hold);
                }
                Event::Rows(rows, hold) => {
                    answer.rows.extend(rows);
                    match &mut answer.hold {
                        Some(all) => all.join(hold),
                        none => *none = Some(hold),
                    }
                }
                Event::End(ran) => {
                    answer.ran = ran?;
                    return Ok(answer);
                }
            }
        }
    }

    /// Run a statement whose rows come one after the other, with [`Conn::next`] up to its `End`.
    pub async fn start(&mut self, statement: Statement, bounds: Bounds) -> Result<(), Error> {
        let fresh = std::mem::take(&mut self.fresh);
        self.request(ToWorker::Execute { statement, bounds, fresh }, bounds).await
    }

    /// Run every statement of a text; the first that fails ends it.
    pub async fn sequence(&mut self, sql: String, bounds: Bounds) -> Result<Ran, Error> {
        let fresh = std::mem::take(&mut self.fresh);
        self.request(ToWorker::Sequence { sql, bounds, fresh }, bounds).await?;
        match self.done().await? {
            Done::Ran(ran) => Ok(ran),
            Done::Described(_) => Err(self.lose()),
        }
    }

    pub async fn describe(&mut self, sql: String) -> Result<Description, Error> {
        self.request(ToWorker::Describe { sql }, Bounds { read_only: true, time_ms: 10_000, answer_bytes: 0, truncate: false }).await?;
        match self.done().await? {
            Done::Described(d) => Ok(d),
            Done::Ran(_) => Err(self.lose()),
        }
    }

    pub async fn next(&mut self) -> Result<Event, Error> {
        match self.message().await? {
            Said::Columns(columns, hold) => Ok(Event::Columns(columns, hold)),
            Said::Rows(rows, hold) => Ok(Event::Rows(rows, hold)),
            Said::End(Ok(Done::Ran(ran))) => Ok(Event::End(Ok(ran))),
            Said::End(Err(e)) => Ok(Event::End(Err(e))),
            Said::End(Ok(Done::Described(_))) => Err(self.lose()),
        }
    }

    /// Returns once everything the connection has read or written so far is stored: only then may a client hear of it.
    pub async fn settle(&self) -> Result<(), Error> {
        self.told().settle().await
    }

    /// What has to be stored before a client hears of it, for when the connection is gone by then.
    pub fn told(&self) -> Told {
        Told { db: self.user.0.clone(), version: self.state.version }
    }

    async fn request(&mut self, message: ToWorker, bounds: Bounds) -> Result<(), Error> {
        let Some(link) = &mut self.link else { return Err(Error::Lost("the connection was lost, and its transaction rolled back")) };
        if self.busy {
            return Err(self.lose());
        }
        // (Its copy on the way to the worker.)
        let size = match &message {
            ToWorker::Execute { statement: s, .. } => s.sql.len() + s.args.iter().chain(s.named.iter().map(|n| &n.1)).map(Value::size).sum::<usize>(),
            ToWorker::Sequence { sql, .. } | ToWorker::Describe { sql } => sql.len(),
            _ => 0,
        };
        let db = &self.user.0;
        let _held = db.memory().wait(&db.who, size, Instant::now() + db.pool.cfg.wait).await?;
        let frame = wire::header(&message, 0).map_err(|_| SqlError { code: 18, message: "the statement and its values are too large".into() })?;
        self.busy = true;
        self.began = Instant::now();
        self.counts = matches!(&message, ToWorker::Execute { statement: Statement { want_rows: true, .. }, .. } | ToWorker::Sequence { .. });
        self.read_only = bounds.read_only;
        self.room = usize::try_from(bounds.answer_bytes).unwrap_or(usize::MAX);
        self.stop_at = self.began + Duration::from_millis(bounds.time_ms);
        self.kill_at = self.stop_at + GRACE;
        self.stopped = false;
        link.requests += 1;
        match tokio::time::timeout_at(self.kill_at, link.socket.get_mut().write_all(&frame)).await {
            Ok(Ok(())) => Ok(()),
            _ => Err(self.lose()),
        }
    }

    /// The answer of a request without rows.
    async fn done(&mut self) -> Result<Done, Error> {
        match self.message().await? {
            Said::End(result) => Ok(result?),
            _ => Err(self.lose()),
        }
    }

    /// Count a request whose end nobody will hear of.
    fn cut_off(&mut self) {
        if std::mem::take(&mut self.busy) {
            (self.user.0.meter)(Used { queries: self.counts as u64, rows_read: self.began.elapsed().as_micros() as u64, ..Used::default() });
        }
    }

    /// What the worker did can't be trusted, or it doesn't answer.
    fn lose(&mut self) -> Error {
        self.cut_off();
        if let Some(link) = self.link.take() {
            link.worker.kill();
        }
        self.writer = None;
        self.state = State { autocommit: true, version: self.state.version, ..State::default() };
        CRASHED
    }

    /// The next message for a client; what the worker asks for meanwhile is served.
    async fn message(&mut self) -> Result<Said, Error> {
        if !self.busy {
            return Err(self.lose());
        }
        let (stop_at, mut kill_at) = (if self.stopped { self.kill_at } else { self.stop_at }, self.kill_at);
        let running = self.link.as_ref().map(|l| (l.worker.clone(), Order::Interrupt { id: l.id, request: l.requests }));
        let mut stopped = self.stopped;
        let served = {
            let mut served = std::pin::pin!(self.serve());
            match tokio::time::timeout_at(stop_at, &mut served).await {
                Ok(r) => Ok(r),
                Err(_) => {
                    // Its time is over. It is asked to stop, and gets a moment for that.
                    if let Some((worker, order)) = running.filter(|_| !stopped) {
                        let _ = worker.order(order, None);
                        // (Counted from now if nobody has asked for its rows in a while.)
                        kill_at = kill_at.max(Instant::now() + GRACE);
                    }
                    stopped = true;
                    tokio::time::timeout_at(kill_at, served).await
                }
            }
        };
        (self.stopped, self.kill_at) = (stopped, kill_at);
        match served {
            Ok(Ok(m)) => Ok(m),
            Ok(Err(e @ Error::Storage(_))) => {
                self.lose();
                Err(e)
            }
            // (Not `Full`, which says that nothing ran.)
            Ok(Err(Error::Full(_))) => {
                self.lose();
                Err(Error::Lost("this node had no room for the answer: whether the statement changed something isn't known"))
            }
            Ok(Err(_)) => Err(self.lose()),
            // (A commit was on its way, and still is.)
            Err(_) if self.link.is_none() => {
                self.lose();
                Err(Error::Unsure)
            }
            Err(_) => {
                self.lose();
                Err(Error::Lost("the statement didn't stop when its time was over: SQLite's process was ended"))
            }
        }
    }

    /// Room for `n` bytes in rolld's memory, if there is some soon.
    async fn hold(&self, n: usize) -> Result<Hold, Error> {
        let db = &self.user.0;
        Ok(db.memory().wait(&db.who, n, self.kill_at.min(Instant::now() + db.pool.cfg.wait)).await?)
    }

    async fn serve(&mut self) -> Result<Said, Error> {
        loop {
            let max_raw = (self.user.0.pool.cfg.limits.stage_bytes as usize + 2 * PAGE).max(self.room.min(wire::MAX_ROWS));
            let link = self.link.as_mut().ok_or(CRASHED)?;
            let mut head = [0; 8];
            link.socket.read_exact(&mut head).await.map_err(|_| CRASHED)?;
            let (length, raw) = wire::reply_lengths(head, max_raw).map_err(|_| CRASHED)?;
            let held = self.hold(length + raw).await?;
            let link = self.link.as_mut().ok_or(CRASHED)?;
            let message = part(&mut link.socket, length).await.map_err(|_| CRASHED)?;
            let raw = Bytes::from(part(&mut link.socket, raw).await.map_err(|_| CRASHED)?);
            let answer = match wire::decode(&message).map_err(|_| CRASHED)? {
                FromWorker::Need { version, staged, pages } => self.read(version, staged, &pages).await.map(|raw| (ToWorker::Pages, raw)),
                FromWorker::Stage { base, pages } => self.stage(base, &pages, raw).await.map(|()| (ToWorker::Pages, vec![])),
                FromWorker::Abandon => {
                    self.writer = None;
                    continue;
                }
                FromWorker::Commit { base, count, pages, in_use } => {
                    let writer = self.writer(base).await;
                    let (user, mut link) = (User::new(&self.user.0)?, self.link.take().ok_or(CRASHED)?);
                    // To its end, even if nobody waits for this connection any more: the worker must hear what became of it.
                    let whole = tokio::spawn(async move {
                        let _held = held;
                        let answer = match user.0.commit(writer, base, count, &pages, in_use, raw).await? {
                            Ok(version) => ToWorker::Committed { version },
                            Err(message) => ToWorker::Refused { message },
                        };
                        let frame = wire::header(&answer, 0).map_err(|_| CRASHED)?;
                        link.socket.get_mut().write_all(&frame).await.map_err(|_| CRASHED)?;
                        Ok::<_, Error>(link)
                    });
                    self.link = Some(whole.await.map_err(|_| CRASHED)??);
                    continue;
                }
                FromWorker::Columns(columns) => {
                    let size = columns_size(&columns);
                    // (Longer names than there's room for, of an answer that may be cut short, leave none for rows.)
                    self.room = self.room.saturating_sub(size);
                    return Ok(Said::Columns(columns, self.hold(size).await?));
                }
                FromWorker::Rows { version } => {
                    self.state.version = version;
                    let mut left = self.room;
                    // What they take is counted before they're made: no more than they may.
                    let mut hold = self.hold(left.min(raw.len().saturating_mul(ROW_FACTOR))).await?;
                    let rows = wire::rows(&raw, &mut left.min(hold.size())).ok_or(CRASHED)?;
                    let size = rows.iter().map(|r| row_size(r)).sum();
                    left -= size;
                    hold.shrink_to(size);
                    self.room = left;
                    return Ok(Said::Rows(rows, hold));
                }
                FromWorker::End { result, state, cost } => {
                    (self.user.0.meter)(Used { queries: self.counts as u64, rows_read: cost.rows_read, rows_written: cost.rows_written, commits: 0 });
                    self.state = state;
                    self.busy = false;
                    if state.autocommit && !self.whole {
                        self.writer = None;
                    }
                    return Ok(Said::End(result));
                }
            };
            let (message, raw) = answer.unwrap_or_else(|message| (ToWorker::Refused { message }, vec![]));
            let mut frame = wire::header(&message, raw.len()).map_err(|_| CRASHED)?;
            frame.extend(raw);
            self.link.as_mut().ok_or(CRASHED)?.socket.get_mut().write_all(&frame).await.map_err(|_| CRASHED)?;
        }
    }

    async fn read(&self, version: Version, staged: bool, pages: &[u32]) -> Result<Vec<u8>, String> {
        if pages.len() > MAX_READ {
            return Err("too many pages at once".into());
        }
        let images = if staged || self.whole {
            self.writer.as_ref().ok_or("nothing was handed over")?.read(pages).await
        } else {
            let snapshot = self.user.0.state.lock().snapshots.get(&version).cloned().ok_or("that version isn't kept")?;
            snapshot.read(pages).await
        };
        Ok(images.map_err(refused)?.concat())
    }

    /// The store's writer for this connection's transaction.
    async fn writer(&mut self, base: Version) -> Result<Writer, String> {
        if self.read_only {
            return Err("attempt to write a readonly database".into());
        }
        let db = self.user.0.clone();
        // A worker that was given up on writes nothing.
        let current = db.state.lock().worker.as_ref().is_some_and(|w| self.link.as_ref().is_some_and(|l| Arc::ptr_eq(w, &l.worker)) && !w.dead());
        if !current {
            return Err("the connection was given up".into());
        }
        match self.writer.take() {
            Some(w) => Ok(w),
            None => db.store.write(Some(base), db.pool.cfg.wait).await.map_err(refused),
        }
    }

    async fn stage(&mut self, base: Version, pages: &[u32], raw: Bytes) -> Result<(), String> {
        let pages = images(pages, raw, self.user.0.pool.cfg.limits.max_pages)?;
        let mut writer = self.writer(base).await?;
        writer.put(pages).await.map_err(refused)?;
        self.writer = Some(writer);
        Ok(())
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        let Some(link) = self.link.take() else { return };
        if self.busy {
            // Nobody waits for the answer. The request has until its end to stop (or a moment, if that is over: others use its worker),
            // and keeps its place among the connections until then.
            let left = Left { link, kill_at: self.kill_at.max(Instant::now() + GRACE), _user: User::new(&self.user.0), _slot: self.slot.take() };
            self.cut_off();
            match tokio::runtime::Handle::try_current() {
                Ok(rt) => drop(rt.spawn(left.end())),
                Err(_) => left.link.worker.kill(),
            }
            return;
        }
        let mut s = self.user.0.state.lock();
        let current = s.worker.as_ref().is_some_and(|w| Arc::ptr_eq(w, &link.worker) && !w.dead());
        if current && self.state.autocommit && !self.state.session {
            s.idle.push(link);
        }
    }
}

/// A connection whose client left while something ran on it.
struct Left {
    link: Link,
    kill_at: Instant,
    _user: Result<User, Error>,
    _slot: Option<OwnedSemaphorePermit>,
}

impl Left {
    async fn end(mut self) {
        let _ = self.link.worker.order(Order::Interrupt { id: self.link.id, request: self.link.requests }, None);
        let _ = self.link.socket.get_mut().shutdown().await;
        // Once its thread closes the socket it has stopped. (Whatever it still says was asked for by nobody.)
        let mut nobody = tokio::io::sink();
        let closed = tokio::io::copy(&mut self.link.socket, &mut nobody);
        if tokio::time::timeout_at(self.kill_at, closed).await.is_err() {
            self.link.worker.kill();
        }
    }
}

/// What a worker said, for the one who asked.
enum Said {
    Columns(Vec<Column>, Hold),
    Rows(Vec<Vec<Value>>, Hold),
    End(Result<Done, SqlError>),
}

/// How many times larger rows can be in memory than on the wire: a NULL is a byte there.
const ROW_FACTOR: usize = 40;

/// An error of the store on its way to a client through SQLite. Its cause is for the log only.
fn refused(e: store::Error) -> String {
    let e = Error::Storage(e);
    tracing::warn!(error = ?e, "a database's storage failed");
    e.to_string()
}

/// The pages of a frame, each with its number.
fn images(numbers: &[u32], raw: Bytes, count: u32) -> Result<store::Pages, String> {
    if raw.len() != numbers.len() * PAGE || numbers.iter().any(|n| *n == 0 || *n > count) {
        return Err("the pages don't match their numbers".into());
    }
    Ok(numbers.iter().enumerate().map(|(i, n)| (*n, raw.slice(i * PAGE..(i + 1) * PAGE))).collect())
}

/// So many bytes of a frame. (The buffer grows with what arrives, not with what was announced.)
async fn part(from: &mut BufReader<UnixStream>, n: usize) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    match from.take(n as u64).read_to_end(&mut buf).await? {
        got if got == n => Ok(buf),
        _ => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}
