//! A database in use, and its connections.

use crate::control::Order;
use crate::process::{Pool, Worker};
use crate::store::{self, Snapshot, Writer};
use crate::wire::{self, Bounds, Column, Description, Done, FromWorker, MAX_READ, PAGE, Ran, SqlError, State, Statement, ToWorker, Value, Version};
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
    /// The database isn't open here any more: open it again.
    #[error("the database was closed")]
    Closed,
    /// The connection is gone, and with it the transaction it had open.
    #[error("{0}")]
    Lost(&'static str),
    /// Object storage is slow, or away.
    #[error("object storage didn't answer in time: whether the last changes are kept isn't known")]
    Unsure,
    #[error("SQLite's process couldn't be started: {0}")]
    Start(#[source] io::Error),
    #[error(transparent)]
    Storage(#[from] store::Error),
}

const CRASHED: Error = Error::Lost("SQLite's process ended: what wasn't committed was rolled back");

/// A database in use here. Its worker starts with the first connection and ends with this.
pub struct Db {
    pool: Arc<Pool>,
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
    last_used: Instant,
    closed: bool,
}

/// A connection in the worker.
struct Link {
    id: u64,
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
        let newest = store.snapshot()?;
        let state = In { worker: None, idle: vec![], snapshots: BTreeMap::from([(newest.version(), newest)]), next: 1, users: 0, last_used: Instant::now(), closed: false };
        Ok(Arc::new(Db { pool: pool.clone(), store, slots: Arc::new(Semaphore::new(pool.cfg.connections)), state: Mutex::new(state), starting: Arc::default(), commits: Default::default(), used: Notify::new(), meter: Box::new(meter) }))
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

    /// A connection of one's own, with no transaction open.
    pub async fn connect(self: &Arc<Self>) -> Result<Conn, Error> {
        let slot = tokio::time::timeout(self.pool.cfg.wait, self.slots.clone().acquire_owned()).await.map_err(|_| Error::Busy("the database has too many connections in use"))?.expect("never closed");
        // (An import that begins now waits for those who are here, not for those who come.)
        drop(tokio::time::timeout(self.pool.cfg.wait, self.starting.lock()).await.map_err(|_| Error::Busy("the database is being changed"))?);
        // From here on the database is in use, so that it isn't closed under it.
        let user = User::new(self)?;
        let link = self.link().await?;
        Ok(Conn { link: Some(link), writer: None, state: State { autocommit: true, ..State::default() }, busy: false, began: Instant::now(), counts: false, fresh: true, read_only: true, kill_at: Instant::now(), user, _slot: slot })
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
                    let w = Arc::new(self.pool.take().await?);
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
                Ok(socket) => return Ok(Link { id, socket: BufReader::with_capacity(16 << 10, socket), worker }),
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
                (s.users, s.last_used)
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
        if s.users > 0 {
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
        Ok(Rewrite { writer, user, _one: one })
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
            Err(e) => return Ok(Err(e.to_string())),
        };
        (self.meter)(Used { commits: 1, ..Used::default() });
        let newest = self.newest().await?;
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

    /// The snapshot of the newest commit, durable or not. (It may have to wait for merges to catch up.)
    async fn newest(&self) -> Result<Snapshot, store::Error> {
        Ok(self.store.write(None, Duration::from_secs(60)).await?.snapshot().clone())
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
    writer: Writer,
    user: User,
    _one: OwnedMutexGuard<()>,
}

impl Rewrite {
    /// The version that it replaces.
    pub fn version(&self) -> Version {
        self.writer.snapshot().version()
    }

    pub async fn put(&mut self, pages: store::Pages) -> Result<(), Error> {
        Ok(self.writer.put(pages).await?)
    }

    /// Returns once it's stored. It goes on to its end whether that is waited for or not.
    pub async fn finish(self, count: u32) -> Result<(), Error> {
        let whole = async move {
            let db = &self.user.0;
            let version = self.writer.commit(vec![], count).await?.version;
            (db.meter)(Used { queries: 1, rows_written: count as u64 * ROWS_A_PAGE, commits: 1, ..Used::default() });
            let newest = db.newest().await?;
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
    kill_at: Instant,
    user: User,
    _slot: OwnedSemaphorePermit,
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
    Columns(Vec<Column>),
    Rows(Vec<Vec<Value>>),
    End(Result<Ran, SqlError>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
    pub ran: Ran,
}

impl Conn {
    /// How the last request left it.
    pub fn state(&self) -> State {
        self.state
    }

    pub async fn execute(&mut self, statement: Statement, bounds: Bounds) -> Result<Answer, Error> {
        self.start(statement, bounds).await?;
        let mut answer = Answer::default();
        loop {
            match self.next().await? {
                Event::Columns(columns) => answer.columns = columns,
                Event::Rows(rows) => answer.rows.extend(rows),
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
        self.request(ToWorker::Execute { statement, bounds, fresh }, bounds.read_only, bounds.time_ms).await
    }

    /// Run every statement of a text; the first that fails ends it.
    pub async fn sequence(&mut self, sql: String, bounds: Bounds) -> Result<Ran, Error> {
        let fresh = std::mem::take(&mut self.fresh);
        self.request(ToWorker::Sequence { sql, bounds, fresh }, bounds.read_only, bounds.time_ms).await?;
        match self.done().await? {
            Done::Ran(ran) => Ok(ran),
            Done::Described(_) => Err(self.lose()),
        }
    }

    pub async fn describe(&mut self, sql: String) -> Result<Description, Error> {
        self.request(ToWorker::Describe { sql }, true, 10_000).await?;
        match self.done().await? {
            Done::Described(d) => Ok(d),
            Done::Ran(_) => Err(self.lose()),
        }
    }

    pub async fn next(&mut self) -> Result<Event, Error> {
        match self.message().await? {
            FromWorker::Columns(columns) => Ok(Event::Columns(columns)),
            FromWorker::Rows { rows, .. } => Ok(Event::Rows(rows)),
            FromWorker::End { result: Ok(Done::Ran(ran)), .. } => Ok(Event::End(Ok(ran))),
            FromWorker::End { result: Err(e), .. } => Ok(Event::End(Err(e))),
            _ => Err(self.lose()),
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

    async fn request(&mut self, message: ToWorker, read_only: bool, time_ms: u64) -> Result<(), Error> {
        let Some(link) = &mut self.link else { return Err(Error::Lost("the connection was lost, and its transaction rolled back")) };
        if self.busy {
            return Err(self.lose());
        }
        let frame = wire::header(&message, 0).map_err(|_| SqlError { code: 18, message: "the statement and its values are too large".into() })?;
        self.busy = true;
        self.began = Instant::now();
        self.counts = matches!(&message, ToWorker::Execute { statement: Statement { want_rows: true, .. }, .. } | ToWorker::Sequence { .. });
        self.read_only = read_only;
        self.kill_at = Instant::now() + Duration::from_millis(time_ms) + GRACE;
        match tokio::time::timeout_at(self.kill_at, link.socket.get_mut().write_all(&frame)).await {
            Ok(Ok(())) => Ok(()),
            _ => Err(self.lose()),
        }
    }

    /// The answer of a request without rows.
    async fn done(&mut self) -> Result<Done, Error> {
        match self.message().await? {
            FromWorker::End { result, .. } => Ok(result?),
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
    async fn message(&mut self) -> Result<FromWorker, Error> {
        if !self.busy {
            return Err(self.lose());
        }
        match tokio::time::timeout_at(self.kill_at, self.serve()).await {
            Ok(Ok(m)) => Ok(m),
            Ok(Err(e @ Error::Storage(_))) => {
                self.lose();
                Err(e)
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

    async fn serve(&mut self) -> Result<FromWorker, Error> {
        loop {
            let max_raw = self.user.0.pool.cfg.limits.stage_bytes as usize + 2 * PAGE;
            let link = self.link.as_mut().ok_or(CRASHED)?;
            let (message, raw) = receive(&mut link.socket, max_raw).await.map_err(|_| CRASHED)?;
            let answer = match message {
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
                FromWorker::Rows { version, .. } => {
                    self.state.version = version;
                    return Ok(message);
                }
                FromWorker::End { state, cost, .. } => {
                    (self.user.0.meter)(Used { queries: self.counts as u64, rows_read: cost.rows_read, rows_written: cost.rows_written, commits: 0 });
                    self.state = state;
                    self.busy = false;
                    if state.autocommit {
                        self.writer = None;
                    }
                    return Ok(message);
                }
                FromWorker::Columns(_) => return Ok(message),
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
        let images = if staged {
            self.writer.as_ref().ok_or("nothing was handed over")?.read(pages).await
        } else {
            let snapshot = self.user.0.state.lock().snapshots.get(&version).cloned().ok_or("that version isn't kept")?;
            snapshot.read(pages).await
        };
        Ok(images.map_err(|e| e.to_string())?.concat())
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
            None => db.store.write(Some(base), db.pool.cfg.wait).await.map_err(|e| e.to_string()),
        }
    }

    async fn stage(&mut self, base: Version, pages: &[u32], raw: Bytes) -> Result<(), String> {
        let pages = images(pages, raw, self.user.0.pool.cfg.limits.max_pages)?;
        let mut writer = self.writer(base).await?;
        writer.put(pages).await.map_err(|e| e.to_string())?;
        self.writer = Some(writer);
        Ok(())
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        let Some(link) = self.link.take() else { return };
        if self.busy {
            // Nobody waits for the answer.
            let _ = link.worker.order(Order::Interrupt { id: link.id }, None);
            self.cut_off();
            return;
        }
        let mut s = self.user.0.state.lock();
        let current = s.worker.as_ref().is_some_and(|w| Arc::ptr_eq(w, &link.worker) && !w.dead());
        if current && self.state.autocommit && !self.state.session {
            s.idle.push(link);
        }
    }
}

/// The pages of a frame, each with its number.
fn images(numbers: &[u32], raw: Bytes, count: u32) -> Result<store::Pages, String> {
    if raw.len() != numbers.len() * PAGE || numbers.iter().any(|n| *n == 0 || *n > count) {
        return Err("the pages don't match their numbers".into());
    }
    Ok(numbers.iter().enumerate().map(|(i, n)| (*n, raw.slice(i * PAGE..(i + 1) * PAGE))).collect())
}

async fn receive(from: &mut BufReader<UnixStream>, max_raw: usize) -> io::Result<(FromWorker, Bytes)> {
    let mut head = [0; 8];
    from.read_exact(&mut head).await?;
    let (message, raw) = wire::lengths(head, max_raw)?;
    // (The buffers grow with what arrives, not with what was announced.)
    let mut part = async |n: usize| {
        let mut buf = Vec::new();
        match (&mut *from).take(n as u64).read_to_end(&mut buf).await? {
            got if got == n => Ok(buf),
            _ => Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
        }
    };
    let message = part(message).await?;
    let raw = part(raw).await?;
    Ok((wire::decode(&message)?, raw.into()))
}
