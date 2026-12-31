//! A database in use, and its connections.

use budget::{Budget, Full, Hold, Who};
use crate::control::Order;
use crate::process::{Pool, Tell, Worker};
use crate::store::{self, Snapshot, Writer};
use crate::turns::Working;
use crate::wire::{self, Bounds, Column, Cost, Counts, Description, Done, FRAME, FromWorker, MAX_READ, PAGE, Ran, SqlError, State, Statement, ToWorker, Value, Version, columns_size};
use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashSet};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{Notify, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

/// How long after a statement's time a worker may take to say that it stopped.
const GRACE: Duration = Duration::from_secs(2);
/// More rows than one of SQLite's threads can read or write in a microsecond: what a worker says beyond that isn't so.
const ROWS_A_MICROSECOND: u64 = 1000;
/// How many times larger a worker's message can be once it's decoded. (An empty name is a byte of it.)
const DECODED: usize = size_of::<Column>();
/// The most that a client can have stored of one statement's SQL, and so that rolld has twice while it's on its way. Longer SQL
/// came with the request itself, whose memory it leaves for this.
const STORED: usize = 8 << 20;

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
    /// Something was handed to the log, and nobody knows what became of it: object storage is slow or away, or another node has the
    /// database, maybe with it. Never a reason to do the same again without looking.
    #[error("the last changes weren't confirmed by object storage: whether they are kept isn't known, so look before you make them again")]
    Unsure,
    /// SQLite's process doesn't run: no statement of any database does here until that is put right. (Why is for roll's log, not for
    /// clients: see [`Error::source`](std::error::Error::source).)
    #[error("the database can't be started right now")]
    Start(#[source] io::Error),
    #[error("{}", say(.0))]
    Storage(#[source] store::Error),
}

impl From<store::Error> for Error {
    fn from(e: store::Error) -> Self {
        Error::Storage(e)
    }
}

/// An error of the store in words for a client: nothing of what is behind it. (Of a commit, only one that wasn't handed to the log:
/// after that it's [`Error::Unsure`], whatever the store says.)
fn say(e: &store::Error) -> String {
    use store::Error::*;
    match e {
        Busy | Stale | TooBig => e.to_string(),
        Fenced | Closed => "the database is moving to another node".into(),
        Unknown => "the database moved to another node: the last change may be kept or not, look before you make it again".into(),
        NotFound | Exists | OutOfHistory(_) | Invalid(_) | Corrupt(_) | Storage(_) => "the database's storage doesn't work right now: whether the last change is kept isn't known".into(),
    }
}

const CRASHED: Error = Error::Lost("SQLite's process ended: what wasn't committed was rolled back");
const NO_ROOM: Error = Error::Lost("too much was in progress at once, and there was no room for the answer in time: whether the statement changed something isn't known");

/// A database in use here. Its worker starts with the first connection and ends with this.
pub struct Db {
    pool: Arc<Pool>,
    /// For whom what it takes is counted ([`Db::counts_for`]).
    who: Mutex<Who>,
    /// The most pages it may have now ([`Db::may_grow`]).
    most: AtomicU32,
    /// It may have no more at all.
    stopped: AtomicBool,
    /// Whether a write transaction may begin ([`Db::may_write`]).
    writes: AtomicBool,
    store: store::Db,
    slots: Arc<Semaphore>,
    state: Mutex<In>,
    /// A worker is being started, or the database is rewritten: connections wait.
    starting: Arc<tokio::sync::Mutex<()>>,
    /// Who holds that waits for the node to have room for a worker.
    no_room: AtomicBool,
    /// One commit at a time.
    commits: tokio::sync::Mutex<()>,
    /// `users` became zero, or more.
    used: Notify,
    meter: Arc<dyn Fn(Used) + Send + Sync>,
}

/// What a request did, for metering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Used {
    pub queries: u64,
    pub rows_read: u64,
    pub rows_written: u64,
    pub commits: u64,
    /// Processor time that statements had in the worker, in microseconds.
    pub work_us: u64,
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

impl In {
    /// The database's size.
    fn pages(&self) -> u32 {
        self.snapshots.values().next_back().expect("there is always one").pages()
    }
}

/// A connection in the worker.
struct Link {
    id: u64,
    /// How many requests it had: the last one's number.
    requests: u64,
    socket: BufReader<UnixStream>,
    worker: Arc<Worker>,
    /// Where in the worker's words it is, so that who gives up midway leaves a place to go on from ([`Left`]): so much of the next
    /// frame's head, and what is still to come of the frame before it.
    head: ([u8; 8], usize),
    left: usize,
    /// While a request runs.
    working: Option<Working>,
}

impl Link {
    fn new(id: u64, socket: UnixStream, worker: Arc<Worker>) -> Self {
        Link { id, requests: 0, socket: BufReader::with_capacity(16 << 10, socket), worker, head: Default::default(), left: 0, working: None }
    }

    /// The next frame's lengths: of its message, and of the bytes behind it.
    async fn next(&mut self, max_raw: usize) -> Result<(usize, usize), Error> {
        while self.head.1 < 8 {
            match self.socket.read(&mut self.head.0[self.head.1..]).await {
                Ok(n) if n > 0 => self.head.1 += n,
                _ => return Err(CRASHED),
            }
        }
        let (message, raw) = wire::reply_lengths(self.head.0, max_raw).map_err(|_| CRASHED)?;
        (self.head.1, self.left) = (0, message + raw);
        Ok((message, raw))
    }

    /// So many bytes of the frame. (The buffer grows with what arrives, not with what was announced.)
    async fn part(&mut self, n: usize) -> Result<Vec<u8>, Error> {
        let mut buf = Vec::new();
        while buf.len() < n {
            match (&mut self.socket).take((n - buf.len()) as u64).read_buf(&mut buf).await {
                Ok(got) if got > 0 => self.left -= got,
                _ => return Err(CRASHED),
            }
        }
        Ok(buf)
    }

    /// What its request had cost, which its worker says last, also to nobody. The rest isn't looked at, nor kept.
    async fn cost(&mut self, max_raw: usize) -> Result<Cost, Error> {
        loop {
            while self.left > 0 {
                let there = self.socket.fill_buf().await.map_err(|_| CRASHED)?.len().min(self.left);
                if there == 0 {
                    return Err(CRASHED);
                }
                self.socket.consume(there);
                self.left -= there;
            }
            let (message, _) = self.next(max_raw).await?;
            if message <= SHORT
                && let FromWorker::End { cost, .. } = wire::decode(&self.part(message).await?).map_err(|_| CRASHED)?
            {
                return Ok(cost);
            }
        }
    }
}

/// The end of what counts is never longer: a state, and an error's message.
const SHORT: usize = 2 * wire::MAX_ERROR;

/// What a worker says that a request cost, which a tenant's code can be in: no more than `time` allows.
fn believed(cost: Cost, time: Duration) -> Used {
    let most = (time.as_micros() as u64 + 1).saturating_mul(ROWS_A_MICROSECOND);
    Used { rows_read: cost.rows_read.min(most), rows_written: cost.rows_written.min(most), ..Used::default() }
}

/// Somebody waits for room for a worker as long as this is kept.
struct Taken<'a>(&'a AtomicBool);

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        self.0.store(false, Relaxed);
    }
}

impl Db {
    /// `store` is this database's alone: nothing else writes to it. Whoever opened it closes it, after this, and gives both up
    /// once [`store::Db::lost`] says so: from then on every answer is an error.
    ///
    /// `meter` hears of all that is done with it: each statement once it ended, failed ones too. One whose client left counts for
    /// what it had done. Where its process had to be ended nobody knows what it read, and its working time counts alone. (It's told
    /// under locks of this database's, and also when that is dropped: it calls nothing of it, and needs no runtime that may be gone.)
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
        Ok(Arc::new(Db { pool: pool.clone(), who: Mutex::new(who), most: AtomicU32::new(pool.cfg.limits.max_pages), stopped: AtomicBool::new(false), writes: AtomicBool::new(true), store, slots, state: Mutex::new(state), starting: Arc::default(), no_room: AtomicBool::new(false), commits: Default::default(), used: Notify::new(), meter: Arc::new(meter) }))
    }

    /// The meter, for working time alone.
    fn tell(&self) -> Tell {
        let meter = self.meter.clone();
        Arc::new(move |work_us| meter(Used { work_us, ..Used::default() }))
    }

    /// For whom what this database takes is held.
    pub fn who(&self) -> Who {
        self.who.lock().clone()
    }

    /// What it takes from now on is counted for `who`: its account, or that one's plan, is another. (What is held stays where it was
    /// counted.)
    pub fn counts_for(&self, who: Who) {
        *self.who.lock() = who;
    }

    /// What counts the bytes that rolld holds of what its clients sent ([`Pool::memory`]).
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

    /// By how many bytes it may get larger than it is; `None`: by any. Beyond that SQLite says `SQLITE_FULL` to what needs more pages;
    /// reads, deletes and drops go on, and what those free can be written again. From the next statement on, for as long as this is open.
    pub fn may_grow(&self, by: Option<u64>) {
        let max = self.limits().max_pages;
        let Some(by) = by else {
            self.stopped.store(false, Relaxed);
            return self.most.store(max, Relaxed);
        };
        // (Said again and again it stays where it is.)
        if self.stopped.swap(by == 0, Relaxed) && by == 0 {
            return;
        }
        let more = u32::try_from(by / PAGE as u64).unwrap_or(u32::MAX);
        // (A delete may need a page before it frees some, so there are a few more, up to the next multiple: what has reached that has
        // no more the next time it's opened. An empty one has them too: to SQLite no pages at all would be no bound.)
        let most = self.state.lock().pages().saturating_add(more).max(1).checked_next_multiple_of(16);
        self.most.store(most.unwrap_or(u32::MAX).min(max - 1), Relaxed);
    }

    /// Whether anything may be written. If not, every statement that would begin to write is refused (`SQLITE_READONLY`), whatever it
    /// writes, and an import too; reads go on, and so does a write transaction that has begun, to its end. From the next statement on,
    /// for as long as this is open. It answers before [`Db::may_grow`] does.
    pub fn may_write(&self, write: bool) {
        self.writes.store(write, Relaxed);
    }

    /// The most bytes behind a worker's message.
    fn max_raw(&self) -> usize {
        (self.pool.cfg.limits.stage_bytes as usize + 2 * PAGE).max(FRAME)
    }

    /// The most pages it may have now.
    pub fn most_pages(&self) -> u32 {
        self.most.load(Relaxed)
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
        self.connect_for(&Told::default()).await
    }

    /// The same for whoever has one connection after the other: `told` keeps what each of them said.
    pub async fn connect_for(self: &Arc<Self>, told: &Told) -> Result<Conn, Error> {
        let slot = tokio::time::timeout(self.pool.cfg.wait, self.slots.clone().acquire_owned()).await.map_err(|_| Error::Busy("the database has too many connections in use"))?.expect("never closed");
        // (An import that begins now waits for those who are here, not for those who come.)
        let until = Instant::now() + self.pool.cfg.wait;
        drop(self.start(until).await?);
        // From here on the database is in use, so that it isn't closed under it.
        let user = User::new(self)?;
        let link = self.link(until).await?;
        Ok(Conn::new(link, user, Some(slot), told.clone()))
    }

    /// One at a time starts the worker, or changes the database.
    async fn start(&self, until: Instant) -> Result<tokio::sync::OwnedMutexGuard<()>, Error> {
        tokio::time::timeout_at(until, self.starting.clone().lock_owned()).await.map_err(|_| match self.no_room.load(Relaxed) {
            // (They hear what the one who waits hears.)
            true => Error::Full(Full::Node),
            false => Error::Busy("the database is being changed"),
        })
    }

    async fn link(&self, until: Instant) -> Result<Link, Error> {
        loop {
            let link = self.state.lock().idle.pop();
            let Some(link) = link else { break };
            // (A socket with nothing to say is a worker that's there.)
            if !link.worker.dead() && matches!(link.socket.get_ref().try_read(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock) {
                return Ok(link);
            }
            link.worker.kill();
        }
        let _one = self.start(until).await?;
        let mut again = true;
        loop {
            let worker = self.state.lock().worker.clone().filter(|w| !w.dead());
            let worker = match worker {
                Some(w) => w,
                None => {
                    self.no_room.store(true, Relaxed);
                    let taken = Taken(&self.no_room);
                    let w = Arc::new(self.pool.take(&self.who(), self.tell(), until).await?);
                    drop(taken);
                    let mut s = self.state.lock();
                    // (It may have been closed meanwhile. From here on `close` ends this one too.)
                    if s.closed {
                        return Err(Error::Closed);
                    }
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
            let socket = worker.connect(id);
            if self.state.lock().closed {
                return Err(Error::Closed);
            }
            match socket {
                Ok(socket) => return Ok(Link::new(id, socket, worker)),
                Err(_) if again => again = false,
                Err(e) => return Err(Error::Start(e)),
            }
        }
    }

    /// Returns once nobody has used the database for `after`.
    pub async fn idle(&self, after: Duration) {
        loop {
            let (used, tight) = (self.used.notified(), self.pool.tight.unused.notified());
            let (users, last) = {
                let s = self.state.lock();
                (s.users + s.awake, s.last_used)
            };
            if users > 0 {
                used.await;
                continue;
            }
            // (At once if somebody needs the memory of workers that nobody uses.)
            if last.elapsed() >= after || self.pool.tight.is() {
                return;
            }
            tokio::select! {
                _ = used => {}
                _ = tight => {}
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
        if !self.writes.load(Relaxed) {
            return Err(SqlError { code: 8, message: wire::NO_WRITES.into() }.into());
        }
        let one = self.start(Instant::now() + self.pool.cfg.wait).await?;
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
        // (SQLite said so already, unless it's not itself any more.)
        if count > self.most_pages() && count > self.state.lock().pages() {
            return Ok(Err(wire::FULL.into()));
        }
        let (writer, pages) = match (writer, images(pages, raw, count)) {
            (Ok(w), Ok(p)) => (w, p),
            (Err(e), _) | (_, Err(e)) => return Ok(Err(e)),
        };
        let version = match writer.commit(pages, count).await {
            Ok(c) => c.version,
            Err(e @ store::Error::Unknown) => return Err(unsure(e)),
            Err(e) => return Ok(Err(refused(e))),
        };
        (self.meter)(Used { commits: 1, ..Used::default() });
        let newest = self.store.newest().map_err(unsure)?;
        let in_use: HashSet<Version> = in_use.into_iter().collect();
        let mut s = self.state.lock();
        // (A connection may begin to read `base` until the worker hears of the new version.)
        s.snapshots.retain(|v, _| *v == base || in_use.contains(v));
        s.snapshots.insert(version, newest);
        Ok(Ok(version))
    }

    async fn stored(&self, version: Version) -> Result<(), Error> {
        tokio::time::timeout(self.pool.cfg.settle, self.store.durable(version)).await.map_err(|_| Error::Unsure)?.map_err(unsure)
    }
}

/// What the store says of a commit that it had.
fn unsure(e: store::Error) -> Error {
    tracing::warn!(error = %e, "whether a commit is stored isn't known");
    Error::Unsure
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
        let worker = Arc::new(db.pool.take(&db.who(), db.tell(), Instant::now() + db.pool.cfg.wait).await?);
        worker.order(Order::Start { version: self.version() + 1, pages: count }, None).map_err(Error::Start)?;
        let socket = worker.connect(1).map_err(Error::Start)?;
        let link = Link::new(1, socket, worker);
        let mut c = Conn::new(link, User::new(&db)?, None, Told::default());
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
    /// Nothing ran on it since `connect`: what its user's counts are.
    fresh: Option<Counts>,
    /// Those that went along with the request that runs.
    gave: Option<Counts>,
    read_only: bool,
    /// Every page it reads is the writer's: a database that is about to be there ([`Rewrite::ask`]).
    whole: bool,
    /// How much its answer may still take. The worker keeps to it by itself; one that doesn't is ended.
    room: usize,
    /// The memory that is there for it, and which of the pool's parts for answers that is from.
    purse: Option<Hold>,
    step: usize,
    /// Its rows as they come, and what counts the one that isn't whole yet.
    rows: wire::Rows,
    begun: Option<Hold>,
    /// What it writes is taken: that was allowed when its transaction began, or is.
    writes: bool,
    /// The request that runs has handed a commit over.
    handed: bool,
    /// The database's size in pages after its last commit.
    pages: Option<u32>,
    /// Everything it read or wrote, and other connections before it.
    told: Told,
    /// When its worker is told to stop the request, and when it's ended because it didn't.
    stop_at: Instant,
    kill_at: Instant,
    /// While others had their turn it stood still, which doesn't count: both are later by that, but no more than by the request's
    /// own time again.
    turns: Turns,
    /// So much later was it, and the requests before it that nobody asked about yet; and how much that may be ([`Conn::may_wait`]).
    waited: Duration,
    may_wait: Duration,
    /// It was told.
    stopped: bool,
    user: User,
    slot: Option<OwnedSemaphorePermit>,
}

/// What a request's time doesn't count.
#[derive(Clone, Copy, Default)]
struct Turns {
    /// How long its worker had stood still when it began, or when more was last given for that.
    stood: Duration,
    /// How much later its end may still become.
    left: Duration,
}

impl Turns {
    /// How much later it ends for what its worker stood still meanwhile.
    fn later(&mut self, worker: &Worker) -> Duration {
        let stood = worker.stood();
        let more = (stood - self.stood).min(self.left);
        (self.stood, self.left) = (stood, self.left - more);
        more
    }
}

/// What a client can have heard of: the newest version that each connection made for it ([`Db::connect_for`]) read or wrote. They
/// write it here themselves, so it stays whatever becomes of them.
#[derive(Clone, Default)]
pub struct Told(Arc<Mutex<Heard>>);

#[derive(Default)]
struct Heard {
    /// (More than one if the database slept in between, and is another [`Db`] since.)
    newest: Vec<(Arc<Db>, Version)>,
    committed: bool,
}

impl Told {
    /// The client's next request begins.
    pub fn begin(&self) {
        self.0.lock().committed = false;
    }

    /// Whether something was committed since then: from there on "nothing was done" isn't true of the request.
    pub fn committed(&self) -> bool {
        self.0.lock().committed
    }

    fn add(&self, db: &Arc<Db>, version: Version) {
        // (A worker can say anything. It has read nothing newer than what there is.)
        let version = version.min(db.state.lock().snapshots.last_key_value().map_or(0, |(v, _)| *v));
        let all = &mut self.0.lock().newest;
        match all.iter_mut().find(|(d, _)| Arc::ptr_eq(d, db)) {
            Some((_, newest)) => *newest = version.max(*newest),
            None => all.push((db.clone(), version)),
        }
    }

    /// Returns once all of it is stored: only then may the client hear of it.
    pub async fn settle(&self) -> Result<(), Error> {
        let all = self.0.lock().newest.clone();
        for (db, version) in &all {
            db.stored(*version).await?;
        }
        self.0.lock().newest.retain(|(db, version)| !all.iter().any(|(d, v)| Arc::ptr_eq(d, db) && v >= version));
        Ok(())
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
    fn new(link: Link, user: User, slot: Option<OwnedSemaphorePermit>, told: Told) -> Self {
        let now = Instant::now();
        let state = State { autocommit: true, ..State::default() };
        Conn { link: Some(link), writer: None, state, busy: false, began: now, counts: false, fresh: Some(Counts::default()), gave: None, read_only: true, whole: false, room: 0, purse: None, step: 0, rows: Default::default(), begun: None, writes: true, handed: false, pages: None, told, stop_at: now, kill_at: now, turns: Turns::default(), waited: Duration::ZERO, may_wait: Duration::MAX, stopped: false, user, slot }
    }

    /// Its user had another before, which had come to these counts: this one goes on from there. (Before anything runs on it.)
    pub fn go_on_from(&mut self, counts: Counts) {
        (self.fresh, self.state.counts) = (Some(counts), counts);
    }

    /// How the last request left it.
    pub fn state(&self) -> State {
        self.state
    }

    /// The next requests don't end later than that for others' turns: what is left to whoever gives several of them a time together.
    pub fn may_wait(&mut self, most: Duration) {
        self.may_wait = most;
    }

    /// How long its requests stood still while others had their turn, since this was asked last: whoever gives several of them a time
    /// together adds that.
    pub fn waited(&mut self) -> Duration {
        std::mem::take(&mut self.waited)
    }

    /// What its worker may use.
    pub fn limits(&self) -> &crate::Limits {
        self.user.0.limits()
    }

    /// The database's size in pages after the last commit that this connection made, or that may have been made: one that was handed
    /// over counts. `None`: there was none.
    pub fn committed(&self) -> Option<u32> {
        self.pages
    }

    /// Run a statement and gather its answer, which has at most `Limits::answer_bytes`.
    pub async fn execute(&mut self, statement: Statement, bounds: Bounds) -> Result<Answer, Error> {
        let bounds = Bounds { answer_bytes: bounds.answer_bytes.min(self.limits().answer_bytes), ..bounds };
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

    /// Run a statement whose rows come one after the other, with [`Conn::next`] up to its `End`. Its text and values are the
    /// caller's to count, until this returns.
    ///
    /// The room for its answer is kept for the next statement, whose answer may be part of the same. [`Conn::rest`] gives it back.
    pub async fn start(&mut self, statement: Statement, bounds: Bounds) -> Result<(), Error> {
        self.room = usize::try_from(bounds.answer_bytes).unwrap_or(usize::MAX);
        self.need(FRAME, Instant::now() + self.user.0.pool.cfg.wait).await?;
        let (fresh, most, write) = self.now();
        self.request(ToWorker::Execute { statement, bounds, fresh, most, write }, bounds).await
    }

    /// What goes along with a request: its user's counts, if it's the first; the most pages; and whether it may begin to write.
    fn now(&mut self) -> (Option<Counts>, u32, bool) {
        let db = &self.user.0;
        // (A transaction that writes keeps what it was told when it began.)
        self.writes = db.writes.load(Relaxed) || (self.writes && self.state.writing);
        self.gave = std::mem::take(&mut self.fresh);
        (self.gave, db.most_pages(), self.writes)
    }

    /// Run every statement of a text; the first that fails ends it.
    pub async fn sequence(&mut self, sql: String, bounds: Bounds) -> Result<Ran, Error> {
        let (fresh, most, write) = self.now();
        self.request(ToWorker::Sequence { sql, bounds, fresh, most, write }, bounds).await?;
        match self.done().await? {
            Done::Ran(ran) => Ok(ran),
            Done::Described(_) => Err(self.lose()),
        }
    }

    pub async fn describe(&mut self, sql: String) -> Result<Description, Error> {
        let (fresh, ..) = self.now();
        self.request(ToWorker::Describe { sql, fresh }, Bounds { read_only: true, time_ms: 10_000, answer_bytes: 0, truncate: false }).await?;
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
        self.told.settle().await
    }

    /// An answer is over, or a piece of one that is told as it comes: its room is for others. (What was given out with rows stays
    /// counted by that.)
    pub fn rest(&mut self) {
        self.purse = None;
    }

    /// Room for `n` bytes more of the answer. If there isn't enough left it waits in turn for the next larger part, which has
    /// all that the answer may still take, or is followed by one that has.
    async fn need(&mut self, n: usize, until: Instant) -> Result<(), Error> {
        let has = self.purse.as_ref().map(Hold::size);
        if has.is_some_and(|has| has >= n) {
            return Ok(());
        }
        let db = &self.user.0;
        let next = if has.is_some() { self.step + 1 } else { 0 };
        let (step, lane) = db.pool.answers.iter().enumerate().skip(next).find(|(_, lane)| lane.size >= n).ok_or(Error::Full(Full::Database))?;
        let _waits = has.map(|_| lane.waiting.take(&db.who(), 1)).transpose()?;
        let size = self.room.saturating_add(FRAME).min(lane.size).max(n);
        self.purse = Some(lane.room.wait(&db.who(), size, until).await?);
        self.step = step;
        Ok(())
    }

    async fn request(&mut self, mut message: ToWorker, bounds: Bounds) -> Result<(), Error> {
        const LOST: Error = Error::Lost("the connection was lost, and its transaction rolled back");
        // (A worker that is to be ended still answers for a moment: with what a database was before it was restored, say.)
        if self.link.as_ref().is_some_and(|link| link.worker.dead()) {
            self.lose();
            return Err(LOST);
        }
        let Some(link) = &mut self.link else { return Err(LOST) };
        if self.busy {
            return Err(self.lose());
        }
        // (Its copy on the way to the worker.)
        let size = match &message {
            ToWorker::Execute { statement: Statement { sql, .. }, .. } | ToWorker::Sequence { sql, .. } | ToWorker::Describe { sql, .. } => sql.len().min(STORED),
            _ => 0,
        };
        let db = &self.user.0;
        let _held = db.pool.moving.wait(&db.who(), size, Instant::now() + db.pool.cfg.wait).await?;
        // (Its own clock doesn't know when it stood still: it's told here when its time is over.)
        if let ToWorker::Execute { bounds, .. } | ToWorker::Sequence { bounds, .. } = &mut message {
            bounds.time_ms *= 2;
        }
        let frame = wire::header(&message, 0).map_err(|_| SqlError { code: 18, message: "the statement and its values are too large".into() })?;
        self.busy = true;
        self.began = Instant::now();
        self.counts = matches!(&message, ToWorker::Execute { statement: Statement { want_rows: true, .. }, .. } | ToWorker::Sequence { .. });
        self.read_only = bounds.read_only;
        self.room = usize::try_from(bounds.answer_bytes).unwrap_or(usize::MAX);
        (self.rows, self.begun, self.handed) = Default::default();
        self.stop_at = self.began + Duration::from_millis(bounds.time_ms);
        self.kill_at = self.stop_at + GRACE;
        self.stopped = false;
        self.turns = Turns { stood: link.worker.stood(), left: Duration::from_millis(bounds.time_ms).min(self.may_wait) };
        link.requests += 1;
        (link.working, self.stopped) = (None, false);
        let payer = Arc::downgrade(db);
        link.working = Some(Working::new(&link.worker, link.id, link.requests, self.stop_at, self.turns.left, || Box::new(move || Some(payer.upgrade()?.who()))));
        drop(message);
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
            // (What it read is counted when its worker says it: see [`Left`]. One that has to be ended says nothing.)
            let work_us = self.link.as_ref().map_or(0, |l| l.worker.worked(self.began.elapsed()));
            (self.user.0.meter)(Used { queries: self.counts as u64, work_us, ..Used::default() });
        }
    }

    /// Give up a request that runs, and with it the connection and whatever transaction it has open, but not what others do with
    /// its worker. The request has until its end to stop (or a moment, if that is over), and keeps its place among the
    /// connections until then.
    fn leave(&mut self) {
        self.cut_off();
        let Some(link) = self.link.take() else { return };
        let left = Left { link, kill_at: self.kill_at.max(Instant::now() + GRACE), began: self.began, db: self.user.0.clone(), _user: User::new(&self.user.0), slot: self.slot.take() };
        self.writer = None;
        self.state = State { autocommit: true, version: self.state.version, ..State::default() };
        left.go();
    }

    /// What the worker did can't be trusted, or it doesn't answer.
    #[track_caller]
    fn lose(&mut self) -> Error {
        self.cut_off();
        if let Some(link) = self.link.take() {
            if !link.worker.dead() {
                tracing::warn!(database = self.user.0.store.id(), at = %std::panic::Location::caller(), "SQLite's process was given up, or had ended: the database's connections are lost");
            }
            link.worker.kill();
        }
        self.writer = None;
        self.state = State { autocommit: true, version: self.state.version, ..State::default() };
        if self.handed { Error::Unsure } else { CRASHED }
    }

    /// The next message for a client; what the worker asks for meanwhile is served.
    async fn message(&mut self) -> Result<Said, Error> {
        if !self.busy {
            return Err(self.lose());
        }
        // (Without its worker it's lost, which `serve` says.)
        let running = self.link.as_ref().map(|l| (l.worker.clone(), Order::Interrupt { id: l.id, request: l.requests }));
        let (mut stop_at, mut kill_at, mut stopped, mut turns, mut waited) = (self.stop_at, self.kill_at, self.stopped, self.turns, self.waited);
        let served = {
            let mut served = std::pin::pin!(self.serve());
            loop {
                if let Ok(r) = tokio::time::timeout_at(if stopped { kill_at } else { stop_at }, &mut served).await {
                    break Ok(r);
                }
                let later = running.as_ref().map_or(Duration::ZERO, |(worker, _)| turns.later(worker));
                if !later.is_zero() {
                    (stop_at, kill_at) = (stop_at + later, kill_at + later);
                    waited += if stopped { Duration::ZERO } else { later };
                } else if stopped {
                    break Err(());
                } else {
                    // Its time is over. It is asked to stop, and gets a moment for that.
                    if let Some((worker, order)) = &running {
                        let _ = worker.order(*order, None);
                        // (Counted from now if nobody has asked for its rows in a while. Standing still isn't stopping either.)
                        kill_at = kill_at.max(Instant::now() + GRACE);
                        turns = Turns { stood: worker.stood(), left: GRACE };
                    }
                    stopped = true;
                }
            }
        };
        if !self.busy && !stopped {
            waited += running.map_or(Duration::ZERO, |(worker, _)| turns.later(&worker));
        }
        (self.stop_at, self.kill_at, self.stopped, self.turns, self.waited) = (stop_at, kill_at, stopped, turns, waited);
        match served {
            Ok(Ok(m)) => Ok(m),
            Ok(Err(e @ (Error::Storage(_) | Error::Unsure))) => {
                self.lose();
                Err(e)
            }
            // (Not `Full`, which says that nothing ran.)
            Ok(Err(Error::Full(_))) => {
                self.leave();
                Err(NO_ROOM)
            }
            Ok(Err(_)) => Err(self.lose()),
            // (A commit was on its way, and still is.)
            Err(_) if self.link.is_none() => {
                self.lose();
                Err(Error::Unsure)
            }
            Err(_) => {
                self.lose();
                Err(Error::Lost("the statement didn't stop when its time was over, and SQLite's process was ended: whether it changed something isn't known"))
            }
        }
    }

    /// Until when a request that runs may wait for something of rolld's.
    fn patience(&self) -> Instant {
        // (Not until its worker is ended because it doesn't stop: it's rolld that it waits for.)
        if self.stopped { Instant::now() } else { self.stop_at }
    }

    /// Room for `n` bytes on their way from or to the worker.
    async fn moving(&self, n: usize) -> Result<Hold, Error> {
        let db = &self.user.0;
        Ok(db.pool.moving.wait(&db.who(), n, self.patience()).await?)
    }

    /// So many bytes of the worker's frame.
    async fn part(&mut self, n: usize) -> Result<Vec<u8>, Error> {
        self.link.as_mut().ok_or(CRASHED)?.part(n).await
    }

    async fn serve(&mut self) -> Result<Said, Error> {
        loop {
            let max_raw = self.user.0.max_raw();
            let (length, raw) = self.link.as_mut().ok_or(CRASHED)?.next(max_raw).await?;
            let mut held = self.moving(length.saturating_mul(DECODED)).await?;
            let message = wire::decode(&self.part(length).await?).map_err(|_| CRASHED)?;
            if let FromWorker::Rows { version } = message {
                drop(held);
                let (rows, hold) = self.rows(raw).await?;
                self.state.version = version;
                self.told.add(&self.user.0, version);
                if rows.is_empty() {
                    continue;
                }
                return Ok(Said::Rows(rows, hold));
            }
            held.join(self.moving(raw).await?);
            let raw = Bytes::from(self.part(raw).await?);
            let answer = match message {
                FromWorker::Need { version, staged, pages } if pages.len() <= MAX_READ => {
                    // (Its answer, as it's read and as it's sent.)
                    held.join(self.moving(2 * PAGE * pages.len()).await?);
                    self.read(version, staged, &pages).await.map(|raw| (ToWorker::Pages, raw))
                }
                FromWorker::Stage { base, pages } => self.stage(base, &pages, raw).await.map(|()| (ToWorker::Pages, vec![])),
                FromWorker::Abandon => {
                    self.writer = None;
                    continue;
                }
                FromWorker::Commit { base, count, pages, in_use } => {
                    let writer = self.writer(base).await;
                    let (user, link, told) = (User::new(&self.user.0)?, self.link.take().ok_or(CRASHED)?, self.told.clone());
                    // (From here on it may be there, also if nobody waits for the answer.)
                    let before = (self.handed, self.pages);
                    (self.handed, self.pages) = (true, Some(count));
                    // To its end, even if nobody waits for this connection any more: the worker must hear what became of it, and what
                    // it wrote counts.
                    let (to, whole) = tokio::sync::oneshot::channel();
                    let mut left = Handed(Some(Left { link, kill_at: self.kill_at, began: self.began, db: self.user.0.clone(), _user: User::new(&self.user.0), slot: self.slot.take() }));
                    let whole_commit = async move {
                        let _held = held;
                        let answer = match user.0.commit(writer, base, count, &pages, in_use, raw).await? {
                            Ok(version) => {
                                told.add(&user.0, version);
                                told.0.lock().committed = true;
                                ToWorker::Committed { version }
                            }
                            Err(message) => ToWorker::Refused { message },
                        };
                        let frame = wire::header(&answer, 0).map_err(|_| CRASHED)?;
                        left.0.as_mut().ok_or(CRASHED)?.link.socket.get_mut().write_all(&frame).await.map_err(|_| CRASHED)?;
                        Ok::<_, Error>((left, matches!(answer, ToWorker::Committed { .. })))
                    };
                    // (Whether nobody waits for it, or nobody looks any more once it's there: then it's dropped.)
                    tokio::spawn(async move { _ = to.send(whole_commit.await) });
                    let (mut left, handed) = whole.await.map_err(|_| CRASHED)??;
                    let left = left.0.take().ok_or(CRASHED)?;
                    (self.link, self.slot) = (Some(left.link), left.slot);
                    if !handed {
                        (self.handed, self.pages) = before;
                    }
                    continue;
                }
                FromWorker::Columns(columns) => {
                    drop(held);
                    let size = columns_size(&columns);
                    self.need(size, self.patience()).await?;
                    // (Longer names than there's room for, of an answer that may be cut short, leave none for rows.)
                    self.room = self.room.saturating_sub(size);
                    return Ok(Said::Columns(columns, self.purse.as_mut().ok_or(CRASHED)?.split(size)));
                }
                FromWorker::End { result, state, cost } => {
                    if !self.rows.whole() {
                        return Err(CRASHED);
                    }
                    let time = self.began.elapsed();
                    let work_us = self.link.as_ref().map_or(0, |l| l.worker.worked(time));
                    (self.user.0.meter)(Used { queries: self.counts as u64, work_us, ..believed(cost, time) });
                    self.state = state;
                    if state.not_begun && let Some(gave) = self.gave.take() {
                        (self.fresh, self.state.counts) = (Some(gave), gave);
                    }
                    self.told.add(&self.user.0, state.version);
                    self.busy = false;
                    if let Some(link) = &mut self.link {
                        link.working = None;
                    }
                    if state.autocommit && !self.whole {
                        self.writer = None;
                    }
                    return Ok(Said::End(result));
                }
                FromWorker::Need { .. } | FromWorker::Rows { .. } => return Err(CRASHED),
            };
            let (message, raw) = answer.unwrap_or_else(|message| (ToWorker::Refused { message }, vec![]));
            let mut frame = wire::header(&message, raw.len()).map_err(|_| CRASHED)?;
            frame.extend(raw);
            self.link.as_mut().ok_or(CRASHED)?.socket.get_mut().write_all(&frame).await.map_err(|_| CRASHED)?;
        }
    }

    /// The rows that are whole with the next frame of them, of `raw` bytes. What they take is there before they are, and beside
    /// it what the frame itself takes.
    async fn rows(&mut self, raw: usize) -> Result<(Vec<Vec<Value>>, Hold), Error> {
        if raw > FRAME {
            return Err(CRASHED);
        }
        self.need(raw, self.patience()).await?;
        let bytes = self.part(raw).await?;
        let (mut left, mut rows, mut hold) = (&bytes[..], vec![], self.begun.take());
        loop {
            let purse = self.purse.as_mut().ok_or(CRASHED)?;
            let there = purse.size().saturating_sub(raw);
            let mut room = there.min(self.room);
            let (more, enough) = self.rows.read(&mut left, &mut room).map_err(|_| CRASHED)?;
            let took = there.min(self.room) - room;
            self.room -= took;
            let its = purse.split(took);
            match &mut hold {
                Some(hold) => hold.join(its),
                none => *none = Some(its),
            }
            rows.extend(more);
            if enough {
                break;
            }
            // Larger than the answer may be: a worker of SQLite's own keeps to that.
            if there - took >= self.room {
                return Err(CRASHED);
            }
            let n = purse.size() + 1;
            self.need(n, self.patience()).await?;
        }
        let mut hold = hold.ok_or(CRASHED)?;
        self.begun = Some(hold.split(self.rows.cost()));
        Ok((rows, hold))
    }

    async fn read(&self, version: Version, staged: bool, pages: &[u32]) -> Result<Vec<u8>, String> {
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
        // (SQLite said so already, unless it's not itself any more.)
        if !self.writes {
            return Err(wire::NO_WRITES.into());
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
        if self.busy {
            // Nobody waits for the answer.
            return self.leave();
        }
        let Some(link) = self.link.take() else { return };
        let mut s = self.user.0.state.lock();
        let current = s.worker.as_ref().is_some_and(|w| Arc::ptr_eq(w, &link.worker) && !w.dead());
        if current && self.state.autocommit && !self.state.session {
            s.idle.push(link);
        }
    }
}

/// A connection that was given up while something ran on it.
struct Left {
    link: Link,
    kill_at: Instant,
    began: Instant,
    db: Arc<Db>,
    _user: Result<User, Error>,
    slot: Option<OwnedSemaphorePermit>,
}

/// One whose commit is on its way: whoever waits for that takes it. If nobody does, it's left.
struct Handed(Option<Left>);

impl Drop for Handed {
    fn drop(&mut self) {
        if let Some(left) = self.0.take() {
            Left { kill_at: left.kill_at.max(Instant::now() + GRACE), ..left }.go();
        }
    }
}

impl Left {
    fn go(self) {
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => drop(rt.spawn(self.end())),
            Err(_) => self.link.worker.kill(),
        }
    }

    async fn end(mut self) {
        let _ = self.link.worker.order(Order::Interrupt { id: self.link.id, request: self.link.requests }, None);
        let _ = self.link.socket.get_mut().shutdown().await;
        let left = Instant::now();
        let worker = self.link.worker.clone();
        let mut turns = Turns { stood: worker.stood(), left: GRACE };
        // What it did for nobody counts as if somebody had waited, or whoever leaves just before the end would read for nothing.
        let mut cost = Cost::default();
        let ends = async {
            if let Ok(c) = self.link.cost(self.db.max_raw()).await {
                cost = c;
            }
            // Once its thread closes the socket it has stopped.
            tokio::io::copy(&mut self.link.socket, &mut tokio::io::sink()).await
        };
        let stopped = {
            let mut ends = std::pin::pin!(ends);
            loop {
                match tokio::time::timeout_at(self.kill_at, &mut ends).await {
                    Ok(_) => break true,
                    // (Not for what it stood still.)
                    Err(_) => match turns.later(&worker) {
                        Duration::ZERO => break false,
                        later => self.kill_at += later,
                    },
                }
            }
        };
        let used = Used { work_us: self.link.worker.worked(left.elapsed()), ..believed(cost, self.began.elapsed()) };
        if used != Used::default() {
            (self.db.meter)(used);
        }
        if !stopped {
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

/// An error of the store on its way to a client through SQLite. Its cause is for the log only.
fn refused(e: store::Error) -> String {
    if matches!(e, store::Error::Busy) {
        return wire::BUSY.into();
    }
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
