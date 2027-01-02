//! A RESP connection: parse pipelined commands, run them against the database's shard under one
//! lock acquisition per batch, write replies, and deliver pushes (pub/sub, unblocked replies).

use crate::database::Database;
use crate::directory::{AuthError, AuthRequest, Directory, Session};
use crate::long::{Ran, Refused};
use redis_engine::commands::scripting::is_kill;
use crate::repl::psync;
use bytes::{Buf, BufMut, Bytes, BytesMut};
use redis_engine::client::{ConnStats, ReplyBuf, ReplyMode};
use redis_engine::commands::eq;
use redis_engine::commands::replication::ServerAction;
use redis_engine::commands::scripting::{LdbIo, LdbMode};
use redis_engine::{Client, Outcome, Reply, Sink};
use redis_proto::{Limits, parse_request};
use roll_sign_in::Place;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

static NEXT_CLIENT_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_client_id() -> u64 {
    NEXT_CLIENT_ID.fetch_add(1, Ordering::Relaxed)
}

pub enum Msg {
    Push(Bytes),
    /// What a command answers that waited, and whether it wrote.
    Unblock(Bytes, bool),
    /// The client's ACL user changed: disconnect if it was deleted or lost channel access.
    AclChanged,
    /// CLIENT KILL from another connection.
    Kill,
    /// Idle: drop the buffers if they are empty.
    Trim,
}

/// Delivers out-of-band data to the connection task.
pub struct ConnSink {
    tx: mpsc::UnboundedSender<Msg>,
}

impl ConnSink {
    pub fn new(tx: mpsc::UnboundedSender<Msg>) -> Self {
        Self { tx }
    }
}

impl Sink for ConnSink {
    fn push(&self, msg: Bytes) {
        let _ = self.tx.send(Msg::Push(msg));
    }
    fn unblock(&self, reply: Bytes, wrote: bool) {
        let _ = self.tx.send(Msg::Unblock(reply, wrote));
    }
    fn acl_changed(&self) {
        let _ = self.tx.send(Msg::AclChanged);
    }
    fn kill(&self) {
        let _ = self.tx.send(Msg::Kill);
    }
    fn trim(&self) {
        let _ = self.tx.send(Msg::Trim);
    }
}

/// Most commands executed per lock acquisition, so one pipelining client can't starve others.
const MAX_BATCH: usize = 512;
/// Argument vectors a connection keeps for reuse.
const SPARE_ARGS: usize = 32;
/// The input buffer grows by this much when less than [`READ_ROOM`] is free.
const INBUF_CHUNK: usize = 16 * 1024;
const READ_ROOM: usize = 4 * 1024;
/// What an idle connection keeps to read into.
const IDLE_READ: usize = 512;
/// Most bytes taken off the socket per read (Redis reads `PROTO_IOBUF_LEN` at a time).
const READ_CHUNK: usize = 64 * 1024;

pub struct Conn {
    dir: Arc<dyn Directory>,
    sni: Option<String>,
    session: Option<Session>,
    client: Client,
    pending: VecDeque<Vec<Bytes>>,
    /// Asked to drop its buffers ([`Msg::Trim`]), done before it next waits.
    trim: bool,
    /// Its buffers are dropped (until the next read).
    trimmed: bool,
    /// Emptied argument vectors ([`Conn::recycle_args`]).
    spare_args: Vec<Vec<Bytes>>,
    out: BytesMut,
    skip_next: bool,
    /// A command whose answer waits until it's carried out ([`carry_out`]).
    unanswered: Option<(Vec<Bytes>, Reply)>,
    close_after: bool,
    /// Blocked until this Unix ms (0 = forever) or an unblock message.
    blocked: Option<i64>,
    /// What a command answers that waited and then wrote, until that is stored ([`Self::answer_woken`]).
    woken: Option<Bytes>,
    /// More input may be parseable without reading (batch limit reached).
    more: bool,
    stats: Arc<ConnStats>,
    /// REPLCONF options, and the replication start once SYNC/PSYNC accepted the connection.
    repl_conf: psync::ReplicaConf,
    sync: Option<psync::Start>,
    /// `out` measured like Redis' output buffer, when the soft limit was first reached (Unix
    /// seconds), and whether the output buffer limit closed the connection.
    rbuf: ReplyBuf,
    soft_since: i64,
    obuf_closed: bool,
    /// Protocol bytes of the parsed commands in `pending`.
    pending_bytes: u64,
    /// What Redis has parsed off the front of the input still buffered (see `publish_qbuf`).
    qb_skip: usize,
    /// The rest of a big argument being read.
    qb_want: usize,
    /// The stream can't leave the event loop it started on (TLS).
    unmovable: bool,
    /// The database's connection limits as last seen (generation + 1, 0: none yet).
    limits: std::cell::Cell<(u64, redis_engine::hub::ConnLimits)>,
    /// Until the client has signed in ([`serve_placed`]).
    place: Option<Place>,
}

pub async fn serve<S>(stream: S, peer: SocketAddr, local: SocketAddr, dir: Arc<dyn Directory>, fd: i64)
where
    S: Portable,
{
    serve_with(stream, peer, local, dir, None, fd).await
}

/// Serve a connection; `sni` is the TLS server name the client asked for (database routing) and
/// `fd` the socket's descriptor (-1 if none), shown by CLIENT LIST.
pub async fn serve_with<S>(stream: S, peer: SocketAddr, local: SocketAddr, dir: Arc<dyn Directory>, sni: Option<String>, fd: i64)
where
    S: Portable,
{
    serve_placed(stream, peer, local, dir, sni, fd, None).await
}

/// [`serve_with`], for a client that has a `place` among those that haven't signed in: its connection ends if that is lost.
pub async fn serve_placed<S>(stream: S, peer: SocketAddr, local: SocketAddr, dir: Arc<dyn Directory>, sni: Option<String>, fd: i64, place: Option<Place>)
where
    S: Portable,
{
    let Some(its) = place.clone() else { return serve_signing(stream, peer, local, dir, sni, fd, None).await };
    tokio::select! {
        biased;
        () = serve_signing(stream, peer, local, dir, sni, fd, place) => {}
        () = its.lost() => tracing::debug!(%peer, "redis: a client that hadn't signed in lost its place"),
    }
}

async fn serve_signing<S>(mut stream: S, peer: SocketAddr, local: SocketAddr, dir: Arc<dyn Directory>, sni: Option<String>, fd: i64, place: Option<Place>)
where
    S: Portable,
{
    let (tx, rx) = mpsc::unbounded_channel();
    let sink: Arc<dyn Sink> = Arc::new(ConnSink { tx });
    let mut client = Client::with_sink(next_client_id(), sink);
    client.addr = peer.to_string();
    client.laddr = local.to_string();
    let stats = Arc::new(ConnStats::default());
    stats.fd.store(fd, Ordering::Relaxed);
    stats.last_interaction.store(redis_engine::util::now_ms() / 1000, Ordering::Relaxed);
    client.conn = Some(stats.clone());
    client.defer_pushes = true;
    let session = dir.anonymous().await;
    if let Some(s) = &session
        && !admit(&s.db)
    {
        // Turned away before reading anything, like Redis' acceptCommonHandler.
        let _ = stream.write_all(b"-ERR max number of clients reached\r\n").await;
        let _ = stream.flush().await;
        return;
    }
    client.authenticated = session.is_some();
    if let Some(s) = &session {
        if let Some(p) = &place {
            p.signed_in();
        }
        client.user = s.user.clone();
        s.user.watch(client.id, client.sink.as_ref().unwrap());
        s.db.io.accepted.fetch_add(1, Ordering::Relaxed);
        register(&s.db, &client);
    }
    let conn = Conn {
        dir,
        sni,
        session,
        client,
        pending: VecDeque::new(),
        trim: false,
        trimmed: false,
        spare_args: Vec::new(),
        out: BytesMut::new(),
        skip_next: false,
        unanswered: None,
        close_after: false,
        blocked: None,
        woken: None,
        more: false,
        stats,
        repl_conf: Default::default(),
        sync: None,
        rbuf: ReplyBuf::default(),
        soft_since: 0,
        obuf_closed: false,
        pending_bytes: 0,
        qb_skip: 0,
        qb_want: 0,
        unmovable: false,
        limits: Default::default(),
        place,
    };
    run(Parked { conn, stream, inbuf: BytesMut::new(), rx }).await
}

/// A socket the connection can take to another event loop ([`crate::cores`]).
pub trait Portable: AsyncRead + AsyncWrite + Unpin + Send + Sized + 'static {
    type Detached: Send + 'static;
    /// Leave the current event loop (`Err`: this kind of stream stays where it is).
    fn detach(self) -> Result<Self::Detached, Self>;
    /// Join the event loop this runs on.
    fn attach(d: Self::Detached) -> std::io::Result<Self>;
}

impl Portable for tokio::net::TcpStream {
    type Detached = std::net::TcpStream;
    fn detach(self) -> Result<Self::Detached, Self> {
        // `into_std` leaves the socket non-blocking, as `from_std` wants it.
        self.into_std().map_err(|_| unreachable!("a TcpStream detaches"))
    }
    fn attach(d: Self::Detached) -> std::io::Result<Self> {
        tokio::net::TcpStream::from_std(d)
    }
}

/// TLS session state can't be rebuilt elsewhere: the connection stays on the loop it started on.
impl Portable for tokio_rustls::server::TlsStream<tokio::net::TcpStream> {
    type Detached = std::convert::Infallible;
    fn detach(self) -> Result<Self::Detached, Self> {
        Err(self)
    }
    fn attach(d: Self::Detached) -> std::io::Result<Self> {
        match d {}
    }
}

/// Any stream, kept on the event loop it started on like TLS: a connection spliced from another
/// node, or one with bytes already read put back in front.
pub struct Fixed<S>(pub S);

impl<S: AsyncRead + Unpin> AsyncRead for Fixed<S> {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Fixed<S> {
    fn poll_write(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_shutdown(cx)
    }
    fn poll_write_vectored(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, bufs: &[std::io::IoSlice<'_>]) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write_vectored(cx, bufs)
    }
    fn is_write_vectored(&self) -> bool {
        self.0.is_write_vectored()
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Portable for Fixed<S> {
    type Detached = std::convert::Infallible;
    fn detach(self) -> Result<Self::Detached, Self> {
        Err(self)
    }
    fn attach(d: Self::Detached) -> std::io::Result<Self> {
        match d {}
    }
}

/// A connection between event loops.
struct Parked<S> {
    conn: Conn,
    stream: S,
    inbuf: BytesMut,
    rx: mpsc::UnboundedReceiver<Msg>,
}

/// How [`Conn::drive`] ended.
enum Exit {
    Close,
    /// Continue on another event loop.
    Move(crate::cores::Place),
}

fn run<S: Portable>(p: Parked<S>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async move {
        let Parked { mut conn, stream, mut inbuf, mut rx } = p;
        let (mut rd, mut wr) = tokio::io::split(stream);
        match conn.drive(&mut rd, &mut wr, &mut inbuf, &mut rx).await {
            Exit::Close => conn.cleanup(),
            Exit::Move(place) => match rd.unsplit(wr).detach() {
                Ok(d) => crate::cores::pool().spawn_built(place, move || async move {
                    match S::attach(d) {
                        Ok(stream) => run(Parked { conn, stream, inbuf, rx }).await,
                        Err(_) => conn.cleanup(),
                    }
                }),
                Err(stream) => {
                    conn.unmovable = true;
                    run(Parked { conn, stream, inbuf, rx }).await
                }
            },
        }
    })
}

impl Conn {
    /// The connection's loop: read, run, reply, until it closes or should go to another event
    /// loop.
    async fn drive<R, W>(&mut self, rd: &mut R, wr: &mut W, inbuf: &mut BytesMut, rx: &mut mpsc::UnboundedReceiver<Msg>) -> Exit
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        'conn: loop {
            if self.blocked.is_none() {
                let max_bulk = self.db().map_or_else(|| Limits::default().max_bulk, |db| db.hub.limits_cached(&self.limits).max_bulk as usize);
                let limits = Limits { authenticated: self.client.authenticated, max_bulk };
                let queued = self.pending.len();
                loop {
                    let mut args = self.spare_args.pop().unwrap_or_default();
                    match redis_proto::parse_request_into(inbuf, limits, &mut args) {
                        Ok(true) if args.is_empty() => self.spare_args.push(args),
                        Ok(true) => {
                            self.pending_bytes += redis_proto::command_len(&args) as u64;
                            self.pending.push_back(args);
                            if self.pending.len() >= MAX_BATCH {
                                self.more = true;
                                break;
                            }
                        }
                        Ok(false) => {
                            self.spare_args.push(args);
                            break;
                        }
                        Err(e) => {
                            Reply::Error(format!("ERR {e}")).encode(self.client.resp, &mut self.out);
                            let _ = wr.write_all(&self.out).await;
                            let _ = wr.shutdown().await;
                            // Take what the client is still sending for a moment, so closing with
                            // unread input doesn't reset the connection before it reads the error.
                            let drain = async {
                                let mut sink = vec![0u8; 64 * 1024];
                                let mut left = 64usize << 20;
                                while left > 0 {
                                    match rd.read(&mut sink).await {
                                        Ok(0) | Err(_) => break,
                                        Ok(n) => left = left.saturating_sub(n),
                                    }
                                }
                            };
                            let _ = tokio::time::timeout(Duration::from_secs(1), drain).await;
                            break 'conn;
                        }
                    }
                }
                if self.pending.len() > queued && let Some(db) = self.db() {
                    db.io.events.fetch_add(1, Ordering::Relaxed);
                }
                self.publish_qbuf(inbuf, false);
                if !self.pending.is_empty() {
                    match self.exec_core() {
                        Some(home) => self.run_pending_on(home).await,
                        None => self.run_pending(rd, wr).await,
                    }
                }
            }
            if !self.out.is_empty() && !self.flush(wr, rx).await {
                break;
            }
            if let Some(reply) = self.woken.take() {
                self.answer_woken(reply).await;
                if self.obuf_closed {
                    break;
                }
                continue;
            }
            // SYNC/PSYNC turned the connection into a replica link.
            if let Some(start) = self.sync.take() {
                self.stream_to_replica(rd, wr, inbuf, rx, start).await;
                break;
            }
            if self.close_after || self.stats.killed.load(Ordering::Relaxed) {
                break;
            }
            // On to the database's home core (or the debugger's runtime), with whatever input and
            // commands are still pending.
            if self.blocked.is_none()
                && let Some(place) = self.wants_move()
            {
                return Exit::Move(place);
            }
            // The batch limit was hit with more commands buffered: keep going without waiting.
            if self.blocked.is_none() && (!self.pending.is_empty() || self.more) {
                self.more = false;
                continue;
            }
            let deadline = match self.blocked {
                Some(d) if d > 0 => Some(d),
                _ => None,
            };
            // Idle: buffers go back to the allocator (a read grows a new one from nothing).
            if std::mem::take(&mut self.trim) && inbuf.is_empty() && self.out.is_empty() && self.pending.is_empty() {
                *inbuf = BytesMut::with_capacity(IDLE_READ);
                self.out = BytesMut::new();
                self.spare_args = Vec::new();
                self.trimmed = true;
            }
            // Room to read into (Redis' `sdsMakeRoomFor(readlen)`); a trimmed connection reads
            // its first input into the small buffer it kept.
            if !self.trimmed && inbuf.capacity() - inbuf.len() < READ_ROOM {
                inbuf.reserve(INBUF_CHUNK);
            }
            let db = self.db().cloned();
            // Read a little at a time like Redis (more only for the rest of a big argument), so the
            // query buffer limit sees what a read adds to the unparsed input.
            let mut room = (&mut *inbuf).limit(self.qb_want.max(READ_CHUNK));
            let id = self.client.id;
            let kicked = async {
                match &db {
                    Some(db) => db.leaves(id).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = kicked => break,
                r = rd.read_buf(&mut room) => match r {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        self.trimmed = false;
                        if self.stats.trimmed.load(Ordering::Relaxed) {
                            self.stats.trimmed.store(false, Ordering::Relaxed);
                        }
                        self.stats.net_in.fetch_add(n as u64, Ordering::Relaxed);
                        self.stats.last_interaction.store(redis_engine::util::now_ms() / 1000, Ordering::Relaxed);
                        if let Some(db) = &db {
                            db.io.reads.fetch_add(1, Ordering::Relaxed);
                            db.net_in.fetch_add(n as u64, Ordering::Relaxed);
                        }
                        if self.query_buffer_exceeded(inbuf.len().saturating_sub(self.qb_skip)) {
                            break;
                        }
                        self.publish_qbuf(inbuf, true);
                        if self.evict_clients() {
                            break;
                        }
                    }
                },
                Some(msg) = rx.recv() => {
                    let mut alive = true;
                    let mut next = Some(msg);
                    while let Some(msg) = next {
                        alive &= self.on_msg(msg);
                        next = rx.try_recv().ok();
                    }
                    if !alive {
                        break;
                    }
                }
                _ = sleep_until_ms(deadline.unwrap_or(0)), if deadline.is_some() => {
                    self.on_block_timeout().await;
                }
            }
        }
        Exit::Close
    }

    /// Where this connection should run now, if not here: its database's home core (or, for a
    /// database whose connections spread, another core), or the multi-thread runtime while the
    /// Lua debugger may block in place.
    fn wants_move(&self) -> Option<crate::cores::Place> {
        use crate::cores::{Place, current};
        if self.unmovable || self.sync.is_some() {
            return None;
        }
        if self.client.ldb != LdbMode::Off {
            return current().is_some().then_some(Place::Slow);
        }
        let want = self.db()?.core_for(self.client.id);
        (current() != Some(want)).then_some(Place::Core(want))
    }

    /// The home core this connection's commands run on when it is on another core thread.
    fn exec_core(&self) -> Option<usize> {
        let here = crate::cores::current()?;
        let home = self.db()?.home;
        (here != home && self.client.ldb == LdbMode::Off).then_some(home)
    }

    /// Run the parsed commands on the database's home core: the connection's state goes there
    /// and back, its socket stays here (reads, parsing and writes go on on this core).
    async fn run_pending_on(&mut self, home: usize) {
        let mut conn = std::mem::replace(self, self.placeholder());
        let handle = crate::cores::pool().handle(crate::cores::Place::Core(home)).clone();
        let task = handle.spawn(async move {
            conn.run_pending(&mut tokio::io::empty(), &mut tokio::io::sink()).await;
            conn
        });
        *self = task.await.expect("home core task");
    }

    /// A stand-in while the connection's state is away.
    fn placeholder(&self) -> Conn {
        Conn {
            dir: self.dir.clone(),
            sni: None,
            session: None,
            client: Client::new(0),
            pending: VecDeque::new(),
            trim: false,
            trimmed: false,
            spare_args: Vec::new(),
            out: BytesMut::new(),
            skip_next: false,
            unanswered: None,
            close_after: false,
            blocked: None,
            woken: None,
            more: false,
            stats: self.stats.clone(),
            repl_conf: Default::default(),
            sync: None,
            rbuf: ReplyBuf::default(),
            soft_since: 0,
            obuf_closed: false,
            pending_bytes: 0,
            qb_skip: 0,
            qb_want: 0,
            unmovable: false,
            limits: Default::default(),
            place: None,
        }
    }
}

/// How long a client may still take the rest of its answer once its database leaves.
const LAST_ANSWER: Duration = Duration::from_secs(2);

/// Attach a connection to `db` unless it already has `maxclients` of them.
fn admit(db: &Database) -> bool {
    if db.io.clients.load(Ordering::Relaxed) >= db.max_clients() {
        db.io.rejected.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    db.io.clients.fetch_add(1, Ordering::Relaxed);
    db.last_connect.store(redis_engine::util::now_ms() as u64, Ordering::Relaxed);
    db.wake_cron();
    true
}

/// Show the connection in CLIENT LIST right away unless the engine is busy (a running script):
/// then it registers with its first command.
fn register(db: &Database, client: &Client) {
    if let Some(mut eng) = db.try_engine(0) {
        eng.register_client(client);
    }
}

async fn sleep_until_ms(at_ms: i64) {
    let now = redis_engine::util::now_ms();
    if at_ms > now {
        tokio::time::sleep(std::time::Duration::from_millis((at_ms - now) as u64)).await;
    }
}

impl Conn {
    fn db(&self) -> Option<&Arc<Database>> {
        self.session.as_ref().map(|s| &s.db)
    }

    /// The query buffer as Redis would hold it: the header lines and arguments of a command
    /// still being read are parsed out of it (into argv); waiting on a big argument, only that
    /// argument in a buffer of its size.
    /// Input left over once parsed keeps the buffer the client read into as its own; a read
    /// sizes it (at least PROTO_IOBUF_LEN), the cron may shrink it in between.
    fn publish_qbuf(&mut self, inbuf: &BytesMut, read: bool) {
        let p = redis_proto::partial(inbuf);
        let len = inbuf.len() - p.skip;
        self.qb_skip = p.skip;
        self.qb_want = p.big.map_or(0, |n| (n + 2).saturating_sub(len));
        if let Some(n) = p.big {
            self.stats.qbuf_cap.store(n as u64 + 2, Ordering::Relaxed);
        } else if read {
            self.stats.qbuf_cap.store(inbuf.capacity().max(16 * 1024) as u64, Ordering::Relaxed);
        }
        // Decided once the input is parsed (a read is published before that).
        if len > 0 && !read {
            self.stats.qbuf_owned.store(true, Ordering::Relaxed);
        }
        self.stats.qbuf.store(len as u64, Ordering::Relaxed);
        self.stats.partial_argv.store(p.argv as u64, Ordering::Relaxed);
    }

    /// Take the next command to run; until the next one, CLIENT LIST counts it in the query
    /// buffer (as Redis does while running it from there).
    /// Keep a command's argument vector for the next parsed command (no allocation per
    /// command).
    fn recycle_args(&mut self, mut args: Vec<Bytes>) {
        if self.spare_args.len() < SPARE_ARGS && args.capacity() <= 16 {
            args.clear();
            self.spare_args.push(args);
        }
    }

    fn pop_pending(&mut self) -> Vec<Bytes> {
        self.stats.pending_input.store(self.pending_bytes, Ordering::Relaxed);
        let args = self.pending.pop_front().unwrap();
        self.pending_bytes -= redis_proto::command_len(&args) as u64;
        args
    }

    /// `maxmemory-clients`: close the largest clients while all of them use too much (this one
    /// included). True if this connection was evicted.
    fn evict_clients(&self) -> bool {
        let Some(db) = self.db() else { return false };
        if db.hub.limits_cached(&self.limits).client_eviction == 0 {
            return false;
        }
        // (While a script has it: the next command or the cron does it.)
        if let Some(mut eng) = db.try_engine(0) {
            eng.evict_clients(false);
        }
        self.stats.killed.load(Ordering::Relaxed)
    }

    fn write_reply(&mut self, r: &Reply) {
        if self.obuf_closed {
            return;
        }
        let before = self.out.len();
        r.encode(self.client.resp, &mut self.out);
        self.appended(self.out.len() - before);
    }

    fn write_reply_bytes(&mut self, b: &[u8]) {
        if self.client.reply_mode == ReplyMode::Off {
            return;
        }
        self.put(b);
    }

    /// Queue raw output (pushes).
    fn put(&mut self, b: &[u8]) {
        if self.obuf_closed {
            return;
        }
        self.out.extend_from_slice(b);
        self.appended(b.len());
    }

    /// Out-of-band data for the connection. False: close it.
    fn on_msg(&mut self, msg: Msg) -> bool {
        match msg {
            Msg::Push(b) => self.put(&b),
            Msg::Unblock(b, true) if self.db().is_some_and(|db| db.sync_writes.load(Ordering::Relaxed)) => self.woken = Some(b),
            Msg::Unblock(b, _) => {
                self.write_reply_bytes(&b);
                self.blocked = None;
            }
            Msg::AclChanged => return !redis_engine::acl::must_disconnect(&self.client),
            Msg::Kill => return false,
            Msg::Trim => self.trim = true,
        }
        !self.obuf_closed
    }

    fn appended(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        self.rbuf.append(n, &self.stats);
        self.check_obuf();
    }

    /// The `client-output-buffer-limit` class of the connection: replica, pubsub or normal.
    fn obuf_class(&self) -> usize {
        use redis_engine::client::{OBUF_NORMAL, OBUF_PUBSUB, OBUF_REPLICA};
        if self.stats.replica.load(Ordering::Relaxed) {
            OBUF_REPLICA
        } else if self.client.subscriptions() > 0 {
            OBUF_PUBSUB
        } else {
            OBUF_NORMAL
        }
    }

    /// `closeClientOnOutputBufferLimitReached`: past the hard limit, or the soft one for long
    /// enough, the connection is closed without sending what it has pending.
    fn check_obuf(&mut self) {
        self.rbuf.publish(&self.stats);
        if self.rbuf.mem() == 0 || self.obuf_closed {
            return;
        }
        let db = self.db().cloned();
        let limit = db.as_ref().map(|db| db.hub.limits_cached(&self.limits).obuf[self.obuf_class()]).unwrap_or_default();
        let now = redis_engine::util::now_ms() / 1000;
        if !redis_engine::client::obuf_limit_reached(self.rbuf.mem(), &limit, !self.client.authenticated, &mut self.soft_since, now) {
            return;
        }
        tracing::warn!(client = self.client.id, omem = self.rbuf.mem(), "client closed for overcoming of output buffer limits");
        if let Some(db) = &db {
            db.hub.obuf_disconnections.fetch_add(1, Ordering::Relaxed);
        }
        self.pending.clear();
        self.pending_bytes = 0;
        self.drop_output();
    }

    /// Close the connection without sending anything it has pending.
    fn drop_output(&mut self) {
        self.obuf_closed = true;
        self.close_after = true;
        self.out.clear();
        self.rbuf.clear();
        self.rbuf.publish(&self.stats);
    }

    /// `client-query-buffer-limit` (1MB before authenticating), counting commands queued in
    /// MULTI: past it the connection is closed.
    fn query_buffer_exceeded(&self, qbuf: usize) -> bool {
        let queued: usize = self.client.multi.as_ref().map_or(0, |m| m.queued.iter().flatten().map(|a| a.len()).sum());
        let used = (qbuf + queued) as u64;
        let limit = self.db().map_or_else(|| redis_engine::hub::ConnLimits::default().query_buffer, |db| db.hub.limits_cached(&self.limits).query_buffer);
        if used <= limit && (used <= 1024 * 1024 || self.client.authenticated) {
            return false;
        }
        tracing::warn!(client = self.client.id, qbuf, "closing client that reached max query buffer length");
        if let Some(db) = self.db() {
            db.hub.qbuf_disconnections.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// What the output buffer limit leaves for the next reply before it closes the connection:
    /// a reply past this is sure to break the hard limit.
    fn reply_budget(&self, db: &Database) -> u64 {
        let hard = db.hub.limits_cached(&self.limits).obuf[self.obuf_class()].hard;
        if hard == 0 {
            return u64::MAX;
        }
        hard.saturating_sub(self.rbuf.mem()) + self.rbuf.free() as u64
    }

    /// Write `out` to the socket, and flush it once its last byte is written: that may still be in a buffer on its way (TLS has
    /// one). While the socket is slow, keep taking pushes (they count
    /// against the output buffer limit, checked again periodically for the soft limit). False:
    /// the connection is gone or must close.
    async fn flush<W: AsyncWrite + Unpin>(&mut self, wr: &mut W, rx: &mut mpsc::UnboundedReceiver<Msg>) -> bool {
        enum Ev {
            Wrote(std::io::Result<usize>),
            Flushed(std::io::Result<()>),
            Msg(Option<Msg>),
            Tick,
        }
        let mut total = 0u64;
        // The socket usually takes it all at once: no timer, no select.
        while !self.out.is_empty() {
            match futures::FutureExt::now_or_never(wr.write(&self.out)) {
                Some(Ok(0) | Err(_)) => return false,
                Some(Ok(n)) => {
                    self.out.advance(n);
                    self.rbuf.sent(n);
                    self.rbuf.publish(&self.stats);
                    total += n as u64;
                }
                None => break,
            }
        }
        let mut flushed = false;
        if self.out.is_empty() {
            match futures::FutureExt::now_or_never(wr.flush()) {
                Some(Ok(())) => flushed = true,
                Some(Err(_)) => return false,
                None => {}
            }
        }
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_millis(100), Duration::from_millis(100));
        let mut leaves = None;
        while !flushed {
            let write = async {
                if self.out.is_empty() { Ev::Flushed(wr.flush().await) } else { Ev::Wrote(wr.write(&self.out).await) }
            };
            let ev = tokio::select! {
                biased;
                ev = write => ev,
                m = rx.recv() => Ev::Msg(m),
                _ = tick.tick() => Ev::Tick,
            };
            match ev {
                Ev::Wrote(Ok(0) | Err(_)) | Ev::Flushed(Err(_)) => return false,
                Ev::Flushed(Ok(())) => flushed = true,
                Ev::Wrote(Ok(n)) => {
                    self.out.advance(n);
                    self.rbuf.sent(n);
                    self.rbuf.publish(&self.stats);
                    total += n as u64;
                }
                Ev::Msg(Some(m)) => {
                    if !self.on_msg(m) {
                        return false;
                    }
                }
                Ev::Msg(None) => {}
                Ev::Tick => {
                    self.check_obuf();
                    // Its database is leaving: the rest is for a client that still takes it, but not for long.
                    if let Some(db) = self.db()
                        && db.evicting.load(Ordering::SeqCst)
                        && redis_engine::util::now_ms() >= db.kick_turn(self.client.id)
                        && leaves.get_or_insert_with(tokio::time::Instant::now).elapsed() > LAST_ANSWER
                    {
                        return false;
                    }
                }
            }
            if self.obuf_closed {
                return false;
            }
        }
        self.out.clear();
        self.stats.net_out.fetch_add(total, Ordering::Relaxed);
        if let Some(db) = self.db() {
            db.io.writes.fetch_add(1, Ordering::Relaxed);
            db.net_out.fetch_add(total, Ordering::Relaxed);
        }
        true
    }

    /// Apply CLIENT REPLY ON/OFF/SKIP to a finished command's reply.
    fn emit(&mut self, args: &[Bytes], r: Reply) {
        let is_client_reply = args.len() >= 2 && eq(&args[0], "client") && eq(&args[1], "reply");
        if is_client_reply {
            match self.client.reply_mode {
                ReplyMode::On => self.write_reply(&r),
                ReplyMode::Off => {}
                ReplyMode::Skip => {
                    self.client.reply_mode = ReplyMode::On;
                    self.skip_next = true;
                }
            }
            return;
        }
        if self.skip_next {
            self.skip_next = false;
            return;
        }
        if self.client.reply_mode == ReplyMode::Off {
            return;
        }
        self.write_reply(&r);
    }

    async fn run_pending<R, W>(&mut self, rd: &mut R, wr: &mut W)
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        while !self.pending.is_empty() && self.blocked.is_none() && !self.close_after && self.sync.is_none() {
            // A connection whose ACL user was deleted is closed (like Redis does right away).
            if self.client.user.is_deleted() {
                self.pending.clear();
        self.pending_bytes = 0;
                self.close_after = true;
                break;
            }
            // CLIENT PAUSE postpones the command until the pause ends.
            if let Some(db) = self.db().cloned()
                && db.may_be_paused(0)
            {
                let args = self.pending.front().unwrap().clone();
                self.wait_unpaused(&db, &args).await;
                if self.stats.killed.load(Ordering::Relaxed) {
                    self.close_after = true;
                    break;
                }
            }
            // Connection-level commands first (they may need to await).
            let args = self.pending.front().unwrap();
            let started = std::time::Instant::now();
            if is_intercepted(args, &self.client)
                && let Some(r) = self.intercept(args.clone()).await
            {
                let args = self.pop_pending();
                // HELLO went through the engine already; the rest is accounted here.
                if !eq(&args[0], "hello")
                    && let Some(db) = self.db().cloned()
                {
                    let micros = started.elapsed().as_micros() as u64;
                    // (Not while a script goes on and on: logging in doesn't wait for it.)
                    if let Some(mut eng) = db.engine_unless_busy_async(0).await {
                        eng.record_external(&self.client, &args, micros, &r);
                    }
                }
                self.emit(&args, r);
                continue;
            }
            let Some(db) = self.db().cloned() else {
                let args = self.pop_pending();
                self.emit(&args, Reply::error("NOAUTH Authentication required."));
                continue;
            };
            let mut n = 0u64;
            let before = db.stream_offset();
            let mut actions = Vec::new();
            // A synchronous debugging session holds the server: wait for it like Redis' clients do
            // (without tying up a worker), rather than answer BUSY.
            while db.shard(0).scripts.debugging.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            if self.client.multi.is_none() && is_kill(self.pending.front().unwrap()) && db.can_end(0).await {
                let args = self.pop_pending();
                let r = db.while_busy(&self.client, &args);
                self.emit(&args, r);
                continue;
            }
            let on_core = crate::cores::current().is_some();
            if on_core && self.client.ldb != LdbMode::Off {
                // A debugging session blocks in place: it goes on on the multi-thread runtime.
                break;
            }
            if on_core && is_long(self.pending.front().unwrap(), &self.client) {
                if !self.run_long(&db, &mut actions).await {
                    continue;
                }
                n = 1;
            } else {
                let Some(mut eng) = db.engine_unless_busy_async(0).await else {
                    if db.shard(0).scripts.debugging.load(Ordering::SeqCst) {
                        continue;
                    }
                    let args = self.pop_pending();
                    let r = db.while_busy(&self.client, &args);
                    self.emit(&args, r);
                    continue;
                };
                let evicting = db.hub.limits_cached(&self.limits).client_eviction > 0;
                // Vectors that went out with effects come back for the parser.
                let want = SPARE_ARGS.saturating_sub(self.spare_args.len());
                self.spare_args.extend(eng.take_spare_args(want));
                let mut ran = 0usize;
                while let Some(args) = self.pending.front() {
                    // A pipelined batch: a window's keys load together before its first command runs.
                    if ran.is_multiple_of(redis_engine::keyspace::PREFETCH_BATCH) && self.pending.len() > 1 {
                        eng.prefetch(self.client.db, self.pending.iter());
                    }
                    ran += 1;
                    // The first was checked before locking unless no pause was set then: one
                    // may have started since. A long command leaves the core's thread.
                    if is_intercepted(args, &self.client)
                        || (on_core && (self.client.ldb != LdbMode::Off || is_long(args, &self.client)))
                        || eng.paused_for(&mut self.client, args).is_some()
                    {
                        break;
                    }
                    // Clients past maxmemory-clients go before the command runs.
                    if evicting {
                        self.stats.pending_input.store(self.pending_bytes, Ordering::Relaxed);
                        eng.evict_clients(false);
                        if self.stats.killed.load(Ordering::Relaxed) {
                            self.pending.clear();
                            self.pending_bytes = 0;
                            self.close_after = true;
                            break;
                        }
                    }
                    let args = self.pop_pending();
                    n += 1;
                    self.client.reply_budget = self.reply_budget(&db);
                    self.client.pending_replies = !self.out.is_empty();
                    let client = &mut self.client;
                    let out = if client.ldb != LdbMode::Off {
                        // A debugging session talks to this socket from inside the call.
                        let mut io = SockIo { rd: &mut *rd, wr: &mut *wr, rt: ldb_runtime() };
                        blocking(true, || eng.with_ldb_io(&mut io, |eng| eng.call(client, &args)))
                    } else {
                        long_running(&args, || eng.call_lending(client, &args))
                    };
                    let pushes = eng.take_after_reply();
                    actions.extend(eng.take_server_actions());
                    let deadline = matches!(out, Outcome::Blocked).then(|| eng.block_deadline(self.client.id).unwrap_or(0));
                    let go_on = self.finish_call(&args, out, pushes, &actions, deadline);
                    // The command's effect may keep the vector (no copy of its arguments).
                    if let Some(args) = eng.lend(args) {
                        self.recycle_args(args);
                    }
                    if !go_on {
                        break;
                    }
                }
            }
            if let Some(i) = actions.iter().position(|a| matches!(a, ServerAction::LdbFork { .. })) {
                let ServerAction::LdbFork { child, client, args, prefix } = actions.remove(i) else { unreachable!() };
                self.out.extend_from_slice(&prefix);
                self.ldb_fork_session(rd, wr, child, client, args);
                return;
            }
            let restart = actions.iter().find_map(|a| match a {
                ServerAction::Restart { delay_ms } => Some(*delay_ms),
                _ => None,
            });
            if !actions.is_empty() {
                let done = carry_out(&db, actions, self.listening_port()).await;
                // Answered now that it's done, or isn't.
                if let Some((args, r)) = self.unanswered.take() {
                    self.emit(&args, done.err().unwrap_or(r));
                }
            }
            if let Some(delay_ms) = restart {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                self.session = None;
                self.dir.shutdown(db).await;
                return;
            }
            self.stats.pending_input.store(self.pending_bytes, Ordering::Relaxed);
            // Like Redis before sleeping: replies may have grown clients past maxmemory-clients.
            if self.evict_clients() {
                self.pending.clear();
                self.pending_bytes = 0;
                self.close_after = true;
            }
            db.touch(n);
            if db.sync_writes.load(Ordering::Relaxed) {
                let after = db.stream_offset();
                if after > before && !db.kept(after).await {
                    // It never became durable here (another node took the database over):
                    // nothing of this batch may be acknowledged.
                    self.drop_output();
                }
            }
        }
    }

    /// After a command ran: its reply and pushes, and what it means for the rest of the batch
    /// (false: stop here). `deadline` is the block's when it blocked.
    fn finish_call(&mut self, args: &[Bytes], out: Outcome, pushes: Vec<Bytes>, actions: &[ServerAction], deadline: Option<i64>) -> bool {
        if actions.iter().any(|a| matches!(a, ServerAction::LdbFork { .. })) {
            // Redis forked for a debugging session: this client is done here.
            self.pending.clear();
            self.pending_bytes = 0;
            return false;
        }
        if actions.iter().any(|a| matches!(a, ServerAction::Restart { .. })) {
            // Like a crashed or restarting server: no reply, nothing more runs.
            self.pending.clear();
            self.pending_bytes = 0;
            self.close_after = true;
            return false;
        }
        // AUTH inside EXEC switched users: the session follows (ACL changes to the new user now
        // reach this connection).
        if let Some(s) = self.session.as_mut()
            && !Arc::ptr_eq(&s.user, &self.client.user)
            && let Some(sink) = self.client.sink.as_ref()
        {
            s.user.unwatch(self.client.id);
            self.client.user.watch(self.client.id, sink);
            s.user = self.client.user.clone();
        }
        match out {
            Outcome::Reply(r) if actions.iter().any(|a| matches!(a, ServerAction::NoOne | ServerAction::ReplicaOf { .. })) => {
                self.unanswered = Some((args.to_vec(), r));
                false
            }
            Outcome::Reply(r) => {
                let quit = eq(&args[0], "quit");
                self.emit(args, r);
                for p in pushes {
                    self.put(&p);
                }
                if quit || self.obuf_closed || self.client.user.is_deleted() || self.stats.killed.load(Ordering::Relaxed) {
                    self.close_after = true;
                    return false;
                }
                true
            }
            Outcome::Blocked => {
                for p in pushes {
                    self.put(&p);
                }
                self.blocked = Some(deadline.unwrap_or(0));
                false
            }
        }
    }

    /// A command that may run long (a script, MIGRATE, DEBUG) from a core thread: it runs beside it, in
    /// turn ([`crate::long`]), so the core's other connections (BUSY replies, SCRIPT KILL) and databases
    /// go on meanwhile. False if it didn't run (the engine was busy; answered, or retried after a
    /// debugging session).
    async fn run_long(&mut self, db: &Arc<Database>, actions: &mut Vec<ServerAction>) -> bool {
        let args = self.pop_pending();
        self.client.reply_budget = self.reply_budget(db);
        self.client.pending_replies = !self.out.is_empty();
        let client = std::mem::replace(&mut self.client, Client::new(0));
        let (client, args, ran) = crate::long::command(db, client, args).await;
        self.client = client;
        let Ran { out, pushes, actions: acts, deadline, .. } = match ran {
            Ok(ran) => ran,
            Err(why) => {
                if why == Refused::Busy && db.shard(0).scripts.debugging.load(Ordering::SeqCst) {
                    // Run once the debugging session ends.
                    self.pending_bytes += redis_proto::command_len(&args) as u64;
                    self.pending.push_front(args);
                    return false;
                }
                let r = crate::long::refusal(db, why, &self.client, &args);
                self.emit(&args, r);
                return false;
            }
        };
        actions.extend(acts);
        self.finish_call(&args, out, pushes, actions, deadline);
        true
    }

    /// Wait while CLIENT PAUSE holds `args` back (shown as blocked in CLIENT LIST meanwhile).
    async fn wait_unpaused(&mut self, db: &Arc<Database>, args: &[Bytes]) {
        loop {
            // A busy script holds the engine: the command gets BUSY instead (checked first, as
            // in Redis).
            let end = match db.engine_unless_busy_async(0).await {
                Some(mut eng) => eng.paused_for(&mut self.client, args),
                None => None,
            };
            let Some(end) = end else { break };
            if self.stats.killed.load(Ordering::Relaxed) {
                break;
            }
            self.stats.postponed.store(true, Ordering::Relaxed);
            let left = (end - redis_engine::util::now_ms()).clamp(1, 10);
            tokio::time::sleep(Duration::from_millis(left as u64)).await;
        }
        self.stats.postponed.store(false, Ordering::Relaxed);
    }

    /// A command that waited was served, and wrote: it's answered once that is stored, as everything else that writes is.
    async fn answer_woken(&mut self, reply: Bytes) {
        let Some(db) = self.db().cloned() else { return };
        // (It's told before it's published: the engine is whoever's woke it until then.)
        drop(db.engine_async(0).await);
        if db.kept(db.stream_offset()).await {
            self.write_reply_bytes(&reply);
        } else {
            self.drop_output();
        }
        self.blocked = None;
    }

    async fn on_block_timeout(&mut self) {
        let Some(db) = self.db().cloned() else { return };
        // Through the guard: who else is served now can write, and effects must ship. (They hear of it themselves; its own answer wrote nothing.)
        let Some(mut eng) = db.engine_unless_busy_async(0).await else {
            // A busy script holds the engine: the timeout is handled once it lets go.
            tokio::time::sleep(Duration::from_millis(10)).await;
            return;
        };
        let r = eng.block_timeout(self.client.id);
        match r {
            Some(r) => {
                drop(eng);
                self.emit(&[], r);
                self.blocked = None;
            }
            // Served concurrently (the reply is on its way through the sink).
            None => self.blocked = Some(eng.block_deadline(self.client.id).unwrap_or(0)),
        }
    }

    /// Commands handled here rather than by an engine.
    async fn intercept(&mut self, args: Vec<Bytes>) -> Option<Reply> {
        if !is_intercepted(&args, &self.client) {
            return None;
        }
        let name = &args[0];
        if eq(name, "auth") {
            return Some(self.auth(&args).await);
        }
        if eq(name, "hello") {
            // Authenticate first if requested, then let the engine answer.
            let mut i = 2;
            while i < args.len() {
                if eq(&args[i], "auth") && i + 2 < args.len() {
                    let r = self.auth(&[args[0].clone(), args[i + 1].clone(), args[i + 2].clone()]).await;
                    if r.is_error() {
                        return Some(r);
                    }
                    i += 3;
                } else {
                    i += 1;
                }
            }
            if self.session.is_none() {
                return Some(Reply::error("NOAUTH HELLO must be called with the client already authenticated, otherwise the HELLO <proto> AUTH <user> <pass> option can be used to authenticate the client and select the RESP protocol version at the same time"));
            }
            let db = self.db().cloned().unwrap();
            let Some(mut eng) = db.engine_unless_busy_async(0).await else {
                // HELLO is answered while a script goes on.
                let replica = db.upstream.lock().is_some();
                return Some(redis_engine::commands::server::hello_beside(&mut self.client, db.hub.names.lock().clone(), &args, replica));
            };
            let r = eng.call(&mut self.client, &args);
            return Some(match r {
                Outcome::Reply(r) => r,
                Outcome::Blocked => Reply::Nil,
            });
        }
        let db = self.db()?.clone();
        if let Err(r) = redis_engine::acl::check_command(&db.acl, &self.client, &args, db.databases) {
            return Some(r);
        }
        if eq(name, "monitor") {
            let db = self.db().cloned().unwrap();
            let sink = self.client.sink.clone().unwrap();
            db.hub.add_monitor(self.client.id, redis_engine::hub::Sub { sink, resp: self.client.resp });
            self.client.monitor = true;
            return Some(Reply::Ok);
        }
        if eq(name, "wait") {
            return Some(self.wait(&args).await);
        }
        if eq(name, "failover") {
            return Some(self.failover(&args).await);
        }
        if eq(name, "waitaof") {
            return Some(self.waitaof(&args).await);
        }
        if eq(name, "shutdown") {
            return Some(self.shutdown(&args).await);
        }
        if eq(name, "replconf") {
            return Some(psync::replconf(&mut self.repl_conf, &args).unwrap_or(Reply::Raw(Bytes::new())));
        }
        if eq(name, "sync") || eq(name, "psync") {
            let (sync, n) = (eq(name, "sync"), args.len());
            if (sync && n != 1) || (!sync && n < 3) {
                return Some(Reply::error(format!("ERR wrong number of arguments for '{}' command", if sync { "sync" } else { "psync" })));
            }
            if !self.out.is_empty() {
                return Some(Reply::error("ERR SYNC and PSYNC are invalid with pending output"));
            }
            if let Err(r) = psync::accept_failover(&db, &args).await {
                return Some(r);
            }
            return Some(match psync::start(&db, &args, &self.repl_conf).await {
                Ok(start) => {
                    self.sync = Some(start);
                    Reply::Raw(Bytes::new())
                }
                Err(r) => r,
            });
        }
        None
    }

    /// Stream the database's writes to a replica that SYNC/PSYNC accepted, reading its acks.
    async fn stream_to_replica<R, W>(
        &mut self,
        rd: &mut R,
        wr: &mut W,
        inbuf: &mut BytesMut,
        rx: &mut mpsc::UnboundedReceiver<Msg>,
        start: psync::Start,
    ) where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let Some(db) = self.db().cloned() else { return };
        self.stats.replica.store(true, Ordering::Relaxed);
        // Whatever ends it, also while the replica takes nothing: it is killed, all replicas are, or the database leaves. (It
        // connects again and goes on from where it is.)
        let reset = db.replicas_reset.notified();
        let killed = async {
            while let Some(msg) = rx.recv().await {
                if matches!(msg, Msg::Kill) {
                    return;
                }
            }
            std::future::pending().await
        };
        let ends = async {
            tokio::select! {
                _ = reset => {}
                _ = killed => {}
                _ = db.leaves(self.client.id) => {}
            }
        };
        tokio::pin!(ends);
        let written = tokio::select! {
            r = wr.write_all(&start.preamble) => r.is_ok(),
            _ = &mut ends => false,
        };
        if !written {
            return;
        }
        db.io.repl_out.fetch_add(start.preamble.len() as u64, Ordering::Relaxed);
        // `redis-cli --rdb` and other snapshot-only clients: closed after the transfer.
        if start.rdb_only {
            tokio::select! {
                _ = wr.flush() => {}
                _ = &mut ends => {}
            }
            return;
        }
        let backlog = start.backlog;
        let ip = self.repl_conf.ip.clone().or_else(|| self.client.addr.rsplit_once(':').map(|(h, _)| h.to_string())).unwrap_or_default();
        let addr = SocketAddr::new(ip.parse().unwrap_or(std::net::Ipv4Addr::LOCALHOST.into()), self.repl_conf.listening_port.clamp(0, 65535) as u16);
        let rid = backlog.register(addr, db.stream_to_repl(start.offset));
        db.io.redis_replicas.fetch_add(1, Ordering::Relaxed);
        let mut offset = start.offset;
        let limits = Limits { authenticated: true, ..Limits::default() };
        loop {
            let woken = backlog.wake.notified();
            let Some(chunks) = backlog.read_from(offset) else { break };
            if !chunks.is_empty() {
                let all = async {
                    for c in chunks {
                        wr.write_all(&c).await?;
                        offset += c.len() as u64;
                        db.io.repl_out.fetch_add(c.len() as u64, Ordering::Relaxed);
                    }
                    std::io::Result::Ok(())
                };
                tokio::select! {
                    r = all => if r.is_err() {
                        break;
                    },
                    _ = &mut ends => break,
                }
                continue;
            }
            // It has all there is so far: that is flushed, too.
            let fails = async {
                if wr.flush().await.is_ok() {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                _ = fails => break,
                _ = woken => {}
                _ = &mut ends => break,
                r = rd.read_buf(inbuf) => match r {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        db.io.repl_in.fetch_add(n as u64, Ordering::Relaxed);
                        while let Ok(Some(a)) = parse_request(inbuf, limits) {
                            if let Some(o) = psync::parse_ack(&a) {
                                backlog.ack(rid, o);
                            }
                        }
                    }
                },
            }
            if self.stats.killed.load(Ordering::Relaxed) {
                break;
            }
        }
        backlog.unregister(rid);
        db.io.redis_replicas.fetch_sub(1, Ordering::Relaxed);
    }

    /// `WAIT numreplicas timeout`: replicas that acknowledged everything written so far.
    async fn wait(&mut self, args: &[Bytes]) -> Reply {
        if args.len() != 3 {
            return Reply::error("ERR wrong number of arguments for 'wait' command");
        }
        let Some(n) = parse_int(&args[1]) else { return Reply::error("ERR value is not an integer or out of range") };
        let timeout = match parse_timeout(&args[2]) {
            Ok(t) => t,
            Err(e) => return e,
        };
        let db = self.db().cloned().unwrap();
        let offset = db.repl_offset();
        // Redis replicas acknowledge every second; ask them now.
        if n > 0 && db.io.redis_replicas.load(Ordering::Relaxed) > 0 {
            db.publish_raw(&[b"REPLCONF", b"GETACK", b"*"]);
        }
        let backlog = db.backlog.lock().clone();
        match backlog {
            Some(b) => Reply::Int(crate::repl::wait_acks(&b, offset, n.max(0) as usize, timeout).await as i64),
            None if n <= 0 => Reply::Int(0),
            None => {
                // No replicas: wait out the timeout like Redis (0 blocks forever).
                if timeout.is_zero() {
                    std::future::pending::<()>().await;
                }
                tokio::time::sleep(timeout).await;
                Reply::Int(0)
            }
        }
    }

    /// `SHUTDOWN [NOSAVE | SAVE] [NOW] [FORCE] [ABORT]`. The data is always durable, so shutting
    /// down restarts the database: every client is disconnected (this one without a reply) and
    /// the database serves again on the next connection. Unless NOW, replicas first get up to
    /// `shutdown-timeout` seconds to catch up, with writes paused; SHUTDOWN ABORT cancels that.
    async fn shutdown(&mut self, args: &[Bytes]) -> Reply {
        let (mut save, mut nosave, mut now, mut force, mut abort) = (false, false, false, false, false);
        for a in &args[1..] {
            let flag = if eq(a, "nosave") {
                &mut nosave
            } else if eq(a, "save") {
                &mut save
            } else if eq(a, "now") {
                &mut now
            } else if eq(a, "force") {
                &mut force
            } else if eq(a, "abort") {
                &mut abort
            } else {
                return Reply::error("ERR syntax error");
            };
            *flag = true;
        }
        if (abort && (save || nosave || now || force)) || (save && nosave) {
            return Reply::error("ERR syntax error");
        }
        let db = self.db().cloned().unwrap();
        if abort {
            return match db.shutdown.lock().take() {
                Some(n) => {
                    n.notify_one();
                    Reply::Ok
                }
                None => Reply::error("ERR No shutdown in progress."),
            };
        }
        let timeout = db.engine_async(0).await.cfg.get(b"shutdown-timeout").first().and_then(|(_, v)| v.parse::<u64>().ok()).unwrap_or(10);
        let replicas = db.io.redis_replicas.load(Ordering::Relaxed) as usize;
        if !now && timeout > 0 && replicas > 0 {
            let cancel = Arc::new(tokio::sync::Notify::new());
            *db.shutdown.lock() = Some(cancel.clone());
            let until = redis_engine::util::now_ms() + timeout as i64 * 1000;
            let mut paused = Vec::new();
            for i in 0..db.shards.len() {
                let mut e = db.engine_async(i).await;
                paused.push(e.clients.pause.replace((until, false)));
            }
            let offset = db.repl_offset();
            db.publish_raw(&[b"REPLCONF", b"GETACK", b"*"]);
            let backlog = db.backlog.lock().clone();
            let caught_up = async {
                if let Some(b) = backlog {
                    crate::repl::wait_acks(&b, offset, replicas, std::time::Duration::from_secs(timeout)).await;
                }
            };
            let aborted = tokio::select! {
                _ = caught_up => false,
                _ = cancel.notified() => true,
            };
            db.shutdown.lock().take();
            if aborted {
                for (i, prev) in paused.into_iter().enumerate() {
                    db.engine_async(i).await.clients.pause = prev;
                }
                return Reply::error("ERR Errors trying to SHUTDOWN. Check logs.");
            }
        }
        // Release this connection's hold on the database, then restart it.
        self.session = None;
        self.dir.shutdown(db).await;
        self.close_after = true;
        Reply::Raw(Bytes::new())
    }

    /// `WAITAOF numlocal numreplicas timeout`. "Local" durability is the object-storage log.
    /// The port this server listens on (what a replica announces with REPLCONF listening-port).
    fn listening_port(&self) -> u16 {
        self.client.laddr.rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(6379)
    }

    /// FAILOVER [TO host port [FORCE]] [ABORT] [TIMEOUT ms] (`failoverCommand`): pause writes
    /// and hand over to a replica once it caught up (see [`psync::failover_cron`]).
    async fn failover(&mut self, args: &[Bytes]) -> Reply {
        let Some(db) = self.db().cloned() else { return Reply::error("NOAUTH Authentication required.") };
        if args.len() == 2 && eq(&args[1], "abort") {
            if db.failover.lock().is_none() {
                return Reply::error("ERR No failover in progress.");
            }
            psync::abort_failover(&db, "Failover manually aborted").await;
            return Reply::Ok;
        }
        let not_int = || Reply::error("ERR value is not an integer or out of range");
        let (mut timeout, mut force, mut host, mut port) = (0i64, false, None::<String>, 0i64);
        let mut j = 1;
        while j < args.len() {
            if eq(&args[j], "timeout") && j + 1 < args.len() && timeout == 0 {
                let Some(t) = redis_engine::util::parse_i64(&args[j + 1]) else { return not_int() };
                if t <= 0 {
                    return Reply::error("ERR FAILOVER timeout must be greater than 0");
                }
                timeout = t;
                j += 2;
            } else if eq(&args[j], "to") && j + 2 < args.len() && host.is_none() {
                let Some(p) = redis_engine::util::parse_i64(&args[j + 2]) else { return not_int() };
                port = p;
                host = Some(String::from_utf8_lossy(&args[j + 1]).into_owned());
                j += 3;
            } else if eq(&args[j], "force") && !force {
                force = true;
                j += 1;
            } else {
                return Reply::error("ERR syntax error");
            }
        }
        if db.failover.lock().is_some() {
            return Reply::error("ERR FAILOVER already in progress.");
        }
        if db.upstream.lock().is_some() {
            return Reply::error("ERR FAILOVER is not valid when server is a replica.");
        }
        if psync::redis_replica_count(&db) == 0 {
            return Reply::error("ERR FAILOVER requires connected replicas.");
        }
        if force && (timeout == 0 || host.is_none()) {
            return Reply::error("ERR FAILOVER with force option requires both a timeout and target HOST and IP.");
        }
        let target = match &host {
            Some(h) => match psync::find_replica(&db, h, port) {
                Some(_) => Some((h.clone(), port as u16)),
                None => return Reply::error("ERR FAILOVER target HOST and PORT is not a replica."),
            },
            None => None,
        };
        let now = redis_engine::util::now_ms();
        let f = crate::database::Failover {
            in_progress: false,
            target,
            end_ms: if timeout > 0 { now + timeout } else { 0 },
            force,
            listening_port: self.listening_port(),
        };
        // (To its end, should the client hang up.)
        let begins = crate::persist::to_its_end("a failover of a redis database", async move { Ok(db.begin_failover(f).await) });
        match begins.await {
            Ok(Ok(())) => Reply::Ok,
            Ok(Err(why)) => Reply::error(why),
            Err(_) => Reply::error("ERR FAILOVER already in progress."),
        }
    }

    async fn waitaof(&mut self, args: &[Bytes]) -> Reply {
        if args.len() != 4 {
            return Reply::error("ERR wrong number of arguments for 'waitaof' command");
        }
        // numlocal 0 or 1, numreplicas an int from 0, each checked in turn.
        let Some(local) = parse_int(&args[1]) else { return Reply::error("ERR value is not an integer or out of range") };
        if !(0..=1).contains(&local) {
            return Reply::error("ERR value is out of range, value must between 0 and 1");
        }
        let Some(replicas) = parse_int(&args[2]) else { return Reply::error("ERR value is not an integer or out of range") };
        if !(0..=i32::MAX as i64).contains(&replicas) {
            return Reply::error("ERR value is out of range, value must between 0 and 2147483647");
        }
        let timeout = match parse_timeout(&args[3]) {
            Ok(t) => t,
            Err(e) => return e,
        };
        let db = self.db().cloned().unwrap();
        let durability = db.durability.lock().clone();
        if local > 0 && durability.is_none() {
            return Reply::error("ERR WAITAOF cannot be used when numlocal is set but appendonly is disabled.");
        }
        let offset = db.repl_offset();
        let at = db.stream_offset();
        let limit = (!timeout.is_zero()).then_some(timeout);
        let started = tokio::time::Instant::now();
        let local_ok = match &durability {
            Some(d) if local > 0 => d.wait(at, limit).await,
            Some(d) => *d.durable.borrow() >= at,
            None => false,
        };
        let backlog = db.backlog.lock().clone();
        let acked = match backlog {
            Some(b) if replicas > 0 => {
                let left = if timeout.is_zero() { Duration::ZERO } else { timeout.saturating_sub(started.elapsed()).max(Duration::from_millis(1)) };
                crate::repl::wait_acks(&b, offset, replicas as usize, left).await
            }
            Some(b) => b.acked_count(offset),
            None => 0,
        };
        Reply::Array(vec![Reply::Int(local_ok as i64), Reply::Int(acked as i64)])
    }

    async fn auth(&mut self, args: &[Bytes]) -> Reply {
        let (user, pass) = match args.len() {
            2 => (None, &args[1]),
            3 => (Some(&args[1]), &args[2]),
            // Arity -2, checked before the command runs.
            1 => return Reply::Error(format!("ERR wrong number of arguments for '{}' command", redis_proto::escape(&args[0]).to_ascii_lowercase())),
            _ => return Reply::Error("ERR syntax error".into()),
        };
        let req = AuthRequest { user: user.map(|u| &u[..]), password: pass, sni: self.sni.as_deref(), client: Some(&self.client), command: &args[0], place: self.place.as_ref() };
        let waits = self.place.as_ref().map(Place::waits_for_us);
        let answer = self.dir.authenticate(req).await;
        drop(waits);
        match answer {
            Ok(s) => {
                if self.session.as_ref().is_none_or(|old| !Arc::ptr_eq(&old.db, &s.db)) {
                    if !admit(&s.db) {
                        self.close_after = true;
                        return Reply::error("ERR max number of clients reached");
                    }
                    s.db.io.accepted.fetch_add(1, Ordering::Relaxed);
                }
                if self.session.as_ref().is_some_and(|old| !Arc::ptr_eq(&old.db, &s.db)) {
                    // Switching databases: leave the old one completely.
                    self.cleanup();
                    self.client.subs.clear();
                    self.client.psubs.clear();
                    self.client.ssubs.clear();
                    self.client.multi = None;
                }
                if let Some(old) = &self.session {
                    old.user.unwatch(self.client.id);
                }
                s.user.watch(self.client.id, self.client.sink.as_ref().unwrap());
                self.client.user = s.user.clone();
                self.client.authenticated = true;
                if let Some(p) = self.place.take() {
                    p.signed_in();
                }
                register(&s.db, &self.client);
                self.session = Some(s);
                Reply::Ok
            }
            Err(AuthError::Moved) => {
                // As a failover would: the connection drops, the client reconnects.
                self.drop_output();
                Reply::Nil
            }
            Err(e) => Reply::Error(e.to_string()),
        }
    }

    /// SCRIPT DEBUG YES's EVAL: the parent lets the client go, and the session runs on the copy
    /// of the server (Redis' forked child) over this connection, which then writes what was
    /// still pending (already in `out`), the EVAL's reply, and closes.
    fn ldb_fork_session<R, W>(&mut self, rd: &mut R, wr: &mut W, mut child: Box<redis_engine::Engine>, mut client: Box<Client>, args: Vec<Bytes>)
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        self.cleanup();
        let mut io = SockIo { rd, wr, rt: ldb_runtime() };
        let out = blocking(true, || child.with_ldb_io(&mut io, |eng| eng.call(&mut client, &args)));
        if let Outcome::Reply(r) = out {
            r.encode(client.resp, &mut self.out);
        }
        self.close_after = true;
    }

    fn cleanup(&mut self) {
        if let Some(s) = self.session.take() {
            s.db.io.clients.fetch_sub(1, Ordering::Relaxed);
            s.user.unwatch(self.client.id);
            s.db.hub.remove_client(self.client.id);
            s.db.client_left(self.client.id);
        }
    }
}

fn parse_int(b: &[u8]) -> Option<i64> {
    redis_engine::util::parse_i64(b)
}

/// Milliseconds, like Redis' `getTimeoutFromObjectOrReply` with `UNIT_MILLISECONDS`.
fn parse_timeout(b: &[u8]) -> Result<Duration, Reply> {
    match parse_int(b) {
        None => Err(Reply::error("ERR timeout is not an integer or out of range")),
        Some(t) if t < 0 => Err(Reply::error("ERR timeout is negative")),
        // The deadline (now + timeout) would overflow.
        Some(t) if t > i64::MAX - redis_engine::util::now_ms() => Err(Reply::error("ERR timeout is out of range")),
        Some(t) => Ok(Duration::from_millis(t as u64)),
    }
}

/// Carry out what the engine asked for after a command (REPLICAOF). `listening_port`: this server's, which a
/// primary lists. An error is the command's answer: it wasn't done.
pub(crate) async fn carry_out(db: &Arc<Database>, actions: Vec<ServerAction>, listening_port: u16) -> Result<(), Reply> {
    for action in actions {
        match action {
            ServerAction::Restart { .. } | ServerAction::LdbFork { .. } => {}
            ServerAction::ChangeReplId => {
                *db.replid.lock() = crate::database::new_replid();
                *db.replid2.lock() = None;
            }
            ServerAction::Replicate(args) => db.publish_raw(&args.iter().map(|a| &a[..]).collect::<Vec<_>>()),
            ServerAction::NoOne => psync::switch(db, None, listening_port).await?,
            ServerAction::ReplicaOf { host, port } => psync::switch(db, Some((host, port)), listening_port).await?,
        }
    }
    Ok(())
}

/// Run `f` for `args`, letting the runtime move this worker's other tasks elsewhere first if the
/// command can run for long (a script: until it ends or is killed from another connection, which
/// must get scheduled meanwhile; MIGRATE: waits on the target over the network; DEBUG: SLEEP,
/// RELOAD, POPULATE).
pub(crate) fn long_running<R>(args: &[Bytes], f: impl FnOnce() -> R) -> R {
    let long = [&b"eval"[..], b"evalsha", b"eval_ro", b"evalsha_ro", b"fcall", b"fcall_ro", b"migrate", b"debug"].iter().any(|n| args[0].eq_ignore_ascii_case(n));
    blocking(long, f)
}

fn blocking<R>(long: bool, f: impl FnOnce() -> R) -> R {
    if long { steps::aside(f) } else { f() }
}

/// The multi-thread runtime, where a call may block in place (and do blocking socket I/O).
fn ldb_runtime() -> Option<tokio::runtime::Handle> {
    tokio::runtime::Handle::try_current().ok().filter(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
}

/// The debugging client's socket, used blocking from inside the call while the script waits for
/// its next debugger command (Redis reads and writes the socket from the Lua hook). Without a
/// multi-thread runtime it reads as closed.
struct SockIo<'a, R, W> {
    rd: &'a mut R,
    wr: &'a mut W,
    rt: Option<tokio::runtime::Handle>,
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> LdbIo for SockIo<'_, R, W> {
    fn read(&mut self, buf: &mut [u8]) -> usize {
        let Some(rt) = &self.rt else { return 0 };
        rt.block_on(self.rd.read(buf)).unwrap_or(0)
    }

    fn write(&mut self, data: &[u8]) {
        let Some(rt) = &self.rt else { return };
        // `connSendTimeout(5000)`.
        let _ = rt.block_on(tokio::time::timeout(Duration::from_secs(5), async {
            self.wr.write_all(data).await?;
            self.wr.flush().await
        }));
    }
}

/// Commands that may run long or block on I/O (scripts, MIGRATE, DEBUG), and an EXEC of any.
pub(crate) fn is_long(args: &[Bytes], client: &Client) -> bool {
    // Most commands are ruled out by their first letter.
    if !matches!(args.first().and_then(|n| n.first()).map(|c| c | 0x20), Some(b'e' | b'f' | b'm' | b'd')) {
        return false;
    }
    const LONG: [&[u8]; 8] = [b"eval", b"evalsha", b"eval_ro", b"evalsha_ro", b"fcall", b"fcall_ro", b"migrate", b"debug"];
    let long = |a: &[Bytes]| a.first().is_some_and(|n| LONG.iter().any(|l| n.eq_ignore_ascii_case(l)));
    long(args) || (eq(&args[0], "exec") && client.multi.as_ref().is_some_and(|m| m.queued.iter().any(|q| long(q))))
}

fn is_intercepted(args: &[Bytes], client: &Client) -> bool {
    let n = &args[0];
    // Most commands are ruled out by their first letter.
    if !matches!(n.first().map(|c| c | 0x20), Some(b'h' | b'm' | b'a' | b'r' | b's' | b'p' | b'w' | b'f')) {
        return false;
    }
    if eq(n, "hello") || eq(n, "monitor") {
        return true;
    }
    // AUTH inside MULTI is queued, and EXEC authenticates (`auth_in_exec`).
    if eq(n, "auth") {
        return client.multi.is_none();
    }
    // Inside MULTI these are queued (or refused) by the engine like any command.
    client.multi.is_none() && (eq(n, "replconf") || eq(n, "sync") || eq(n, "psync") || eq(n, "shutdown") || eq(n, "wait") || eq(n, "waitaof") || eq(n, "failover"))
}
