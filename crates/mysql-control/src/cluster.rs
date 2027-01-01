//! Connections in a cluster. A database is served by the holder of its lease, `mysql:db:<id>`, which
//! holds the lease for as long as the database is loaded. Any node takes a connection, greets the
//! client and checks its password; the connection then goes to the owner, where it continues
//! ([`Front`]). When the database moves later, so do its connections: at their next command.

use crate::engine::{Engine, Stored};
use futures::future::BoxFuture;
use parking_lot::Mutex;
use roll_crypto::ring::hmac;
use mysql_server::{End, Heard, Io, Link, Node, Owner, Refused, Resume, Socket, Tenure, has_closed, has_unread};
use roll_cluster::{Cluster, Guard, Route};
use roll_edge::splice::{self, Hop, Signer};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, OnceLock, Weak};
use std::task::{Context, Poll};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

/// What spliced connections carry ([`Hop::product`]).
pub const PRODUCT: &str = "mysql";
/// Nodes a connection may go through. One whose database moves on after that closes, and the client
/// connects anew.
const MAX_HOPS: u8 = 3;

fn key(id: &str) -> String {
    format!("{PRODUCT}:db:{id}")
}

/// How long a dead node's lease lasts.
fn ride_out(c: &Cluster) -> Duration {
    c.config().lease_ttl + c.config().lease_margin
}

/// So long a node has to be missing among the members until what it had with this one is over: it counts as
/// missing first, and its leases run out after that.
fn missing(c: &Cluster) -> Duration {
    c.config().lease_ttl.saturating_sub(c.config().node_ttl)
}

struct Leases(Arc<Cluster>);

struct Held(Guard, Arc<Cluster>);

impl Tenure for Held {
    fn ending(&self) -> BoxFuture<'static, ()> {
        Box::pin(self.0.ending())
    }

    /// The stay, not the lease's epoch: another node may have had it since, and after a lease that was
    /// given back an epoch goes by the time alone, which two nodes may see a second apart.
    fn holds(&self) -> bool {
        self.1.tenure(self.0.key()) == Some(self.0.tenure())
    }
}

impl Owner for Leases {
    fn is_elsewhere(&self, db: &str) -> bool {
        let (c, key) = (&self.0, key(db));
        !c.owns(&key) && c.preferred(&key).is_some_and(|n| n.id != c.node_id())
    }

    fn claim<'a>(&'a self, db: &'a str) -> BoxFuture<'a, Result<Box<dyn Tenure>, Refused>> {
        Box::pin(async move {
            let until = Instant::now() + ride_out(&self.0);
            loop {
                match self.0.route_async(&key(db)).await {
                    Ok(Route::Local(guard)) => return Ok(Box::new(Held(guard, self.0.clone())) as Box<dyn Tenure>),
                    Ok(Route::Forward(node)) => return Err(Refused::Elsewhere(node.url)),
                    Ok(Route::Unavailable { retry_after }) if Instant::now() < until => tokio::time::sleep(retry_after.min(Duration::from_millis(200))).await,
                    Ok(Route::Unavailable { .. }) => return Err(Refused::Moving),
                    Err(e) => {
                        tracing::warn!(db, error = %e, "asking which node serves a database failed");
                        return Err(Refused::Moving);
                    }
                }
            }
        })
    }
}

/// A connection brings a command, and this node is in the last half of its time: it goes to nobody any more.
fn too_late(resume: &Resume, last: &CancellationToken) -> bool {
    resume.asks() && last.is_cancelled()
}

/// A node's answer to a connection it is given: it serves it, or its database is another's.
const MINE: u8 = 1;
const NOT_MINE: u8 = 0;
/// And the giver's to the first: from here on it's the other's, whatever happens. A connection comes
/// with a command, and may be given again only while nobody can have begun to run that. So the owner
/// begins with this, and who has sent it, or tried to, gives the connection to nobody else.
const YOURS: u8 = 2;

/// The owner's side of that. True: it's this node's now.
async fn take(io: &mut (impl AsyncRead + AsyncWrite + Unpin), mine: bool) -> std::io::Result<bool> {
    io.write_all(&[if mine { MINE } else { NOT_MINE }]).await?;
    io.flush().await?;
    Ok(mine && io.read_u8().await? == YOURS)
}

/// The giver's: whether the other node would take it. Nothing of it runs there yet.
async fn wanted(io: &mut (impl AsyncRead + Unpin)) -> std::io::Result<()> {
    match io.read_u8().await? {
        MINE => Ok(()),
        _ => Err(std::io::Error::other("the database isn't that node's")),
    }
}

/// It's the other node's now. Should this fail, that one may have it all the same: the connection is
/// over then, and nobody else gets it.
async fn give(io: &mut (impl AsyncWrite + Unpin)) {
    let given = async {
        io.write_all(&[YOURS]).await?;
        io.flush().await
    };
    let _ = tokio::time::timeout(Duration::from_secs(10), given).await;
}
/// So much takes some 10 ms to copy and sign: more doesn't keep the thread from others.
const MUCH_TO_SIGN: usize = 8 << 20;
/// More than [`Resume`] sends.
const MAX_RESUME: usize = 100 << 20;

/// Vouches for a [`Resume`]: it says who is logged in, so it counts only as this cluster's node wrote it,
/// for the node and the database it was written for, and on the one connection it was written for.
///
/// The receiver begins, with a random number (16 bytes) that it has never used and won't again. The
/// answer is an HMAC over that and all the rest (32), the sender's URL after its length (2), and what `Resume`
/// writes. So nothing has to be remembered, no clocks have to agree, and what was once sent is of no use to
/// anybody: also not after a restart, when a node has forgotten all it ever saw.
struct Seal(hmac::Key);

impl Seal {
    fn new(secret: &[u8]) -> Self {
        Self(hmac::Key::new(hmac::HMAC_SHA256, &[b"roll-mysql-resume:", secret].concat()))
    }

    /// (Every field but the last has its length before it.)
    fn message(number: &[u8; 16], from: &str, node: &str, db: &str, resume: &[u8]) -> Vec<u8> {
        let mut m = Vec::with_capacity(resume.len() + from.len() + node.len() + db.len() + 40);
        m.extend_from_slice(number);
        for s in [from, node, db] {
            m.extend_from_slice(&(s.len() as u64).to_be_bytes());
            m.extend_from_slice(s.as_bytes());
        }
        m.extend_from_slice(resume);
        m
    }

    /// From node `me` to `node`.
    async fn send(&self, resume: &Resume, me: &str, node: &str, io: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> std::io::Result<()> {
        let len = u16::try_from(me.len()).map_err(std::io::Error::other)?;
        let mut bytes = Vec::new();
        resume.send(&mut bytes).await?;
        let mut number = [0; 16];
        io.read_exact(&mut number).await?;
        let sign = || hmac::sign(&self.0, &Self::message(&number, me, node, resume.database(), &bytes));
        let mac = if bytes.len() < MUCH_TO_SIGN { sign() } else { steps::computes_aside(sign) };
        io.write_all(mac.as_ref()).await?;
        io.write_u16(len).await?;
        io.write_all(me.as_bytes()).await?;
        io.write_all(&bytes).await?;
        io.flush().await
    }

    /// What [`Seal::send`] writes for database `db` to this node, `me`; and which node wrote it.
    async fn receive(&self, me: &str, db: &str, io: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> std::io::Result<(String, Resume)> {
        let refused = |why: &str| std::io::Error::new(std::io::ErrorKind::PermissionDenied, why.to_string());
        let number: [u8; 16] = roll_crypto::random_array();
        io.write_all(&number).await?;
        io.flush().await?;
        let mut mac = [0; 32];
        io.read_exact(&mut mac).await?;
        let mut from = vec![0; io.read_u16().await?.into()];
        io.read_exact(&mut from).await?;
        let from = String::from_utf8(from).map_err(|_| refused("its sender has no name"))?;
        let len = io.read_u32_le().await?;
        if len as usize > MAX_RESUME {
            return Err(refused("it is too large"));
        }
        let mut bytes = len.to_le_bytes().to_vec();
        io.take(len.into()).read_to_end(&mut bytes).await?;
        let verify = || hmac::verify(&self.0, &Self::message(&number, &from, me, db, &bytes), &mac);
        let verified = if bytes.len() < MUCH_TO_SIGN { verify() } else { steps::computes_aside(verify) };
        verified.map_err(|_| refused("it isn't this cluster's, or not for this connection, node and database"))?;
        let resume = Resume::receive(&mut &bytes[..]).await?;
        if resume.database() != db {
            return Err(refused("it is another database's"));
        }
        Ok((from, resume))
    }
}

/// Every connection that reaches this node, from clients and from other nodes.
pub struct Front {
    node: Arc<Node<Stored>>,
    cluster: Option<Member>,
    through: Through,
}

/// The connections on this node, and those that only pass through it, on their way to another one's database.
#[derive(Default)]
struct Through {
    /// All of them: one may begin to pass through at any moment.
    count: AtomicUsize,
    /// This node stops: each ends once nobody waits for anything on it.
    leaving: CancellationToken,
    /// Three tenths of its time are over: each ends in its next pause, though its client never pauses for long. (It may be in a
    /// transaction, which is undone.)
    soon: CancellationToken,
    /// Half of it is: nothing new is passed on. Who has asked something has the other half for its answer, and nobody is left not
    /// knowing whether a commit was made, unless that takes longer.
    last: CancellationToken,
    /// A tenth of its time.
    tenth: OnceLock<Duration>,
    /// And now, whatever goes on.
    over: CancellationToken,
}

struct Member {
    cluster: Arc<Cluster>,
    signer: Signer,
    seal: Seal,
    entries: Entries,
}

/// The nodes through which clients of this one's databases came, each looked after for as long as there are any
/// ([`LOOK`]): when one is gone without a word, nothing ends its connections for a quarter of an hour, if an
/// answer was on its way. Its clients come again before that, by another node, and would meet their own locks.
#[derive(Clone, Default)]
struct Entries(Arc<Mutex<HashMap<String, Weak<Entry>>>>);

struct Entry(CancellationToken);

impl Entries {
    /// Node `url`, which `is_there` says of it, until it has been missing for `long`.
    fn of(&self, url: &str, is_there: impl Fn(&str) -> bool + Send + 'static, long: Duration) -> Arc<Entry> {
        let mut all = self.0.lock();
        if let Some(e) = all.get(url).and_then(Weak::upgrade).filter(|e| !e.0.is_cancelled()) {
            return e;
        }
        let entry = Arc::new(Entry(CancellationToken::new()));
        let (its, all_of_them, url) = (Arc::downgrade(&entry), self.clone(), url.to_string());
        all.insert(url.clone(), its.clone());
        drop(all);
        tokio::spawn(async move {
            let mut gone: Option<Instant> = None;
            loop {
                tokio::time::sleep(LOOK).await;
                let Some(entry) = its.upgrade() else { break };
                if is_there(&url) {
                    gone = None;
                } else if gone.get_or_insert_with(Instant::now).elapsed() >= long {
                    tracing::info!(node = url, "mysql: the connections that came by a node end: it doesn't answer any more");
                    entry.0.cancel();
                    break;
                }
            }
            let mut all = all_of_them.0.lock();
            // There may be another by now.
            if all.get(&url).is_some_and(|e| e.ptr_eq(&its)) {
                all.remove(&url);
            }
        });
        entry
    }
}

/// A connection by another node: its client leaves when that node is gone, if not before.
struct By<S> {
    io: S,
    entry: Arc<Entry>,
    /// For each direction, whose tasks may be two.
    gone: [Pin<Box<WaitForCancellationFutureOwned>>; 2],
}

impl<S> By<S> {
    fn new(io: S, entry: Arc<Entry>) -> Self {
        let gone = || Box::pin(entry.0.clone().cancelled_owned());
        By { io, gone: [gone(), gone()], entry }
    }

    fn poll_gone(&mut self, way: usize, cx: &mut Context<'_>) -> bool {
        // (Once it is, it isn't to be asked again.)
        self.entry.0.is_cancelled() || self.gone[way].as_mut().poll(cx).is_ready()
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for By<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        if self.poll_gone(0, cx) {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.io).poll_read(cx, out)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for By<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<std::io::Result<usize>> {
        if self.poll_gone(1, cx) {
            return Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()));
        }
        Pin::new(&mut self.io).poll_write(cx, b)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        if self.poll_gone(1, cx) {
            return Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()));
        }
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        if self.poll_gone(1, cx) {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

impl Front {
    /// With a cluster, databases are served here only while this node holds their leases.
    pub fn new(engine: &Engine, cluster: Option<Arc<Cluster>>) -> anyhow::Result<Arc<Self>> {
        let node = engine.node.clone();
        let cluster = match cluster {
            Some(c) => {
                node.set_owner(Arc::new(Leases(c.clone())));
                engine.join(c.clone());
                let signer = Signer::new(&String::from_utf8_lossy(&c.config().secret))?;
                let seal = Seal::new(&c.config().secret);
                Some(Member { cluster: c, signer, seal, entries: Entries::default() })
            }
            None => None,
        };
        Ok(Arc::new(Self { node, cluster, through: Through::default() }))
    }

    /// Serve a client on a connection it just opened. (Its TLS starts inside MySQL's protocol.)
    pub async fn accept(&self, socket: TcpStream, peer: SocketAddr, tls: Option<&TlsAcceptor>) {
        let (socket, link) = Socket::new(socket);
        if let Some((io, resume)) = self.node.accept(Box::new(socket), peer, tls).await {
            self.serve(io, resume, link, 0).await;
        }
    }

    /// Accept clients without TLS, for good: rolld's own port.
    pub async fn listen(self: Arc<Self>, listener: TcpListener) -> std::io::Result<()> {
        loop {
            match listener.accept().await {
                Ok((socket, peer)) => {
                    let me = self.clone();
                    tokio::spawn(async move { me.accept(socket, peer, None).await });
                }
                Err(e) => {
                    // Out of file descriptors, most likely.
                    tracing::warn!(error = %e, "mysql: accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    /// The owner's side: a connection another node sent here goes on, if its database is this node's.
    pub fn handler(self: &Arc<Self>) -> splice::StayingHandler {
        let me = self.clone();
        Arc::new(move |mut io, hop, under| {
            let me = me.clone();
            Box::pin(async move {
                let Some(m) = &me.cluster else { return };
                let arriving = async {
                    let (from, resume) = m.seal.receive(&m.cluster.config().advertise_url, &hop.tenant, &mut io).await?;
                    // (Not taken, it's offered again, and a node that knows more may have the database by then.)
                    me.node.fits(&resume).map_err(|why| std::io::Error::new(std::io::ErrorKind::InvalidData, why))?;
                    // What this node remembers of the owner is older than what brought it here.
                    m.cluster.forget_now(&key(&hop.tenant));
                    // (While it's on its way to another node, this one gives out no more guards.)
                    let mine = matches!(m.cluster.route_async(&key(&hop.tenant)).await, Ok(Route::Local(_))) || me.node.goes_on(&hop.tenant).await;
                    Ok::<_, std::io::Error>(take(&mut io, mine).await?.then_some((from, resume)))
                };
                match tokio::time::timeout(Duration::from_secs(10), arriving).await {
                    Ok(Ok(Some((from, resume)))) => {
                        let cluster = m.cluster.clone();
                        let entry = m.entries.of(&from, move |url| cluster.is_alive(url), missing(&m.cluster));
                        // The other node closes its end when the client does its own. (Whether the client takes its
                        // answer that node looks after itself.)
                        let (gone, under) = (entry.0.clone(), Arc::new(under));
                        let unread = under.clone();
                        let link = Link::new(
                            || Heard::All,
                            move || gone.is_cancelled() || under.as_ref().as_ref().is_some_and(|u| u.with(has_closed).unwrap_or(true)),
                            move || unread.as_ref().as_ref().is_some_and(|u| u.with(has_unread).unwrap_or(false)),
                        );
                        me.serve(Box::new(By::new(io, entry)), resume, link, hop.hops).await
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => tracing::warn!(db = hop.tenant, error = %e, "mysql: a connection from another node was refused"),
                    Err(_) => tracing::debug!(db = hop.tenant, "mysql: a connection from another node didn't arrive whole"),
                }
            })
        })
    }

    /// `link`: to the client, if it is this node's.
    async fn serve(&self, mut io: Io, mut resume: Resume, link: Link, hops: u8) {
        self.through.count.fetch_add(1, SeqCst);
        let _count = Uncount(&self.through.count);
        let (mut ownerless, mut tries): (Option<Instant>, _) = (None, 0);
        while let End::Elsewhere { node, io: client, resume: rest, place } = self.node.serve(io, resume, link.clone()).await {
            let Some(m) = self.cluster.as_ref().filter(|_| hops < MAX_HOPS) else {
                tracing::debug!(db = rest.database(), hops, "mysql: a connection closes: its database moved too often");
                return;
            };
            // What is asked in the last half of a stopping node's time isn't run, also if it comes by this way: its answer may have
            // no time left. (Who only logs in is told so by the owner.)
            if too_late(&rest, &self.through.last) {
                tracing::debug!(db = rest.database(), "mysql: a connection closes with a command that isn't run: this node is about to go");
                return;
            }
            match Box::pin(m.hand_over(&rest, &node, hops + 1, &self.through.last)).await {
                Ok(owner) => {
                    drop(rest);
                    Box::pin(self.pass(client, &link, owner, &node, &m.cluster)).await;
                    // (It had one of this node's places until here, though its database is elsewhere.)
                    return drop(place);
                }
                // It died, or left, or nodes don't agree yet on whose the database is now: that is
                // over once a dead node's lease is.
                Err(e) => {
                    let db = rest.database().to_string();
                    tracing::debug!(db, error = %e, "mysql: a database's owner doesn't take a connection");
                    if ownerless.get_or_insert_with(Instant::now).elapsed() > ride_out(&m.cluster) {
                        tracing::warn!(db, error = %e, "mysql: a connection closes: no node serves its database");
                        return;
                    }
                    m.cluster.forget(&key(&db));
                    // Every try looks the password up, and there may be thousands of them, all since the
                    // same moment: less and less often, and not together.
                    tokio::time::sleep(some_of(Duration::from_millis(100 << tries.min(4)))).await;
                    tries += 1;
                    // (It takes a place anew.)
                    drop(place);
                    (io, resume) = (client, *rest);
                }
            }
        }
    }

    /// Carry a connection whose database is `owner`'s, at `url`, until one of its ends is gone, that node
    /// is, or this one stops.
    async fn pass(&self, client: impl AsyncRead + AsyncWrite, link: &Link, owner: impl AsyncRead + AsyncWrite, url: &str, cluster: &Cluster) {
        let (cfg, t) = (&self.node.cfg, &self.through);
        let talk = Talk::new();
        tokio::select! {
            () = between(client, owner, &talk) => {}
            end = talk.stands_still(|| cluster.is_alive(url), missing(cluster), link) => match end {
                Still::Owner => tracing::info!(node = url, "mysql: a connection closes: its database's node doesn't answer any more"),
                // The owner can't see that, and has its transaction and its locks.
                Still::Client => tracing::debug!(node = url, "mysql: a connection closes: its client vanished with an answer on its way"),
            },
            () = async {
                t.leaving.cancelled().await;
                let soon = async {
                    t.soon.cancelled().await;
                    // (It has to hit the moment between an answer and the next command. The more there are the less often each looks.)
                    let look = Duration::from_millis(1 + t.count.load(SeqCst) as u64 / 200);
                    let tenth = t.tenth.get().copied().unwrap_or(cfg.grace / 10);
                    let pauses = async {
                        if tokio::time::timeout(tenth, talk.rests(QUIET[0], Duration::ZERO, look, link)).await.is_err() {
                            talk.rests(QUIET[1], Duration::ZERO, look, link).await;
                        }
                    };
                    tokio::select! {
                        () = pauses => return,
                        () = t.last.cancelled() => {}
                    }
                    // This one never pauses: what it sends next stays here.
                    talk.ends.store(true, SeqCst);
                    talk.rests(QUIET[0], Duration::ZERO, look, link).await
                };
                tokio::select! {
                    () = talk.rests(cfg.idle_grace, cfg.spread, LOOK_IN, link) => {}
                    () = soon => {}
                }
            } => {}
            () = t.over.cancelled() => {}
        }
    }

    /// Before the process ends. Who waited for a database that has just left hears its next owner, by this node; and connections
    /// that pass through it have as long as its own.
    pub async fn shutdown(&self) {
        self.shutdown_within(self.node.cfg.grace).await
    }

    /// The same, if there is less time than that.
    pub async fn shutdown_within(&self, most: Duration) {
        let t = &self.through;
        t.leaving.cancel();
        let passing = async {
            let (began, all) = (Instant::now(), self.node.cfg.grace.min(most));
            let _ = t.tenth.set(all / 10);
            while t.count.load(SeqCst) > 0 && began.elapsed() < all {
                if began.elapsed() >= all / 10 * 3 {
                    t.soon.cancel();
                }
                if began.elapsed() >= all / 2 {
                    t.last.cancel();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // (If all have ended, somebody whose login was still going on may come yet, and is to have an answer.)
            if t.count.load(SeqCst) > 0 {
                t.over.cancel();
            }
        };
        tokio::join!(self.node.shutdown(), passing);
    }
}

struct Uncount<'a>(&'a AtomicUsize);

impl Drop for Uncount<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

/// Between half of `long` and all of it.
fn some_of(long: Duration) -> Duration {
    long.mul_f64(0.5 + f64::from(u16::from_le_bytes(roll_crypto::random_array())) / f64::from(u16::MAX) / 2.0)
}

/// How often it's looked whether somebody is still there: a node that owes an answer, a client that hasn't
/// acknowledged its own, a node that clients came by. That asks nobody.
const LOOK: Duration = Duration::from_secs(2);
/// How often it's looked whether somebody still waits for an answer, on a connection of a node that stops.
const LOOK_IN: Duration = Duration::from_millis(50);
/// When three tenths of a stopping node's time are over a connection ends at its next pause, of so long for a tenth, and then of so
/// long: an answer may come in parts, and in a pause between two of them nobody seems to wait. Who asks again sooner than that every
/// time isn't caught in a pause. So in the last step, the second half, nothing new is passed on to the owner: what is asked then
/// surely isn't run, and what was asked before has all of that half for its answer.
const QUIET: [Duration; 2] = [Duration::from_millis(50), Duration::from_millis(10)];
/// An answer that is longer than this is in the middle more often than at its end: after one the first of [`QUIET`] counts to the
/// end. (What says that something is stored is short.)
const LONG: usize = 16 << 10;
/// So long after an owner's last byte its answer counts as whole. (What passes isn't read: its next part
/// may be on its way.)
const WHOLE: Duration = Duration::from_secs(30);

/// Which end of a connection stands still.
#[derive(Debug, PartialEq)]
enum Still {
    Owner,
    Client,
}

/// Who said something last on a connection that passes through, and when.
struct Talk {
    /// The client did, so it waits for an answer.
    last: Mutex<(bool, Instant)>,
    /// Once the owner has said something, nothing of the client's is passed on any more.
    ends: AtomicBool,
    /// How long the answer to the client's last command is so far.
    answer: AtomicUsize,
    said: Notify,
}

impl Talk {
    /// A connection is handed on with a command.
    fn new() -> Self {
        let t = Talk { last: Mutex::new((true, Instant::now())), ends: AtomicBool::new(false), answer: AtomicUsize::new(0), said: Notify::new() };
        t.said.notify_one();
        t
    }

    fn says(&self, client: bool, bytes: usize) {
        let answer = if client { 0 } else { self.answer.load(SeqCst).saturating_add(bytes) };
        self.answer.store(answer, SeqCst);
        *self.last.lock() = (client, Instant::now());
        self.said.notify_one();
    }

    /// The client's next command isn't passed on: this is the last step, and the one before was answered.
    fn is_over(&self) -> bool {
        self.ends.load(SeqCst) && !self.last.lock().0
    }

    /// Returns when an answer is awaited from a node that has been gone for `long`: it is paused, or its
    /// network is cut, so nothing ends the connection. Or when an answer is on its way to a client that is gone.
    /// While nobody waits for anything nothing happens here, no timer either.
    async fn stands_still(&self, is_there: impl Fn() -> bool, long: Duration, client: &Link) -> Still {
        loop {
            self.said.notified().await;
            let mut gone: Option<Instant> = None;
            loop {
                tokio::time::sleep(LOOK).await;
                if is_there() {
                    gone = None;
                } else if gone.get_or_insert_with(Instant::now).elapsed() >= long {
                    return Still::Owner;
                }
                let has = client.heard();
                if has == Heard::Gone {
                    return Still::Client;
                }
                let (waits, since) = *self.last.lock();
                if gone.is_none() && !waits && since.elapsed() > WHOLE && has == Heard::All {
                    break;
                }
            }
        }
    }

    /// Returns when nobody waits for an answer, no command of the client's is here unread, the client has all that was sent to it (one that reads slowly is in the middle of
    /// its answer), and nothing was said for `silent` (it may be in a transaction), and then some time of `spread`, so that not
    /// all come back at once. An owner that pauses for longer than that in the middle of an answer can't be told from one that
    /// is done: what passes isn't read.
    /// `look`: so often while somebody waits.
    async fn rests(&self, silent: Duration, spread: Duration, look: Duration, client: &Link) {
        loop {
            let (waits, since) = *self.last.lock();
            // (What isn't passed on any more isn't waited for either.)
            let unread = || client.has_unread() && !self.is_over();
            let waits = waits || client.heard() == Heard::Waiting || unread();
            let silent = if self.answer.load(SeqCst) > LONG { silent.max(QUIET[0]) } else { silent };
            if waits || since.elapsed() < silent {
                tokio::time::sleep(if waits { look } else { silent.saturating_sub(since.elapsed()) }).await;
                continue;
            }
            tokio::time::sleep(spread.mul_f64(f64::from(u16::from_le_bytes(roll_crypto::random_array())) / f64::from(u16::MAX))).await;
            if self.last.lock().1 == since && client.heard() != Heard::Waiting && !unread() {
                return;
            }
        }
    }
}

/// Carry a connection for as long as the owner has it. Its end is the client's: when the owner closes,
/// or its node dies, an idle client has to see that at once, not when it next sends something. (When
/// the client is gone the owner hears so, and ends what runs for it.)
async fn between(client: impl AsyncRead + AsyncWrite, owner: impl AsyncRead + AsyncWrite, talk: &Talk) {
    let (mut from_client, mut to_client) = tokio::io::split(client);
    let (mut from_owner, mut to_owner) = tokio::io::split(owner);
    let asks = async {
        let _ = carry(&mut from_client, &mut to_owner, |n| !talk.is_over() && { talk.says(true, n); true }).await;
        if talk.is_over() {
            return std::future::pending::<()>().await;
        }
        let _ = to_owner.shutdown().await;
        std::future::pending::<()>().await
    };
    tokio::select! {
        r = carry(&mut from_owner, &mut to_client, |n| { talk.says(false, n); true }) => {
            if let Err(e) = r {
                tracing::debug!(error = %e, "mysql: a connection to another node ended");
            }
            let _ = to_client.shutdown().await;
        }
        () = asks => {}
    }
}

/// Everything from `from` to `to`, until its end. `some`: so many bytes came. If it answers `false` they and what follows go nowhere.
async fn carry(from: &mut (impl AsyncRead + Unpin), to: &mut (impl AsyncWrite + Unpin), some: impl Fn(usize) -> bool) -> std::io::Result<()> {
    loop {
        let came = what_comes(from).await?;
        if came.is_empty() || !some(came.len()) {
            return Ok(());
        }
        to.write_all(&came).await?;
        to.flush().await?;
    }
}

/// What is there of `from` once something is, nothing at its end. Most connections rest, for days: none has a buffer while it waits.
async fn what_comes(from: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Vec<u8>> {
    std::future::poll_fn(|cx| {
        let mut here = [std::mem::MaybeUninit::uninit(); 8 << 10];
        let mut here = ReadBuf::uninit(&mut here);
        std::task::ready!(Pin::new(&mut *from).poll_read(cx, &mut here))?;
        Poll::Ready(Ok(here.filled().to_vec()))
    })
    .await
}

impl Member {
    /// Give a connection to `node`, whose answer it is then to serve it. An error: it didn't take it.
    /// The same once it's [`too_late`]. Nothing of it runs there then.
    async fn hand_over(&self, resume: &Resume, node: &str, hops: u8, last: &CancellationToken) -> std::io::Result<impl AsyncRead + AsyncWrite + Unpin + use<>> {
        let hop = Hop { product: PRODUCT.into(), tenant: resume.database().into(), client: resume.peer(), sni: None, login: None, hops };
        let offered = async {
            let mut owner = splice::connect(node, &self.signer, &hop).await?;
            self.seal.send(resume, &self.cluster.config().advertise_url, node, &mut owner).await?;
            wanted(&mut owner).await?;
            Ok::<_, std::io::Error>(owner)
        };
        let mut owner = tokio::time::timeout(Duration::from_secs(10), offered).await.map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
        if too_late(resume, last) {
            return Err(std::io::Error::other("this node is about to go"));
        }
        give(&mut owner).await;
        Ok(owner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SCHEMA;

    /// A login for `app` of `my-1`, as [`Resume`] writes it.
    /// (Written out, to begin with the format's version: `VERSION` in mysql-server's resume.rs.)
    fn login() -> Vec<u8> {
        let text = |s: &str| [&[s.len() as u8][..], s.as_bytes()].concat();
        let body = [&[5, 7, 0, 0, 0][..], &text("my-1"), &text("app"), &text("127.0.0.1:5"), &text("%"), &[0; 29], &[100, 0, 0, 0], &[0; 4], &[0, 3, 1], &[0, 255, 0], &text(SCHEMA), &[0; 4]].concat();
        [&(body.len() as u32).to_le_bytes()[..], &body].concat()
    }

    /// It comes with a command. The owner says that it takes it, and that isn't heard: the giver offers
    /// it again, so the command may not have run.
    #[tokio::test]
    async fn a_connection_is_served_by_nobody_or_by_one_node() {
        let (mut from, mut to) = tokio::io::duplex(64);
        let (offer, taken) = tokio::join!(async { wanted(&mut from).await.unwrap(); give(&mut from).await }, take(&mut to, true));
        assert_eq!((offer, taken.unwrap()), ((), true));
        let (from, mut to) = tokio::io::duplex(64);
        let gone = async {
            tokio::task::yield_now().await;
            drop(from);
        };
        assert!(!tokio::join!(take(&mut to, true), gone).0.is_ok_and(|taken| taken), "it runs here, and where it's given next");
        let (mut from, mut to) = tokio::io::duplex(64);
        assert!(!take(&mut to, false).await.unwrap() && wanted(&mut from).await.is_err());
    }

    /// A node that stops lets a client read its answer to the end, however slowly: the owner has long sent the last of it.
    #[tokio::test]
    async fn who_still_reads_an_answer_doesnt_rest() {
        let has = Arc::new(Mutex::new(Heard::Waiting));
        let (talk, link) = (Talk::new(), Link::new({ let has = has.clone(); move || *has.lock() }, || false, || false));
        let silent = Duration::from_millis(50);
        assert!(tokio::time::timeout(4 * silent, talk.rests(silent, Duration::ZERO, LOOK_IN, &link)).await.is_err(), "it asked, and hasn't been answered");
        talk.says(false, 1);
        assert!(tokio::time::timeout(4 * silent, talk.rests(silent, Duration::ZERO, LOOK_IN, &link)).await.is_err(), "the answer is on its way");
        *has.lock() = Heard::All;
        tokio::time::timeout(Duration::from_secs(5), talk.rests(silent, Duration::ZERO, LOOK_IN, &link)).await.expect("it has all of it");
    }

    /// A node that stops looks for a moment when nobody waits. A command that has arrived is waited for, though nobody read it yet.
    #[tokio::test]
    async fn who_has_just_asked_doesnt_rest() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (mut socket, link) = Socket::new(listener.accept().await.unwrap().0);
        let (talk, soon) = (Talk::new(), Duration::from_millis(1));
        talk.says(false, 1);
        client.write_all(b"a command").await.unwrap();
        assert!(tokio::time::timeout(200 * soon, talk.rests(Duration::ZERO, Duration::ZERO, soon, &link)).await.is_err(), "it has asked");
        // (Whoever reads it says so: `carry`.)
        socket.read_exact(&mut [0; 9]).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), talk.rests(Duration::ZERO, Duration::ZERO, soon, &link)).await.expect("nobody waits");
    }

    /// A long answer comes in parts, and what follows a short pause is still its own: it isn't cut there, as it isn't after a short one.
    #[tokio::test]
    async fn a_long_answer_isnt_over_at_its_first_pause() {
        let (talk, link, ms) = (Talk::new(), Link::default(), Duration::from_millis(1));
        for (parts, least) in [(1, Duration::ZERO), (3, QUIET[0]), (1, Duration::ZERO)] {
            talk.says(true, 10);
            (0..parts).for_each(|_| talk.says(false, LONG / 2));
            let began = Instant::now();
            tokio::time::timeout(Duration::from_secs(5), talk.rests(ms, Duration::ZERO, ms, &link)).await.expect("nobody waits");
            assert!(began.elapsed() >= least, "{parts} parts: {:?}", began.elapsed());
        }
    }

    /// Near the end of a stopping node's time: what was asked is answered, and what is asked after that goes nowhere.
    #[tokio::test]
    async fn nothing_new_is_passed_on_at_the_end() {
        let ((mut client, a), (b, mut owner)) = (tokio::io::duplex(1 << 10), tokio::io::duplex(1 << 10));
        let talk = Arc::new(Talk::new());
        let (carried, link) = (talk.clone(), Link::new(|| Heard::All, || false, || true));
        let carried = tokio::spawn(async move { between(a, b, &carried).await });
        let mut got = [0; 4];
        client.write_all(b"ask1").await.unwrap();
        owner.read_exact(&mut got).await.unwrap();
        talk.ends.store(true, SeqCst);
        // In the middle of a command: the rest of it still goes on.
        client.write_all(b"more").await.unwrap();
        owner.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"more");
        let ms = Duration::from_millis;
        assert!(tokio::time::timeout(ms(100), talk.rests(ms(20), Duration::ZERO, ms(1), &link)).await.is_err(), "it waits for its answer");
        owner.write_all(b"done").await.unwrap();
        client.read_exact(&mut got).await.unwrap();
        client.write_all(b"ask2").await.unwrap();
        // (Though something of the client's may be here unread.)
        tokio::time::timeout(ms(1000), talk.rests(ms(20), Duration::ZERO, ms(1), &link)).await.expect("nobody waits");
        assert!(tokio::time::timeout(ms(50), owner.read_exact(&mut got)).await.is_err(), "it was passed on");
        carried.abort();
    }

    /// An idle client whose database's node is gone hears of it then, not at its next command. And an
    /// owner hears that the client is gone, and may still finish.
    #[tokio::test]
    async fn a_connection_ends_when_its_owner_does() {
        let ((mut client, a), (b, owner)) = (tokio::io::duplex(64), tokio::io::duplex(64));
        let carried = tokio::spawn(async move { between(a, b, &Talk::new()).await });
        drop(owner);
        let heard = tokio::time::timeout(Duration::from_secs(5), client.read(&mut [0; 9])).await;
        assert_eq!(heard.expect("an idle client isn't told").unwrap(), 0);
        // Also if the client never closes its side.
        tokio::time::timeout(Duration::from_secs(5), carried).await.expect("this node keeps the connection").unwrap();

        let ((client, a), (b, mut owner)) = (tokio::io::duplex(64), tokio::io::duplex(64));
        let carried = tokio::spawn(async move { between(a, b, &Talk::new()).await });
        drop(client);
        assert_eq!(owner.read(&mut [0; 9]).await.unwrap(), 0);
        tokio::task::yield_now().await;
        assert!(!carried.is_finished());
        drop(owner);
        carried.await.unwrap();
    }

    /// Lost, held by another node, given back so that nothing is written down of it any more, and taken
    /// again: that is another stay, however alike the two leases look.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_lease_that_is_back_isnt_the_one_that_was_lost() {
        use roll_cluster::{ClusterConfig, Memory, MemoryStore};
        let store = MemoryStore::new();
        let join = async |name: &'static str| {
            let backend = Box::new(Memory::new(store.clone()));
            let cfg = ClusterConfig::for_tests(name, format!("http://{name}"), b"a secret of the cluster".to_vec());
            tokio::task::spawn_blocking(move || Cluster::join(backend, cfg)).await.unwrap().unwrap()
        };
        let (a, b) = (join("a").await, join("b").await);
        // Whoever asks first may not be where the key belongs: taken outright.
        let take = async |c: &Arc<Cluster>| {
            let c = c.clone();
            loop {
                let c = c.clone();
                if tokio::task::spawn_blocking(move || c.acquire(&key("my-1"))).await.unwrap().unwrap().is_some() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let until = async |what: &str, is: &dyn Fn() -> bool| {
            let done = async { while !is() { tokio::time::sleep(Duration::from_millis(5)).await } };
            tokio::time::timeout(Duration::from_secs(10), done).await.unwrap_or_else(|_| panic!("{what}"));
        };
        take(&a).await;
        let first = Leases(a.clone()).claim("my-1").await.ok().unwrap();
        assert!(first.holds());
        a.fault_freeze(true);
        until("it runs out", &|| !a.owns(&key("my-1"))).await;
        assert!(!first.holds());
        take(&b).await;
        let second = Leases(b.clone()).claim("my-1").await.ok().unwrap();
        assert!(second.holds() && !first.holds());
        b.retire(&key("my-1"));
        // Still: it is being handed over.
        assert!(second.holds());
        drop(second);
        until("it is given back", &|| !b.owns(&key("my-1"))).await;
        a.fault_freeze(false);
        take(&a).await;
        assert!(a.owns(&key("my-1")));
        assert!(!first.holds(), "another node may have written in between");
    }

    /// Nodes of two releases find each other's databases, and believe each other (docs/databases/README.md, "What a release may write").
    #[test]
    fn nodes_of_two_releases_agree() {
        let of = |name| kept_formats::kept(env!("CARGO_MANIFEST_DIR"), name);
        of("lease").same(1, format!("{} {PRODUCT}", key("my-1")).as_bytes());
        of("answers").same(1, &[MINE, NOT_MINE, YOURS]);
        let message = Seal::message(&[3; 16], "http://a", "http://b", "my-1", b"resume");
        of("seal").same(1, &[&message, hmac::sign(&Seal::new(b"the cluster's secret").0, &message).as_ref()].concat());
    }

    #[tokio::test]
    async fn a_login_from_another_node_counts_once_and_only_where_it_was_sent() {
        let resume = Resume::receive(&mut &login()[..]).await.unwrap();
        let (secret, no) = (b"the cluster's secret", std::io::ErrorKind::PermissionDenied);
        // Sent to `http://b`, received there or elsewhere.
        let take = async |by: &Seal, me: &str, db: &str| {
            let (mut from, mut to) = tokio::io::duplex(1 << 16);
            let from_seal = Seal::new(secret);
            let (sent, got) = tokio::join!(from_seal.send(&resume, "http://a", "http://b", &mut from), by.receive(me, db, &mut to));
            sent.unwrap();
            got.map_err(|e| e.kind())
        };
        let b = Seal::new(secret);
        assert_eq!(take(&b, "http://b", "my-1").await.unwrap(), ("http://a".to_string(), resume.clone()));
        assert_eq!(take(&b, "http://c", "my-1").await.unwrap_err(), no, "another node");
        assert_eq!(take(&b, "http://b", "my-2").await.unwrap_err(), no, "another database");
        assert_eq!(take(&Seal::new(b"another secret"), "http://b", "my-1").await.unwrap_err(), no);
        // Somebody has listened, and says it again, or changes it on the way.
        for changed in [false, true] {
            let mut heard = Vec::new();
            {
                let (mut from, mut at) = tokio::io::duplex(1 << 16);
                let number = [7; 16];
                at.write_all(&number).await.unwrap();
                Seal::new(secret).send(&resume, "http://a", "http://b", &mut from).await.unwrap();
                drop(from);
                at.read_to_end(&mut heard).await.unwrap();
                // (After the number and the sender's name.)
                let rest = 32 + 2 + "http://a".len();
                let real = Seal::message(&number, "http://a", "http://b", "my-1", &heard[rest..]);
                assert!(hmac::verify(&b.0, &real, &heard[..32]).is_ok(), "that was a good one");
                if changed {
                    *heard.last_mut().unwrap() ^= 1;
                    assert!(hmac::verify(&b.0, &Seal::message(&number, "http://a", "http://b", "my-1", &heard[rest..]), &heard[..32]).is_err());
                }
            }
            let (mut from, mut to) = tokio::io::duplex(1 << 16);
            let again = async {
                from.read_exact(&mut [0; 16]).await.unwrap();
                from.write_all(&heard).await.unwrap();
            };
            assert_eq!(tokio::join!(again, b.receive("http://b", "my-1", &mut to)).1.map_err(|e| e.kind()).unwrap_err(), no, "a second time");
        }
    }

    /// A connection on which nobody waits for anything costs no timer; one whose answer doesn't come ends
    /// when its owner's node has been gone for as long as a lease takes.
    #[tokio::test]
    async fn an_answer_is_awaited_only_from_a_node_that_is_there() {
        let long = Duration::from_secs(1);
        let there = std::sync::atomic::AtomicBool::new(true);
        let (talk, link) = (Talk::new(), Link::default());
        let ended = talk.stands_still(|| there.load(SeqCst), long, &link);
        tokio::pin!(ended);
        assert!(tokio::time::timeout(LOOK * 2, &mut ended).await.is_err(), "a long statement is no reason");
        there.store(false, SeqCst);
        assert_eq!(tokio::time::timeout(LOOK * 3 + long, ended).await.expect("nobody tells the client"), Still::Owner);
    }

    /// The owner can't see that a client of this node is gone: this one has to end its connection.
    #[tokio::test(start_paused = true)]
    async fn an_answer_is_on_its_way_only_to_a_client_that_is_there() {
        let heard = Arc::new(Mutex::new(Heard::Waiting));
        let (its, looks) = (heard.clone(), Arc::new(AtomicUsize::new(0)));
        let counted = looks.clone();
        let link = Link::new(move || {
            counted.fetch_add(1, SeqCst);
            *its.lock()
        }, || false, || false);
        let talk = Talk::new();
        talk.says(false, 1);
        let ended = talk.stands_still(|| true, Duration::from_secs(1), &link);
        tokio::pin!(ended);
        // (`Instant::now` isn't tokio's here: it stands still, so what is awaited is awaited for good.)
        assert!(tokio::time::timeout(LOOK * 100, &mut ended).await.is_err(), "it reads slowly");
        *heard.lock() = Heard::Gone;
        assert_eq!(tokio::time::timeout(LOOK * 2, ended).await.expect("its locks stay"), Still::Client);
        assert!(looks.load(SeqCst) > 90);
    }

    /// Who came by a node that is gone has left. One that is missed for a moment is no reason, and there is one
    /// watch for each node, for as long as somebody came by it.
    #[tokio::test]
    async fn who_came_by_a_node_that_is_gone_has_left() {
        let there = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let entries = Entries::default();
        let of = |long| {
            let there = there.clone();
            entries.of("http://a", move |_| there.load(SeqCst), long)
        };
        let ((mut far, near), (_other, slow)) = (tokio::io::duplex(64), tokio::io::duplex(8));
        let mut by = By::new(near, of(LOOK));
        // One that is in the middle of an answer nobody takes.
        let mut by_too = By::new(slow, of(LOOK));
        assert_eq!(entries.0.lock().len(), 1);
        let answers = tokio::spawn(async move { by_too.write_all(&[0; 64]).await.map_err(|e| e.kind()) });
        far.write_all(b"here").await.unwrap();
        by.read_exact(&mut [0; 4]).await.unwrap();
        there.store(false, SeqCst);
        assert!(tokio::time::timeout(LOOK + LOOK / 2, by.read(&mut [0; 9])).await.is_err());
        there.store(true, SeqCst);
        assert!(tokio::time::timeout(LOOK * 2, by.read(&mut [0; 9])).await.is_err());
        there.store(false, SeqCst);
        assert_eq!(tokio::time::timeout(LOOK * 4, by.read(&mut [0; 9])).await.expect("it is waited for").unwrap(), 0);
        assert!(by.write(b"x").await.is_err());
        assert_eq!(answers.await.unwrap(), Err(std::io::ErrorKind::BrokenPipe));
        // It is back, and somebody comes by it.
        there.store(true, SeqCst);
        let mut again = By::new(tokio::io::duplex(64).0, of(LOOK));
        assert!(again.write(b"x").await.is_err_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe), "that is the other end's, which is gone");
        assert_eq!(entries.0.lock().len(), 1);
        drop((again, by));
        tokio::time::sleep(LOOK * 2).await;
        assert!(entries.0.lock().is_empty());
    }
}
