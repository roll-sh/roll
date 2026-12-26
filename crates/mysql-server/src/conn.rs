//! One client's connection on its database's owner: commands in, results out, asleep in between.

use crate::engine::{Database, Engine, Interrupt, Session, Settings, SqlError, Start};
use crate::io::{Broken, Input, Io, Wire};
use crate::login::{CHARSET, denied, protocol};
use crate::node::{Lease, Node, OpenError};
use crate::peers::{Asleep, Connections, Entry, Why};
use crate::results::{Results, Stash};
use crate::resume::{Resume, Rest};
use bytes::Bytes;
use futures::future::BoxFuture;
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
    /// Its database is on `node` now: send `resume` there, then the connection's bytes both ways.
    Elsewhere { node: String, io: Io, resume: Box<Resume> },
}

/// How long a client may pause in the middle of a packet.
const PATIENCE: Duration = Duration::from_secs(30);
/// Prepared statements the connections of one database may hold on a node (MySQL's
/// `max_prepared_stmt_count`).
const MAX_STATEMENTS: usize = 16_382;

struct Conn<E: Engine> {
    // Before `entry` and the lease in it: a session must go before its database.
    life: Life<E>,
    node: Arc<Node<E>>,
    entry: Entry,
    db: String,
    user: String,
    peer: SocketAddr,
    tls: Option<(String, String)>,
    read_only: bool,
    max_connections: u32,
    capabilities: u32,
    zstd_level: u8,
    wire: Wire,
    settings: Settings,
    statements: HashMap<u32, Statement>,
    /// Statements closed while the session slept.
    forgotten: Vec<u32>,
    /// Read on another node, to be run here first.
    first: Bytes,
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
    long: Option<Box<Long>>,
    cursor: Option<Box<Stash>>,
    _place: Place,
}

/// Parameters sent ahead of their execute.
#[derive(Default)]
struct Long {
    data: BTreeMap<u16, Vec<u8>>,
    bytes: usize,
    /// The next execute fails with this: nothing else is ever answered.
    failed: Option<SqlError>,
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
    /// on another node.
    pub async fn serve(self: &Arc<Self>, io: Io, resume: Resume) -> End {
        let close = CancellationToken::new();
        let mut wire = Wire::new(io, close.clone());
        let Resume { id, db, user, peer, tls, read_only, max_connections, capabilities, zstd_level, session, command, seq, frames, plain, raw } = resume;
        wire.output.answer(seq, frames);
        let input = wire.input.get_mut();
        (input.plain, input.raw) = (plain, raw);
        let Some(entry) = self.peers.of(&db).add(id, &user, close, max_connections as usize) else {
            wire.output.packets.packet(|o| response::error(o, 1040, Some("08004"), "Too many connections"));
            Box::pin(wire.farewell()).await;
            return End::Closed;
        };
        let mut settings = Settings { wait_timeout: Duration::from_secs(28_800), net_write_timeout: Duration::from_secs(60), max_allowed_packet: 64 << 20, status: status::AUTOCOMMIT };
        let (mut known, mut forgotten) = (HashMap::new(), Vec::new());
        let life = match session {
            Rest::New { charset, schema, attributes } => Life::New { charset, schema, attributes },
            Rest::Asleep { state, settings: s, statements, forgotten: closed } => {
                (settings, forgotten) = (s, closed);
                for (id, params, types) in statements {
                    if let Some(place) = Place::take(&entry.of) {
                        known.insert(id, Statement { params, types, long: None, cursor: None, _place: place });
                    }
                }
                let asleep = Arc::new(Asleep::new(state, &entry.of));
                *entry.handle.asleep.lock() = Some((std::time::Instant::now(), asleep.clone()));
                Life::Asleep(asleep)
            }
        };
        let mut conn = Box::new(Conn { life, node: self.clone(), entry, db, user, peer, tls, read_only, max_connections, capabilities, zstd_level, wire, settings, statements: known, forgotten, first: command });
        // What a command needs is allocated for as long as it runs: a waiting connection is little
        // more than `conn`.
        let mut next = Box::pin(conn.begin()).await;
        loop {
            if !matches!(next, Next::Go) {
                return Box::pin(conn.over(next)).await;
            }
            next = match conn.idle().await {
                Next::Go => Box::pin(conn.command()).await,
                over => over,
            };
        }
    }
}

impl<E: Engine> Conn<E> {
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
                if let Some(e) = e {
                    self.error(&e);
                    self.wire.farewell().await;
                }
                End::Closed
            }
            Next::Elsewhere(node, command) => {
                if self.statements.values().any(|s| s.long.is_some()) {
                    return End::Closed;
                }
                let me = *self;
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
                    db: me.db,
                    user: me.user,
                    peer: me.peer,
                    tls: me.tls,
                    read_only: me.read_only,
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
                End::Elsewhere { node, io, resume: Box::new(resume) }
            }
        }
    }

    /// Wait for the next command; the session goes to sleep if it takes long.
    async fn idle(&mut self) -> Next {
        let began = Instant::now();
        let wait = self.settings.wait_timeout;
        let input = self.wire.input.get_mut();
        input.restart();
        // For a frame that is refused before a packet is out of it.
        self.wire.output.answer(1, 1);
        if !input.plain.is_empty() {
            return Next::Go;
        }
        let (close, stopping) = (&self.entry.handle.close, &self.node.stopping);
        // Allocated: a connection that sleeps needs no room for it.
        let mut killed = self.killed();
        let input = self.wire.input.get_mut();
        if let Life::Awake { lease, .. } = &self.life {
            tokio::select! {
                biased;
                _ = &mut killed => return Next::Close(None),
                r = input.more(false) => return arrived(r),
                _ = close.cancelled() => return Next::Close(None),
                _ = stopping.cancelled() => {}
                _ = lease.leaving() => {}
                _ = tokio::time::sleep(self.node.cfg.sleep_after.min(wait)) => {}
            }
            Box::pin(self.put_to_sleep()).await;
            if matches!(&self.life, Life::Asleep(a) if a.too_much(self.node.cfg.asleep_bytes)) {
                tracing::info!(db = self.db, "mysql: a connection closes: the database's sleeping sessions hold too much");
                return Next::Close(None);
            }
            killed = self.killed();
        }
        let input = self.wire.input.get_mut();
        let (close, stopping) = (&self.entry.handle.close, &self.node.stopping);
        let awake = matches!(self.life, Life::Awake { .. });
        tokio::select! {
            biased;
            _ = killed => Next::Close(None),
            r = input.more(!awake) => arrived(r),
            _ = close.cancelled() => Next::Close(None),
            _ = tokio::time::sleep_until(began + wait) => {
                self.wire.output.answer(0, 0);
                Next::Close(Some(SqlError::new(4031, "HY000", "The client was disconnected by the server because of inactivity. See wait_timeout and interactive_timeout for configuring this behavior.")))
            }
            // A transaction may still end: `close` says when it may no longer.
            _ = stopping.cancelled(), if !awake => {
                let spread = self.node.cfg.spread.as_millis() as u64;
                let mine = u64::from(u32::from_le_bytes(roll_crypto::random_array())) % spread.max(1);
                tokio::select! {
                    _ = close.cancelled() => {}
                    _ = tokio::time::sleep(Duration::from_millis(mine)) => {}
                }
                Next::Close(None)
            }
        }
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
            self.entry.handle.awake.store(false, Ordering::SeqCst);
            drop(lease);
        }
    }

    async fn put_to_sleep(&mut self) {
        if self.statements.values().any(|s| s.cursor.is_some() || s.long.is_some()) {
            return;
        }
        match std::mem::replace(&mut self.life, Life::None) {
            Life::Awake { session, lease } => match session.sleep().await {
                Ok(state) => {
                    let asleep = Arc::new(Asleep::new(state, &self.entry.of));
                    *self.entry.handle.asleep.lock() = Some((std::time::Instant::now(), asleep.clone()));
                    self.life = Life::Asleep(asleep);
                    self.entry.handle.awake.store(false, Ordering::SeqCst);
                    drop(lease);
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
        if self.node.stopping.is_cancelled() {
            return Err(Stop::Close(Some(shutdown())));
        }
        if matches!(self.life, Life::Asleep(_)) {
            // Days may have passed: whoever it is may not be a user any more.
            let account = self.node.catalog.lookup(&self.db, &self.user).await.map_err(|e| {
                tracing::warn!(db = self.db, error = %e, "mysql: the catalog couldn't be read");
                SqlError::new(1105, "HY000", "The database's users couldn't be read just now: try again")
            })?;
            let Some(account) = account else { return Err(Stop::Close(Some(denied(&self.user, self.peer, true)))) };
            (self.read_only, self.max_connections) = (account.read_only, account.max_connections);
        }
        let lease = self.node.open(&self.db).await.map_err(|e| match e {
            OpenError::Elsewhere(node) => Stop::Elsewhere(node),
            e => {
                tracing::warn!(db = self.db, error = %e, "mysql: the database couldn't be opened");
                Stop::Sql(SqlError::new(1105, "HY000", "The database couldn't be opened just now: try again"))
            }
        })?;
        let mut start = Start { connection_id: self.entry.handle.id, user: &self.user, read_only: self.read_only, peer: self.peer, tls: self.tls.as_ref(), attributes: &[], capabilities: self.capabilities, charset: 0, schema: None };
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
        self.entry.handle.awake.store(true, Ordering::SeqCst);
        *self.entry.handle.asleep.lock() = None;
        self.life = Life::Awake { session: Box::new(session), lease };
        Ok(())
    }

    fn obey(&mut self, settings: Settings) {
        self.settings = settings;
        self.wire.output.patience = settings.net_write_timeout.max(Duration::from_secs(1));
    }

    async fn command(&mut self) -> Next {
        let input = self.wire.input.get_mut();
        // MySQL never refuses a packet that fits its smallest buffer.
        let max = self.settings.max_allowed_packet.max(16 << 10);
        let payload = tokio::select! {
            biased;
            p = input.recv(max, PATIENCE) => p,
            _ = self.entry.handle.close.cancelled() => return Next::Close(None),
        };
        self.wire.output.answer(input.packets.seq, input.frames);
        match payload {
            Ok(p) => self.run(p).await,
            Err(Broken::Gone) => Next::Close(None),
            Err(Broken::Protocol(e)) => {
                // The packet that is refused counts too.
                self.wire.output.answer(input.packets.seq.wrapping_add(1), input.frames);
                Next::Close(Some(protocol(e)))
            }
        }
    }

    async fn run(&mut self, payload: Bytes) -> Next {
        self.node.questions.fetch_add(1, Ordering::Relaxed);
        let r = match Command::decode(&payload, self.capabilities) {
            Ok(command) => self.answer(command).await,
            Err(_) => Err(Error::Malformed.into()),
        };
        match r {
            Ok(()) => {}
            Err(Stop::Sql(e)) => self.error(&e),
            Err(Stop::Close(e)) => return Next::Close(e),
            Err(Stop::Elsewhere(node)) => return Next::Elsewhere(node, payload),
        }
        if self.wire.output.flush().await.is_err() || self.entry.handle.close.is_cancelled() {
            return Next::Close(None);
        }
        drop(payload);
        self.wire.shrink(false);
        Next::Go
    }

    fn error(&mut self, e: &SqlError) {
        self.wire.output.packets.packet(|o| response::error(o, e.code, Some(&e.state), &e.message));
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

    async fn answer(&mut self, command: Command<'_>) -> Result<(), Stop> {
        match command {
            Command::Quit => return Err(Stop::Close(None)),
            Command::Ping => self.ok(&[]),
            Command::Query(sql) => {
                if matches!(self.life, Life::Asleep(_)) && is_select_1(sql) {
                    self.select_1();
                    return Ok(());
                }
                self.wake().await?;
                self.statement(Work::Query(sql)).await;
            }
            Command::Prepare(sql) => {
                self.wake().await?;
                self.prepare(sql).await?;
            }
            Command::Execute { statement, body } => {
                self.wake().await?;
                self.execute(statement, body).await?;
            }
            Command::LongData { statement, param, data } => self.long_data(statement, param, data),
            Command::CloseStatement(id) => {
                if self.statements.remove(&id).is_some() {
                    match &mut self.life {
                        Life::Awake { session, .. } => session.close(id),
                        _ => self.forgotten.push(id),
                    }
                }
            }
            Command::ResetStatement(id) => {
                let s = self.statement_mut(id)?;
                (s.long, s.cursor) = (None, None);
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
                let (up, asked) = (self.node.started.elapsed().as_secs().max(1), self.node.questions.load(Ordering::Relaxed));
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
        if let Life::Awake { session, .. } = &self.life {
            let settings = session.settings();
            self.obey(settings);
        }
    }

    /// Run a statement of a session that is awake, listening meanwhile whether the client leaves.
    async fn statement(&mut self, work: Work<'_>) {
        let Life::Awake { session, .. } = &mut self.life else { return };
        let handle = self.entry.handle.clone();
        let interrupt = session.interrupt();
        let mut killed = session.killed();
        let listener = Notify::new();
        let max = self.settings.max_allowed_packet;
        let Wire { input, output } = &mut self.wire;
        let mut results = Results::new(output, input, &listener, self.capabilities, max);
        let mut executed = None;
        if let Work::Execute { statement, cursor, .. } = &work {
            executed = Some(*statement);
            let stash = cursor.then(|| Stash::new(self.node.cfg.scratch.clone(), self.node.cfg.cursor_bytes, self.entry.of.clone()));
            results = results.binary_rows(stash);
        }
        handle.runs(Some(interrupt.clone()));
        let multi = self.capabilities & cap::MULTI_STATEMENTS != 0;
        let run = async {
            match &work {
                Work::Query(sql) => session.query(sql, multi, &mut results).await,
                Work::Execute { statement, params, .. } => session.execute(*statement, params, &mut results).await,
            }
        };
        let r = tokio::select! {
            biased;
            r = run => r,
            never = listen(input, &listener, &interrupt) => match never {},
            // The session ends its statement itself; here a client that takes no rows is let go of.
            never = async {
                (&mut killed).await;
                handle.close.cancel();
                std::future::pending::<Infallible>().await
            } => match never {},
        };
        let r = match r {
            Err(e) if e.code == 1317 && handle.why() == Some(Why::Shutdown) => Err(shutdown()),
            r => r,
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
        let p = self.session().await?.prepare(sql).await?;
        let (Ok(params), Ok(columns)) = (u16::try_from(p.params.len()), u16::try_from(p.columns.len())) else {
            self.session().await?.close(p.id);
            return Err(SqlError::new(1390, "HY000", "Prepared statement contains too many placeholders").into());
        };
        self.statements.insert(p.id, Statement { params, types: Vec::new(), long: None, cursor: None, _place: place });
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

    async fn execute(&mut self, id: u32, body: &[u8]) -> Result<(), Stop> {
        let capabilities = self.capabilities;
        let s = self.statement_mut(id)?;
        s.cursor = None;
        let Long { data: long, failed, .. } = *s.long.take().unwrap_or_default();
        if let Some(e) = failed {
            return Err(e.into());
        }
        let read = Execute::decode(body, capabilities, s.params as usize, &mut s.types, |i| long.get(&(i as u16)).map(|d| &d[..]));
        let Execute { cursor, params } = read.map_err(|e| match e {
            BadExecute::Malformed => protocol(Error::Malformed),
            BadExecute::Arguments => SqlError::new(1210, "HY000", "Incorrect arguments to mysqld_stmt_execute"),
        })?;
        self.statement(Work::Execute { statement: id, params, cursor }).await;
        Ok(())
    }

    fn long_data(&mut self, id: u32, param: u16, data: &[u8]) {
        let max = self.settings.max_allowed_packet;
        let Some(s) = self.statements.get_mut(&id) else { return };
        let long = s.long.get_or_insert_default();
        if long.failed.is_some() {
            return;
        }
        long.bytes += data.len();
        if param >= s.params {
            long.failed = Some(SqlError::new(1210, "HY000", "Incorrect arguments to mysql_stmt_precheck"));
        } else if long.bytes > max {
            long.data.clear();
            long.failed = Some(SqlError::new(1105, "HY000", "Parameter of prepared statement which is set through mysql_send_long_data() is longer than 'max_allowed_packet' bytes"));
        } else {
            long.data.entry(param).or_default().extend_from_slice(data);
        }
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
            if self.wire.output.packets.out.len() > 32 << 10 && self.wire.output.flush().await.is_err() {
                return Err(Stop::Close(None));
            }
        }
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
        let account = self.node.check(&mut self.wire, self.tls.is_some(), self.peer, &self.db, &user, None).await.map_err(Stop::Close)?;
        self.statements.clear();
        self.forgotten.clear();
        self.end_session(Life::New { charset: who.charset.unwrap_or(CHARSET.into()), schema: who.database, attributes: who.attributes }).await;
        *self.entry.handle.user.lock() = user.clone();
        self.user = user;
        (self.read_only, self.max_connections) = (account.read_only, account.max_connections);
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

fn arrived(r: Result<bool, Broken>) -> Next {
    match r {
        Ok(true) => Next::Go,
        Ok(false) | Err(Broken::Gone) => Next::Close(None),
        Err(Broken::Protocol(e)) => Next::Close(Some(protocol(e))),
    }
}

fn is_select_1(sql: &[u8]) -> bool {
    let sql = sql.trim_ascii();
    sql.strip_suffix(b";").unwrap_or(sql).trim_ascii_end().eq_ignore_ascii_case(b"select 1")
}

fn shutdown() -> SqlError {
    SqlError::new(1053, "08S01", "Server shutdown in progress")
}

/// Interrupt the statement when its client leaves. What the client sends early waits in `input`.
async fn listen(input: &Mutex<Input>, stop: &Notify, interrupt: &Interrupt) -> Infallible {
    let mut input = input.lock().await;
    while input.plain.len() + input.raw.len() < 64 << 10 {
        let r = tokio::select! {
            biased;
            _ = stop.notified() => break,
            r = input.more(true) => r,
        };
        match r {
            Ok(true) => {}
            Ok(false) | Err(Broken::Gone) => {
                interrupt();
                break;
            }
            Err(Broken::Protocol(_)) => break,
        }
    }
    drop(input);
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
