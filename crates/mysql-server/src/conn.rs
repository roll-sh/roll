//! One client's connection on its database's owner: commands in, results out, asleep in between.

use crate::engine::{Database, Engine, Interrupt, Sent, Session, Settings, SqlError, Start};
use crate::io::{Broken, Input, Io, Wire};
use crate::login::{CHARSET, denied, protocol, try_again};
use crate::node::{Lease, Node, OpenError};
use crate::peers::{Asleep, Connections, Counted, Entry, Why, no_memory};
use crate::results::{Results, Stash};
use crate::resume::{Resume, Rest};
use crate::socket::Link;
use crate::told::tell;
use budget::Full;
use budget::cores::{Gate, Runs, Timed, Took, waited};
use bytes::Bytes;
use futures::future::BoxFuture;
use mysql_proto::auth;
use mysql_proto::command::{BadExecute, Command, Execute};
use mysql_proto::compress::Algorithm;
use mysql_proto::handshake::ChangeUser;
use mysql_proto::response::{self, Change, Column, Ok as Done};
use mysql_proto::value::ParamType;
use mysql_proto::{Error, Value, cap, flag, status, ty, value};
use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::{Mutex, Notify};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// How a connection's stay on this node ended.
pub enum End {
    Closed,
    /// Its database is on `node` now: send `resume` there, then the connection's bytes both ways. It has a place among this node's
    /// connections as before: to be kept for as long as it passes through.
    Elsewhere { node: String, io: Io, resume: Box<Resume>, place: budget::Hold },
}

/// What a statement ends with whose connection somebody killed. No client gets to see it.
pub(crate) const CONNECTION_KILLED: u16 = 1927;
/// How long a client may take to send one command, from its first byte to its last. (Longer if it is long:
/// [`crate::io::Input::recv`].)
const PATIENCE: Duration = Duration::from_secs(120);
/// A session that couldn't sleep, its transaction being open, is asked again after this long.
const AGAIN: Duration = Duration::from_secs(1);
/// Prepared statements the connections of one database may hold on a node (MySQL's
/// `max_prepared_stmt_count`).
const MAX_STATEMENTS: usize = 16_382;

/// What a parameter sent ahead takes beside its bytes.
const PARAM: usize = 80;

struct Conn<E: Engine> {
    // Before `entry` and the lease in it: a session must go before its database.
    life: Life<E>,
    node: Arc<Node<E>>,
    entry: Entry,
    db: String,
    user: String,
    peer: SocketAddr,
    tls: Option<(String, String)>,
    /// The account that is: its host, its id, and how many connections it may have itself.
    host: String,
    account: u64,
    most: u32,
    max_connections: u32,
    capabilities: u32,
    zstd_level: u8,
    wire: Wire,
    settings: Settings,
    statements: HashMap<u32, Statement>,
    /// Parameters sent ahead of their execute, by statement.
    long: HashMap<u32, Long>,
    /// Statements closed while the session slept.
    forgotten: Vec<u32>,
    /// Read on another node, to be run here first.
    first: Bytes,
    /// Of the password it logged in with.
    stamp: [u8; 16],
    /// Who pays was asked just now, at its login or by the node that handed it on: its first wake doesn't ask again.
    payer_known: bool,
    /// What it does, or did last, for the node's log.
    asks: &'static str,
    /// When it last did something: not when it asked whether it is still there.
    used: Instant,
}

enum Life<E: Engine> {
    /// Logged in, without a session yet.
    New { charset: u16, schema: Option<String>, attributes: Vec<(String, String)> },
    Awake { session: Box<<E::Database as Database>::Session>, lease: Lease<E> },
    Asleep(Arc<Asleep>),
    /// Over, or between two of these.
    None,
}

/// What the protocol, not the engine, knows of a prepared statement.
struct Statement {
    params: u16,
    types: Vec<ParamType>,
    cursor: Option<Box<Stash>>,
    /// What `types` take.
    share: Counted,
    _place: Place,
}

impl Statement {
    fn new(params: u16, types: Vec<ParamType>, place: Place) -> Statement {
        let mut s = Statement { params, types, cursor: None, share: place.0.memory(), _place: place };
        // A few bytes each, which came through the limit before.
        let _ = s.count();
        s
    }

    fn count(&mut self) -> Result<(), Full> {
        self.share.set(self.types.capacity() * size_of::<ParamType>())
    }
}

/// Parameters sent ahead of their execute.
struct Long {
    data: BTreeMap<u16, Vec<u8>>,
    bytes: usize,
    /// What they take with their buffers and places in `data`.
    held: usize,
    /// The next execute fails with this: nothing else is ever answered.
    failed: Option<SqlError>,
    share: Counted,
}

/// A prepared statement's place in its database's limit.
struct Place(Arc<Connections>);

impl Place {
    fn take(of: &Arc<Connections>) -> Option<Place> {
        let place = Place(of.clone());
        (of.statements.fetch_add(1, Ordering::SeqCst) < MAX_STATEMENTS).then_some(place)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.statements.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What follows a command.
enum Next {
    Go,
    Close(Option<SqlError>),
    Elsewhere(String, Bytes),
}

/// Why a command has no answer of its own.
enum Stop {
    /// Tell the client, and go on.
    Sql(SqlError),
    Close(Option<SqlError>),
    Elsewhere(String),
}

impl From<SqlError> for Stop {
    fn from(e: SqlError) -> Stop {
        Stop::Sql(e)
    }
}

impl From<Error> for Stop {
    fn from(e: Error) -> Stop {
        Stop::Sql(protocol(e))
    }
}

enum Work<'a> {
    Query(&'a [u8]),
    Execute { statement: u32, params: Vec<Value<'a>>, cursor: bool },
}

impl<E: Engine> Node<E> {
    /// Serve a client [`Node::accept`] logged in, until it leaves or its database is found to be
    /// on another node. `link`: to it.
    pub fn serve(self: &Arc<Self>, io: Io, resume: Resume, link: Link) -> impl Future<Output = End> + Send + use<E> {
        // Allocated until there is a connection: one that sleeps keeps nothing of how it began.
        let made = Box::pin(self.clone().connection(io, resume, link));
        async move {
            let Some(mut conn) = made.await else { return End::Closed };
            // What a command needs is allocated for as long as it runs: a waiting connection is little
            // more than `conn`.
            let runs = conn.runs();
            let mut next = Timed::new(&runs, None, Box::pin(conn.begin())).await;
            conn.slow(&runs.took());
            drop(runs);
            loop {
                if !matches!(next, Next::Go) {
                    return Box::pin(conn.over(next)).await;
                }
                conn.entry.handle.idle(Some(conn.used));
                let mut since = None;
                // (Going to sleep is work too, and no command's.)
                let (came, longest) = steps::longest(std::pin::pin!(conn.idle(&mut since))).await;
                conn.asks = "sleep";
                conn.slow(&Took { longest, ..Took::default() });
                conn.entry.handle.idle(None);
                next = match came {
                    Next::Go => {
                        let runs = conn.runs();
                        let next = Timed::new(&runs, since, Box::pin(conn.command())).await;
                        conn.slow(&runs.took());
                        next
                    }
                    over => over,
                };
            }
        }
    }

    /// `None`: it has no place here, and was told so.
    async fn connection(self: Arc<Self>, io: Io, resume: Resume, link: Link) -> Option<Box<Conn<E>>> {
        let close = CancellationToken::new();
        let mut wire = Wire::new(io, close.clone());
        wire.output.link = link;
        let Resume { id, db, who, user, peer, tls, stamp, host, account, most, max_connections, capabilities, zstd_level, session, command, seq, frames, plain, raw } = resume;
        wire.output.answer(seq, frames);
        let input = wire.input.get_mut();
        (input.plain, input.raw) = (plain, raw);
        // One whose session comes along had its place where it was, and is in the middle of its work: it isn't
        // refused here for those who logged in meanwhile.
        let (max, of_account) = match session {
            Rest::New { .. } => (max_connections as usize, most as usize),
            Rest::Asleep { .. } => (usize::MAX, 0),
        };
        // (One without a command may sleep on for days.)
        let payer_known = who.is_some() && (matches!(session, Rest::New { .. }) || !command.is_empty());
        let entry = match self.peers.of(&db, who).add(id, (&user, account), close, max, of_account) {
            Ok(entry) => entry,
            Err(e) => {
                tell(&mut wire.output.packets, &e, true);
                wire.farewell().await;
                return None;
            }
        };
        wire.input.get_mut().share = Some(entry.of.memory());
        wire.output.share = Some(entry.of.memory());
        let mut settings = Settings { wait_timeout: Duration::from_secs(28_800), net_read_timeout: crate::io::QUIET, net_write_timeout: Duration::from_secs(60), max_allowed_packet: 64 << 20, status: status::AUTOCOMMIT };
        let (mut known, mut forgotten) = (HashMap::new(), Vec::new());
        let life = match session {
            Rest::New { charset, schema, attributes } => Life::New { charset, schema, attributes },
            Rest::Asleep { state, settings: s, statements, forgotten: closed } => {
                (settings, forgotten) = (s, closed);
                for (id, params, types) in statements {
                    if let Some(place) = Place::take(&entry.of) {
                        known.insert(id, Statement::new(params, types, place));
                    }
                }
                let asleep = Arc::new(Asleep::new(state, types_size(&known), &entry.of));
                *entry.handle.asleep.lock() = Some((std::time::Instant::now(), asleep.clone()));
                Life::Asleep(asleep)
            }
        };
        wire.input.get_mut().quiet = settings.net_read_timeout.max(Duration::from_secs(1));
        Some(Box::new(Conn { life, node: self, entry, db, user, peer, tls, host, account, most, max_connections, capabilities, zstd_level, wire, settings, statements: known, long: HashMap::new(), forgotten, first: command, stamp, payer_known, asks: "login", used: Instant::now() }))
    }
}

impl<E: Engine> Conn<E> {
    fn runs(&mut self) -> Arc<Runs> {
        self.wire.output.runs.get_or_insert_with(|| self.node.cfg.cores.runs(&self.entry.of.who())).clone()
    }

    fn slow(&self, took: &Took) {
        self.node.slow.look(&self.db, self.entry.handle.id, self.asks, took);
    }

    async fn begin(&mut self) -> Next {
        if matches!(self.life, Life::New { .. }) {
            match self.enter().await {
                Ok(()) => {}
                Err(Stop::Sql(e)) => return Next::Close(Some(e)),
                Err(Stop::Close(e)) => return Next::Close(e),
                Err(Stop::Elsewhere(node)) => return Next::Elsewhere(node, Bytes::new()),
            }
            if self.wire.output.flush().await.is_err() {
                return Next::Close(None);
            }
            self.wire.compress(self.compression());
            return Next::Go;
        }
        self.wire.compress(self.compression());
        let command = std::mem::take(&mut self.first);
        self.wire.input.get_mut().taken = command.len();
        if command.is_empty() { Next::Go } else { self.run(command).await }
    }

    /// zlib when a client can both, as MySQL chooses.
    fn compression(&self) -> Option<Algorithm> {
        if self.capabilities & cap::COMPRESS != 0 {
            Some(Algorithm::Zlib)
        } else if self.capabilities & cap::ZSTD != 0 {
            Some(Algorithm::Zstd { level: self.zstd_level })
        } else {
            None
        }
    }

    /// Start the session of a client that just logged in, and tell it that it did.
    async fn enter(&mut self) -> Result<(), Stop> {
        let schema = match &self.life {
            Life::New { schema, .. } => schema.clone(),
            _ => None,
        };
        self.wake().await?;
        self.ok(&schema.map(Change::Schema).into_iter().collect::<Vec<_>>());
        Ok(())
    }

    /// The connection ends here.
    async fn over(mut self: Box<Self>, next: Next) -> End {
        match next {
            Next::Go => End::Closed,
            Next::Close(e) => {
                self.end_session(Life::None).await;
                // What is wrong the database may have said: that is an answer like any.
                let ours = !self.wire.output.lost && (e.is_none() || self.wire.output.is_ours());
                let e = if ours { e } else { self.wire.output.take_lost().then(moved) };
                self.wire.output.tenure = None;
                if let Some(e) = e {
                    self.error(&e);
                    self.wire.farewell().await;
                }
                End::Closed
            }
            Next::Elsewhere(node, command) => {
                if !self.long.is_empty() {
                    return End::Closed;
                }
                let mut me = *self;
                let place = me.entry.take_place();
                let session = match me.life {
                    Life::New { charset, schema, attributes } => Rest::New { charset, schema, attributes },
                    Life::Asleep(asleep) => Rest::Asleep {
                        state: asleep.state().to_vec(),
                        settings: me.settings,
                        statements: me.statements.into_iter().map(|(id, s)| (id, s.params, s.types)).collect(),
                        forgotten: me.forgotten,
                    },
                    Life::Awake { .. } | Life::None => return End::Closed,
                };
                let (seq, frames) = (me.wire.output.packets.seq, me.wire.output.frames);
                let (io, unread) = me.wire.into_io();
                let resume = Resume {
                    id: me.entry.handle.id,
                    // (What nobody has said for longer than between two looks at an open database, the next owner asks itself: it
                    // would take this for all of the database's connections.)
                    who: me.entry.of.payer(me.node.cfg.look_again * 2),
                    db: me.db,
                    user: me.user,
                    peer: me.peer,
                    tls: me.tls,
                    stamp: me.stamp,
                    host: me.host,
                    account: me.account,
                    most: me.most,
                    max_connections: me.max_connections,
                    capabilities: me.capabilities,
                    zstd_level: me.zstd_level,
                    session,
                    command,
                    seq,
                    frames,
                    plain: unread.plain,
                    raw: unread.raw,
                };
                End::Elsewhere { node, io, resume: Box::new(resume), place }
            }
        }
    }

    /// Wait for the next command; the session goes to sleep if it takes long.
    /// `since`: when it began to wait, if it did.
    async fn idle(&mut self, since: &mut Option<std::time::Instant>) -> Next {
        let (now, wait) = (Instant::now(), self.settings.wait_timeout);
        let (until, awake_until) = (now + wait, now + wait.min(self.node.cfg.max_wait));
        let input = self.wire.input.get_mut();
        input.restart();
        // For a frame that is refused before a packet is out of it.
        self.wire.output.answer(1, 1);
        if input.waits() {
            return Next::Go;
        }
        let mut tried = false;
        while matches!(self.life, Life::Awake { .. }) {
            // Allocated: a connection that sleeps needs no room for it.
            let killed = self.killed();
            let nap = if tried { Instant::now() + AGAIN } else { self.used + self.node.cfg.sleep_after };
            let (close, stopping) = (&self.entry.handle.close, &self.node.stopping);
            let Life::Awake { lease, .. } = &self.life else { break };
            tokio::select! {
                biased;
                _ = killed => return Next::Close(None),
                r = waited(now.into_std(), since, self.wire.input.get_mut().more(false)) => return self.arrived(r),
                // While a transaction is open, it says when that may last no longer.
                _ = close.cancelled() => return Next::Close(None),
                _ = tokio::time::sleep_until(awake_until) => return self.inactive(),
                _ = stopping.cancelled(), if !tried => {}
                _ = lease.leaving(), if !tried => {}
                _ = tokio::time::sleep_until(nap) => {}
            }
            Box::pin(self.put_to_sleep()).await;
            tried = true;
            // It holds something others may wait for. (Who sleeps holds nothing, and isn't looked at.)
            if matches!(self.life, Life::Awake { .. }) {
                self.entry.handle.holds();
                if self.wire.output.link.is_gone() {
                    tracing::debug!(db = self.db, id = self.entry.handle.id, "mysql: a connection closes: its client vanished with an answer on its way");
                    return Next::Close(None);
                }
            }
        }
        if matches!(&self.life, Life::Asleep(a) if a.too_much()) {
            tracing::info!(db = self.db, "mysql: a connection closes: the database's sleeping sessions hold too much");
            return Next::Close(None);
        }
        let (close, stopping) = (&self.entry.handle.close, &self.node.stopping);
        tokio::select! {
            biased;
            r = waited(now.into_std(), since, self.wire.input.get_mut().more(true)) => self.arrived(r),
            _ = close.cancelled() => Next::Close(None),
            _ = tokio::time::sleep_until(until) => self.inactive(),
            _ = stopping.cancelled() => {
                let spread = self.node.cfg.spread.as_millis() as u64;
                let mut mine = Duration::from_millis(u64::from(u32::from_le_bytes(roll_crypto::random_array())) % spread.max(1));
                loop {
                    tokio::select! {
                        biased;
                        // (Its client doesn't know, and what it asks until then is answered.)
                        r = waited(now.into_std(), since, self.wire.input.get_mut().more(true)) => return self.arrived(r),
                        _ = close.cancelled() => break,
                        _ = tokio::time::sleep(mine) => {}
                    }
                    if !self.wire.output.link.has_unread() {
                        break;
                    }
                    mine = Duration::from_millis(1);
                }
                Next::Close(None)
            }
        }
    }

    fn inactive(&mut self) -> Next {
        self.wire.output.answer(0, 0);
        Next::Close(Some(SqlError::new(4031, "HY000", "The client was disconnected by the server because of inactivity. See wait_timeout and interactive_timeout for configuring this behavior.")))
    }

    fn arrived(&mut self, r: Result<bool, Broken>) -> Next {
        match r {
            Ok(true) => Next::Go,
            Ok(false) => Next::Close(None),
            Err(e) => self.broken(e),
        }
    }

    /// The connection can't go on: the client is told, if it is there.
    fn broken(&mut self, e: Broken) -> Next {
        Next::Close(match e {
            Broken::Gone => None,
            Broken::Protocol(e) => Some(protocol(e)),
            Broken::Full(full) => Some(no_memory(full)),
        })
    }

    /// Resolves when the session, being awake, learns that its connection was killed.
    fn killed(&self) -> BoxFuture<'static, ()> {
        match &self.life {
            Life::Awake { session, .. } => session.killed(),
            _ => Box::pin(std::future::pending()),
        }
    }

    /// End the session, if it is awake; the next one starts as `then` says.
    async fn end_session(&mut self, then: Life<E>) {
        if let Life::Awake { session, lease } = std::mem::replace(&mut self.life, then) {
            session.end().await;
            self.entry.handle.awake.store(0, Ordering::SeqCst);
            drop(lease);
        }
    }

    async fn put_to_sleep(&mut self) {
        if !self.long.is_empty() || self.statements.values().any(|s| s.cursor.is_some()) {
            return;
        }
        match std::mem::replace(&mut self.life, Life::None) {
            Life::Awake { session, lease } => match session.sleep().await {
                Ok(state) => {
                    let asleep = Arc::new(Asleep::new(state, types_size(&self.statements), &self.entry.of));
                    *self.entry.handle.asleep.lock() = Some((std::time::Instant::now(), asleep.clone()));
                    self.life = Life::Asleep(asleep);
                    self.wire.output.runs = None;
                    self.entry.handle.awake.store(0, Ordering::SeqCst);
                    drop(lease);
                    self.wire.output.tenure = None;
                    self.statements.shrink_to_fit();
                    self.wire.shrink(true);
                }
                Err(session) => self.life = Life::Awake { session: Box::new(session), lease },
            },
            other => self.life = other,
        }
    }

    /// Have a session, and with it a loaded database.
    async fn wake(&mut self) -> Result<(), Stop> {
        if matches!(self.life, Life::Awake { .. }) {
            return Ok(());
        }
        // (Said for this moment only: if this fails, the next asks.)
        let payer_known = std::mem::take(&mut self.payer_known);
        // (In a cluster the database's next owner answers.)
        if self.node.stopping.is_cancelled() && !self.entry.of.elsewhere() {
            return Err(Stop::Close(Some(shutdown())));
        }
        let login = matches!(self.life, Life::New { .. });
        let closed = self.entry.handle.close.clone();
        // Where the database is comes first if it's on its way to another node, or gone there: that one asks all of this again before
        // anything runs, so here it would be asked for nothing, and each question may take a while. (Otherwise it comes last: for
        // somebody who isn't a user any more no database is loaded.)
        let (mut lease, mut here) = (None, false);
        // Days may have passed since the password was checked, or as long as the client took to answer:
        // whoever it is may not be a user any more. The connection is listed under that user by now, so
        // whoever deletes them after this look finds it and closes it.
        let known = loop {
            if lease.is_none() && !here && self.node.leaves(&self.db) {
                lease = tokio::select! {
                    biased;
                    l = self.node.follow(&self.db) => l.map_err(|e| not_open(&self.node, &self.db, e, login))?,
                    _ = closed.cancelled() => return Err(Stop::Close(None)),
                };
                // (Not open, and this node's after all: the look comes first, as always.)
                here = lease.is_none();
            }
            // (The question before may wait for the catalog in vain, and then this one.)
            let asked = tokio::time::timeout(self.node.cfg.handshake_timeout, self.node.customers.ask((self.db.clone(), self.user.clone()), None));
            tokio::select! {
                biased;
                _ = closed.cancelled() => return Err(Stop::Close(None)),
                _ = self.node.stopping.cancelled(), if !self.entry.of.elsewhere() => return Err(Stop::Close(Some(shutdown()))),
                // (Whoever left while they stood in line isn't looked up.)
                () = left(&self.wire.output.link) => {
                    tracing::debug!(db = self.db, id = self.entry.handle.id, "mysql: a statement that waited isn't run: its client has left");
                    return Err(Stop::Close(None));
                }
                known = asked => break known.map_err(|_| {
                    tracing::warn!(db = self.db, "mysql: no turn to read the users, others wait for the catalog");
                    try_again("'s users couldn't be read", login)
                })?,
                () = leaving(&self.node, &self.db, &lease), if !here => lease = None,
            }
        };
        let known = known.map_err(|e| {
            tracing::warn!(db = self.db, error = %e, "mysql: the catalog couldn't be read");
            try_again("'s users couldn't be read", login)
        })?;
        // (And with another password: `Node::disconnect` closes only what is on its own node.)
        let account = known.account(self.peer.ip(), self.tls.is_some());
        let Some(account) = account.filter(|a| a.id == self.account && auth::stamp(&a.verifier) == self.stamp) else {
            return Err(Stop::Close(Some(denied(&self.user, self.peer, true))));
        };
        (self.most, self.max_connections) = (account.most, account.max_connections);
        let owners = account.owners;
        if !payer_known {
            let payer = tokio::time::timeout(self.node.cfg.handshake_timeout, self.node.payers.ask(self.db.clone(), None));
            let payer = tokio::select! {
                biased;
                _ = closed.cancelled() => return Err(Stop::Close(None)),
                payer = payer => Some(payer),
                // (The next owner gets the one that was known so far.)
                () = leaving(&self.node, &self.db, &lease), if !here => None,
            };
            match payer {
                Some(Ok(Ok(payer))) => self.entry.of.belongs_to((*payer).clone()),
                Some(_) => {}
                None => lease = None,
            }
        }
        let lease = match lease {
            Some(lease) => lease,
            None => tokio::select! {
                biased;
                l = self.node.open(&self.db) => l.map_err(|e| not_open(&self.node, &self.db, e, login))?,
                // (The open goes on. And it's no failure that somebody is to hear of: `told.rs`.)
                () = restoring(&self.node, &self.db) => return Err(Stop::Sql(SqlError { own: true, ..try_again(" is being restored", login) })),
                _ = closed.cancelled() => return Err(Stop::Close(None)),
            },
        };
        // From here on it is the database that answers, also that there is no such schema.
        self.wire.output.tenure = lease.tenure();
        let runs = self.runs();
        let mut start = Start { connection_id: self.entry.handle.id, user: &self.user, host: &self.host, account: self.account, owners, peer: self.peer, tls: self.tls.as_ref(), attributes: &[], capabilities: self.capabilities, link: &self.wire.output.link, runs: &runs, charset: 0, schema: None };
        let mut session = match &self.life {
            Life::Asleep(asleep) => lease.wake(start, asleep.state()).await?,
            Life::New { charset, schema, attributes } => {
                (start.charset, start.schema, start.attributes) = (*charset, schema.as_deref(), attributes);
                lease.start(start).await?
            }
            Life::Awake { .. } | Life::None => return Ok(()),
        };
        self.forgotten.drain(..).for_each(|id| session.close(id));
        self.obey(session.settings());
        self.entry.handle.awake.store(lease.round(), Ordering::SeqCst);
        *self.entry.handle.asleep.lock() = None;
        self.life = Life::Awake { session: Box::new(session), lease };
        // Whoever closed it meanwhile found no statement to interrupt, and none is to begin. The same if its client left: nobody
        // would hear that the statement was run. (Once one runs, `listen` hears that.)
        if closed.is_cancelled() {
            return Err(Stop::Close(None));
        }
        if self.wire.output.link.has_closed() {
            tracing::debug!(db = self.db, id = self.entry.handle.id, "mysql: a statement that waited isn't run: its client has left");
            return Err(Stop::Close(None));
        }
        Ok(())
    }

    fn obey(&mut self, settings: Settings) {
        self.settings = settings;
        self.wire.output.patience = settings.net_write_timeout.max(Duration::from_secs(1));
        self.wire.input.get_mut().quiet = settings.net_read_timeout.max(Duration::from_secs(1));
    }

    async fn command(&mut self) -> Next {
        let input = self.wire.input.get_mut();
        // MySQL never refuses a packet that fits its smallest buffer.
        let max = self.settings.max_allowed_packet.max(16 << 10);
        let payload = tokio::select! {
            biased;
            p = input.recv(max, Instant::now() + PATIENCE.max(input.quiet), Some(self.node.cfg.turn)) => p,
            _ = self.entry.handle.close.cancelled() => return Next::Close(None),
        };
        self.wire.output.answer(input.packets.seq, input.frames);
        match payload {
            Ok(p) => self.run(p).await,
            Err(e) => {
                // The packet that is refused counts too.
                self.wire.output.answer(input.packets.seq.wrapping_add(1), input.frames.wrapping_add(1));
                self.broken(e)
            }
        }
    }

    async fn run(&mut self, payload: Bytes) -> Next {
        // It may have been sent before the connection was closed: while its database loaded, say.
        if self.entry.handle.close.is_cancelled() {
            return Next::Close(None);
        }
        self.entry.of.questions.fetch_add(1, Ordering::Relaxed);
        self.wire.input.get_mut().run();
        let mut asks_nothing = false;
        self.asks = "other";
        let r = match Command::decode(&payload, self.capabilities) {
            Ok(command) => {
                self.asks = match &command {
                    Command::Query(_) => "query",
                    Command::Prepare(_) => "prepare",
                    Command::Execute { .. } => "execute",
                    Command::Fetch { .. } => "fetch",
                    _ => "other",
                };
                asks_nothing = matches!(command, Command::Ping) || matches!(command, Command::Query(sql) if is_select_1(sql));
                // The first three wait for a place on their own: who waits with a statement still listens. And who says goodbye
                // holds locks that others may wait for. (Whatever else is added here needs a `Gate` of its own.)
                let has_gate = matches!(command, Command::Query(_) | Command::Execute { .. } | Command::Prepare(_) | Command::Quit);
                // (Not one future for both: it is large, and what is pinned is moved first.)
                if has_gate {
                    self.answer(command, &payload).await
                } else {
                    let runs = self.runs();
                    Gate::new(&runs, std::pin::pin!(self.answer(command, &payload))).await
                }
            }
            Err(_) => Err(Error::Malformed.into()),
        };
        match r {
            Ok(()) => {}
            Err(Stop::Sql(e)) if e.code == CONNECTION_KILLED => return Next::Close(None),
            Err(Stop::Sql(e)) => self.error(&e),
            Err(Stop::Close(e)) => return Next::Close(e),
            Err(Stop::Elsewhere(node)) => return Next::Elsewhere(node, payload),
        }
        if self.wire.output.flush().await.is_err() || self.entry.handle.close.is_cancelled() {
            return Next::Close(None);
        }
        drop(payload);
        let went = &mut self.wire.output.went;
        match &mut self.life {
            Life::Awake { session, .. } => session.traffic(std::mem::take(&mut self.wire.input.get_mut().came), std::mem::take(went)),
            // (One that was answered asleep.)
            _ => (self.wire.output.tenure, self.wire.output.runs) = (None, None),
        }
        self.wire.shrink(false);
        if !asks_nothing {
            self.used = Instant::now();
        }
        Next::Go
    }

    fn error(&mut self, e: &SqlError) {
        tell(&mut self.wire.output.packets, e, true);
    }

    fn ok(&mut self, changes: &[Change]) {
        let done = Done { status: self.settings.status, changes, ..Done::default() };
        self.wire.output.packets.packet(|o| done.encode(o, self.capabilities));
    }

    /// An EOF, as the client understands it.
    fn end(&mut self, more: u16) {
        let done = Done { status: self.settings.status | more, ..Done::default() };
        self.wire.output.packets.packet(|o| done.end_of_rows(o, self.capabilities));
    }

    /// `payload` is the packet that `command` is made of.
    async fn answer(&mut self, command: Command<'_>, payload: &Bytes) -> Result<(), Stop> {
        match command {
            Command::Quit => return Err(Stop::Close(None)),
            Command::Ping => self.ok(&[]),
            Command::Query(sql) => {
                if matches!(self.life, Life::Asleep(_)) && is_select_1(sql) {
                    self.select_1();
                    return Ok(());
                }
                self.wake().await?;
                self.statement(Work::Query(sql), Sent::new(std::iter::once(payload.clone()))).await;
            }
            Command::Prepare(sql) => {
                self.wake().await?;
                self.prepare(sql).await?;
            }
            Command::Execute { statement, body } => {
                self.wake().await?;
                self.execute(statement, body, payload).await?;
            }
            Command::LongData { statement, param, data } => self.long_data(statement, param, data),
            Command::CloseStatement(id) => {
                self.long.remove(&id);
                if self.statements.remove(&id).is_some() {
                    match &mut self.life {
                        Life::Awake { session, .. } => session.close(id),
                        _ => self.forgotten.push(id),
                    }
                }
            }
            Command::ResetStatement(id) => {
                self.statement_mut(id)?.cursor = None;
                self.long.remove(&id);
                self.ok(&[]);
            }
            Command::Fetch { statement, rows } => self.fetch(statement, rows).await?,
            Command::InitDb(name) => {
                let session = self.session().await?;
                let changes = session.use_schema(name).await?;
                self.settled();
                self.ok(&changes);
            }
            Command::FieldList { table, pattern } => {
                let columns = self.session().await?.columns(table, pattern).await?;
                for (c, default) in columns {
                    self.wire.output.packets.packet(|o| {
                        c.encode(o);
                        value::text(o, default.as_deref());
                    });
                }
                self.end(0);
            }
            Command::ResetConnection => {
                self.session().await?.reset().await?;
                self.settled();
                self.statements.clear();
                self.long.clear();
                self.ok(&[]);
            }
            Command::ChangeUser(who) => self.change_user(who).await?,
            Command::SetMultiStatements(on) => {
                if on {
                    self.capabilities |= cap::MULTI_STATEMENTS;
                } else {
                    self.capabilities &= !cap::MULTI_STATEMENTS;
                }
                self.end(0);
            }
            Command::Statistics => {
                let (up, asked) = (self.entry.of.since.elapsed().as_secs().max(1), self.entry.of.questions.load(Ordering::Relaxed));
                let text = format!("Uptime: {up}  Threads: {}  Questions: {asked}  Slow queries: 0  Opens: 0  Flush tables: 0  Open tables: 0  Queries per second avg: {:.3}", self.entry.of.count(), asked as f64 / up as f64);
                self.wire.output.packets.packet(|o| o.extend_from_slice(text.as_bytes()));
            }
            Command::Debug => self.end(0),
            Command::Unknown(_) => return Err(SqlError::new(1047, "08S01", "Unknown command").into()),
        }
        Ok(())
    }

    async fn session(&mut self) -> Result<&mut <E::Database as Database>::Session, Stop> {
        self.wake().await?;
        match &mut self.life {
            Life::Awake { session, .. } => Ok(session),
            _ => Err(Stop::Close(None)),
        }
    }

    /// Take over what the last command changed in the session.
    fn settled(&mut self) {
        if let Life::Awake { session, .. } = &mut self.life {
            // It is asked for again when the session wakes.
            if let Some(verifier) = session.new_password() {
                self.stamp = auth::stamp(&verifier);
            }
            let settings = session.settings();
            self.obey(settings);
        }
    }

    /// Run a statement of a session that is awake, listening meanwhile whether the client leaves.
    async fn statement(&mut self, work: Work<'_>, sent: Sent) {
        let runs = self.runs();
        let Life::Awake { session, .. } = &mut self.life else { return };
        let handle = self.entry.handle.clone();
        let interrupt = session.interrupt();
        let mut killed = session.killed();
        let listener = Notify::new();
        let max = self.settings.max_allowed_packet;
        let Wire { input, output } = &mut self.wire;
        let link = output.link.clone();
        let mut results = Results::new(output, input, &listener, self.capabilities, max);
        let mut executed = None;
        if let Work::Execute { statement, cursor, .. } = &work {
            executed = Some(*statement);
            let stash = cursor.then(|| Stash::new(self.node.disk.clone(), &self.entry.of));
            results = results.binary_rows(stash);
        }
        handle.runs(Some(interrupt.clone()));
        let multi = self.capabilities & cap::MULTI_STATEMENTS != 0;
        let run = async {
            match &work {
                Work::Query(sql) => session.query(sql, &sent, multi, &mut results).await,
                Work::Execute { statement, params, .. } => session.execute(*statement, params, &sent, &mut results).await,
            }
        };
        // (Whoever waits for a core still hears KILL, and that the client leaves.)
        let r = {
            let run = std::pin::pin!(run);
            tokio::select! {
                biased;
                r = Gate::new(&runs, run) => r,
                never = listen(input, &listener, &interrupt, &link) => match never {},
                // The session ends its statement itself; here a client that takes no rows is let go of.
                // It hears nothing more, as from MySQL.
                never = async {
                    tokio::select! {
                        _ = &mut killed => handle.shut(Why::Killed),
                        // Once more: the first may have come just before the statement began.
                        _ = handle.close.cancelled() => interrupt(),
                    }
                    std::future::pending::<Infallible>().await
                } => match never {},
            }
        };
        let r = match (r, handle.why()) {
            (Err(e), Some(Why::Shutdown)) if e.code == 1317 || e.code == CONNECTION_KILLED => Err(shutdown()),
            (Err(e), why) if e.code == CONNECTION_KILLED || e.code == 1317 && why == Some(Why::Killed) => {
                results.give_up();
                handle.runs(None);
                return;
            }
            (r, _) => r,
        };
        let cursor = results.finish(r).await;
        handle.runs(None);
        if let Some(s) = executed.and_then(|id| self.statements.get_mut(&id)) {
            s.cursor = cursor.map(Box::new);
        }
        self.settled();
    }

    async fn prepare(&mut self, sql: &[u8]) -> Result<(), Stop> {
        let Some(place) = Place::take(&self.entry.of) else {
            return Err(SqlError::new(1461, "42000", format!("Can't create more than max_prepared_stmt_count statements (current value: {MAX_STATEMENTS})")).into());
        };
        let runs = self.runs();
        let p = Gate::new(&runs, Box::pin(self.session().await?.prepare(sql))).await?;
        let (Ok(params), Ok(columns)) = (u16::try_from(p.params.len()), u16::try_from(p.columns.len())) else {
            self.session().await?.close(p.id);
            return Err(SqlError::new(1390, "HY000", "Prepared statement contains too many placeholders").into());
        };
        self.statements.insert(p.id, Statement::new(params, Vec::new(), place));
        self.settled();
        self.wire.output.packets.packet(|o| response::prepared(o, p.id, columns, params, p.warnings));
        for list in [&p.params, &p.columns] {
            for c in list {
                self.wire.output.packets.packet(|o| c.encode(o));
            }
            if !list.is_empty() && self.capabilities & cap::DEPRECATE_EOF == 0 {
                self.end(0);
            }
        }
        Ok(())
    }

    fn statement_mut(&mut self, id: u32) -> Result<&mut Statement, SqlError> {
        self.statements.get_mut(&id).ok_or_else(|| SqlError::new(1243, "HY000", format!("Unknown prepared statement handler ({id}) given to mysql_stmt_precheck")))
    }

    async fn execute(&mut self, id: u32, body: &[u8], payload: &Bytes) -> Result<(), Stop> {
        let capabilities = self.capabilities;
        // It is counted until the statement is over.
        let mut long = self.long.remove(&id);
        let s = self.statement_mut(id)?;
        s.cursor = None;
        if let Some(e) = long.as_ref().and_then(|l| l.failed.clone()) {
            return Err(e.into());
        }
        let ahead: BTreeMap<u16, Bytes> = long.as_mut().map(|l| std::mem::take(&mut l.data)).into_iter().flatten().map(|(n, d)| (n, d.into())).collect();
        let sent = Sent::new(std::iter::once(payload).chain(ahead.values()).cloned());
        let read = Execute::decode(body, capabilities, s.params as usize, &mut s.types, |i| ahead.get(&(i as u16)).map(|d| &d[..]));
        // They stay with the statement whatever becomes of this.
        let fits = s.count();
        if fits.is_err() {
            s.types = Vec::new();
            let _ = s.count();
        }
        let Execute { cursor, params } = read.map_err(|e| match e {
            BadExecute::Malformed => protocol(Error::Malformed),
            BadExecute::Arguments => SqlError::new(1210, "HY000", "Incorrect arguments to mysqld_stmt_execute"),
        })?;
        fits.map_err(no_memory)?;
        self.statement(Work::Execute { statement: id, params, cursor }, sent).await;
        drop(long);
        Ok(())
    }

    /// All that one connection sends ahead may be as large as one command.
    fn long_data(&mut self, id: u32, param: u16, data: &[u8]) {
        let max = self.settings.max_allowed_packet;
        let Some(params) = self.statements.get(&id).map(|s| s.params) else { return };
        let before: usize = self.long.values().map(|l| l.bytes).sum();
        let long = self.long.entry(id).or_insert_with(|| Long { data: BTreeMap::new(), bytes: 0, held: 0, failed: None, share: self.entry.of.memory() });
        if long.failed.is_some() {
            return;
        }
        // Its buffer grows by a quarter: it is there, and counted, until the execute is over.
        let has = long.data.get(&param).map(|d| (d.len(), d.capacity()));
        let (len, capacity) = has.unwrap_or_default();
        let wanted = if len + data.len() > capacity { (len + data.len()).max(capacity + capacity / 4).max(8) } else { capacity };
        let held = long.held + wanted - capacity + if has.is_none() { PARAM } else { 0 };
        long.failed = if param >= params {
            Some(SqlError::new(1210, "HY000", "Incorrect arguments to mysql_stmt_precheck"))
        } else if before + data.len() > max {
            let too_long = SqlError::new(1105, "HY000", "Parameter of prepared statement which is set through mysql_send_long_data() is longer than 'max_allowed_packet' bytes");
            Some(SqlError { own: true, ..too_long })
        } else {
            long.share.set(held).err().map(no_memory)
        };
        if long.failed.is_some() {
            (long.bytes, long.held, long.data) = (0, 0, BTreeMap::new());
            let _ = long.share.set(0);
            return;
        }
        (long.bytes, long.held) = (long.bytes + data.len(), held);
        let buffer = long.data.entry(param).or_default();
        buffer.reserve_exact(wanted - len);
        buffer.extend_from_slice(data);
    }

    async fn fetch(&mut self, id: u32, rows: u32) -> Result<(), Stop> {
        let Some(mut stash) = self.statement_mut(id)?.cursor.take() else {
            return Err(SqlError::new(1421, "HY000", format!("The statement ({id}) has no open cursor.")).into());
        };
        let mut last = false;
        for _ in 0..rows {
            match stash.next().await? {
                Some(row) => self.wire.output.packets.packet(|o| o.extend_from_slice(row)),
                None => {
                    last = true;
                    break;
                }
            }
            if self.wire.output.packets.out.len() > 32 << 10 && (self.entry.handle.close.is_cancelled() || self.wire.output.flush().await.is_err()) {
                return Err(Stop::Close(None));
            }
        }
        stash.rest();
        self.statement_mut(id)?.cursor = (!last).then_some(stash);
        self.end(if last { status::LAST_ROW_SENT } else { status::CURSOR_EXISTS });
        Ok(())
    }

    async fn change_user(&mut self, who: ChangeUser) -> Result<(), Stop> {
        let user = match who.user.rsplit_once('.') {
            Some((user, db)) if db == self.db => user.to_string(),
            _ => who.user,
        };
        // Whatever goes wrong from here ends the connection, as MySQL does.
        let until = tokio::time::Instant::now() + self.node.cfg.handshake_timeout;
        let asked = self.node.check(&mut self.wire, self.peer, self.tls.is_some(), &self.db, &user, true, None, until);
        let account = match tokio::time::timeout_at(until, asked).await {
            Ok(checked) => checked.map_err(Stop::Close)?,
            Err(_) => return Err(Stop::Close(Some(SqlError::new(1159, "08S01", "Got timeout reading communication packets")))),
        };
        self.statements.clear();
        self.long.clear();
        self.forgotten.clear();
        self.end_session(Life::New { charset: who.charset.unwrap_or(CHARSET.into()), schema: who.database, attributes: who.attributes }).await;
        self.stamp = auth::stamp(&account.verifier);
        self.user = user;
        (self.host, self.account, self.most, self.max_connections) = (account.host, account.id, account.most, account.max_connections);
        self.entry.becomes(&self.user, self.account, self.most as usize).map_err(|e| Stop::Close(Some(e)))?;
        self.enter().await.map_err(|e| match e {
            Stop::Sql(e) => Stop::Close(Some(e)),
            // The new session can't be handed over half way through the exchange.
            Stop::Elsewhere(_) => Stop::Close(None),
            e => e,
        })
    }

    /// `SELECT 1`, which pools ask to see whether a connection still works.
    fn select_1(&mut self) {
        let column = Column { name: "1".into(), charset: 63, length: 2, kind: ty::LONGLONG, flags: flag::NOT_NULL | flag::BINARY, ..Column::default() };
        let packets = &mut self.wire.output.packets;
        packets.packet(|o| value::column_count(o, 1));
        packets.packet(|o| column.encode(o));
        if self.capabilities & cap::DEPRECATE_EOF == 0 {
            packets.packet(|o| response::eof(o, 0, self.settings.status));
        }
        packets.packet(|o| value::text(o, Some(b"1")));
        self.end(0);
    }
}

/// What the statements of a sleeping connection take beside its session's state.
fn types_size(all: &HashMap<u32, Statement>) -> usize {
    all.values().map(|s| s.types.capacity() * size_of::<ParamType>()).sum()
}

fn is_select_1(sql: &[u8]) -> bool {
    let sql = sql.trim_ascii();
    sql.strip_suffix(b";").unwrap_or(sql).trim_ascii_end().eq_ignore_ascii_case(b"select 1")
}

/// Resolves when the database is to leave this node, or has: whoever holds it lets go, and whoever doesn't goes after it.
async fn leaving<E: Engine>(node: &Node<E>, db: &str, lease: &Option<Lease<E>>) {
    match lease {
        Some(lease) => lease.leaving().await,
        None => node.left(db).await,
    }
}

/// Resolves once a client has waited so long for a database that is being restored that it's better told.
async fn restoring<E: Engine>(node: &Node<E>, db: &str) {
    tokio::time::sleep(node.cfg.restoring_after).await;
    if !node.engine.is_restoring(db).await {
        std::future::pending().await
    }
}

/// What becomes of a session whose database isn't open here.
fn not_open<E: Engine>(node: &Node<E>, db: &str, e: OpenError, login: bool) -> Stop {
    match e {
        OpenError::Elsewhere(node) => Stop::Elsewhere(node),
        OpenError::Moving if node.stopping.is_cancelled() => Stop::Close(Some(shutdown())),
        e => {
            tracing::warn!(db, error = %e, "mysql: the database couldn't be opened");
            Stop::Sql(try_again(" couldn't be opened", login))
        }
    }
}

/// The client's pool connects again, and gets to the node that has the database now.
fn moved() -> SqlError {
    SqlError::new(1053, "08S01", "Server shutdown in progress: the database moved to another server. A change that wasn't acknowledged may be stored or not")
}

fn shutdown() -> SqlError {
    SqlError::new(1053, "08S01", "Server shutdown in progress")
}

/// Returns once the client has left. (Soon after: this is for whoever waits, and only looks.)
async fn left(client: &Link) {
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if client.has_closed() {
            return;
        }
    }
}

/// Interrupt the statement when its client leaves. What the client sends early waits in `input`, or in its socket if it
/// is much.
async fn listen(input: &Mutex<Input>, stop: &Notify, interrupt: &Interrupt, link: &Link) -> Infallible {
    let mut input = input.lock().await;
    let more_waits = loop {
        if input.plain.len() + input.raw.len() >= 64 << 10 {
            break true;
        }
        let r = tokio::select! {
            biased;
            _ = stop.notified() => break false,
            r = input.more(true) => r,
        };
        match r {
            Ok(true) => {}
            Ok(false) | Err(Broken::Gone) => {
                interrupt();
                break false;
            }
            // What is wrong is said when its turn comes.
            Err(_) => break false,
        }
    };
    drop(input);
    if more_waits {
        loop {
            tokio::select! {
                biased;
                _ = stop.notified() => break,
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
            if link.has_closed() {
                interrupt();
                break;
            }
        }
    }
    std::future::pending().await
}

#[cfg(test)]
mod tests {
    use super::is_select_1;

    #[test]
    fn only_the_plain_question_is_answered_asleep() {
        assert!([&b"SELECT 1"[..], b"select 1;", b"  Select 1 ; "].iter().all(|s| is_select_1(s)));
        assert!([&b"select 1, 2"[..], b"select 1;;", b"select 1; select 2", b"select  1", b""].iter().all(|s| !is_select_1(s)));
    }
}
