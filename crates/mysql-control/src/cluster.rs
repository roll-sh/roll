//! Connections in a cluster. A database is served by the holder of its lease, `mysql:db:<id>`, which
//! holds the lease for as long as the database is loaded. Any node takes a connection, greets the
//! client and checks its password; the connection then goes to the owner, where it continues
//! ([`Front`]). When the database moves later, so do its connections: at their next command.

use crate::engine::{Engine, Stored};
use futures::future::BoxFuture;
use parking_lot::Mutex;
use roll_crypto::ring::hmac;
use mysql_server::{End, Io, Node, Owner, Refused, Resume, Tenure};
use roll_cluster::{Cluster, Guard, Route};
use roll_edge::splice::{self, Hop, Signer};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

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

struct Leases(Arc<Cluster>);

struct Held(Guard, Arc<Cluster>);

impl Tenure for Held {
    fn ending(&self) -> BoxFuture<'static, ()> {
        Box::pin(self.0.ending())
    }

    /// The stay, not the lease's epoch: another node may have had it since, and an epoch begins at 1
    /// again after a lease that was given back.
    fn holds(&self) -> bool {
        self.1.tenure(self.0.key()) == Some(self.0.tenure())
    }
}

impl Owner for Leases {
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
/// More than [`Resume`] sends.
const MAX_RESUME: usize = 100 << 20;

/// Vouches for a [`Resume`]: it says who is logged in, so it counts only as this cluster's node wrote it,
/// for the node and the database it was written for, and on the one connection it was written for.
///
/// The receiver begins, with a random number (16 bytes) that it has never used and won't again. The
/// answer is an HMAC over that and all the rest (32), and what `Resume` writes. So nothing has to be
/// remembered, no clocks have to agree, and what was once sent is of no use to anybody: also not after
/// a restart, when a node has forgotten all it ever saw.
struct Seal(hmac::Key);

impl Seal {
    fn new(secret: &[u8]) -> Self {
        Self(hmac::Key::new(hmac::HMAC_SHA256, &[b"roll-mysql-resume:", secret].concat()))
    }

    /// (Every field but the last has its length before it.)
    fn message(number: &[u8; 16], node: &str, db: &str, resume: &[u8]) -> Vec<u8> {
        let mut m = Vec::with_capacity(resume.len() + node.len() + db.len() + 32);
        m.extend_from_slice(number);
        for s in [node, db] {
            m.extend_from_slice(&(s.len() as u64).to_be_bytes());
            m.extend_from_slice(s.as_bytes());
        }
        m.extend_from_slice(resume);
        m
    }

    async fn send(&self, resume: &Resume, node: &str, io: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> std::io::Result<()> {
        let mut bytes = Vec::new();
        resume.send(&mut bytes).await?;
        let mut number = [0; 16];
        io.read_exact(&mut number).await?;
        io.write_all(hmac::sign(&self.0, &Self::message(&number, node, resume.database(), &bytes)).as_ref()).await?;
        io.write_all(&bytes).await?;
        io.flush().await
    }

    /// What [`Seal::send`] writes for database `db` to this node, `me`.
    async fn receive(&self, me: &str, db: &str, io: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> std::io::Result<Resume> {
        let refused = |why: &str| std::io::Error::new(std::io::ErrorKind::PermissionDenied, why.to_string());
        let number: [u8; 16] = roll_crypto::random_array();
        io.write_all(&number).await?;
        io.flush().await?;
        let mut mac = [0; 32];
        io.read_exact(&mut mac).await?;
        let len = io.read_u32_le().await?;
        if len as usize > MAX_RESUME {
            return Err(refused("it is too large"));
        }
        let mut bytes = len.to_le_bytes().to_vec();
        io.take(len.into()).read_to_end(&mut bytes).await?;
        hmac::verify(&self.0, &Self::message(&number, me, db, &bytes), &mac).map_err(|_| refused("it isn't this cluster's, or not for this connection, node and database"))?;
        let resume = Resume::receive(&mut &bytes[..]).await?;
        if resume.database() != db {
            return Err(refused("it is another database's"));
        }
        Ok(resume)
    }
}

/// A client that vanished without a word (a laptop that closed, a network that is gone) is noticed within
/// two minutes: its session may hold locks others wait for. And a load balancer doesn't forget a pool's
/// idle connections, which it does after a while without a byte.
///
/// Two minutes are also what a client has that takes nothing of its answer (MySQL's own
/// `net_write_timeout` is one).
pub fn keep_alive(socket: &tokio::net::TcpStream) {
    let every = socket2::TcpKeepalive::new().with_time(Duration::from_secs(60)).with_interval(Duration::from_secs(15)).with_retries(4);
    let socket = socket2::SockRef::from(socket);
    #[cfg(target_os = "linux")]
    let unheard = socket.set_tcp_user_timeout(Some(Duration::from_secs(120)));
    #[cfg(not(target_os = "linux"))]
    let unheard = Ok(());
    if let Err(e) = socket.set_tcp_keepalive(&every).and(unheard) {
        tracing::debug!(error = %e, "mysql: a connection has no keepalive");
    }
}

/// Every connection that reaches this node, from clients and from other nodes.
pub struct Front {
    node: Arc<Node<Stored>>,
    cluster: Option<Member>,
    through: Through,
}

/// The connections that only pass through this node, on their way to another one's database.
#[derive(Default)]
struct Through {
    count: AtomicUsize,
    /// This node stops: each ends once nobody waits for anything on it.
    leaving: CancellationToken,
    /// And now, whatever goes on.
    over: CancellationToken,
}

struct Member {
    cluster: Arc<Cluster>,
    signer: Signer,
    seal: Seal,
}

impl Front {
    /// With a cluster, databases are served here only while this node holds their leases.
    pub fn new(engine: &Engine, cluster: Option<Arc<Cluster>>) -> anyhow::Result<Arc<Self>> {
        let node = engine.node.clone();
        let cluster = match cluster {
            Some(c) => {
                node.set_owner(Arc::new(Leases(c.clone())));
                let signer = Signer::new(&String::from_utf8_lossy(&c.config().secret))?;
                let seal = Seal::new(&c.config().secret);
                Some(Member { cluster: c, signer, seal })
            }
            None => None,
        };
        Ok(Arc::new(Self { node, cluster, through: Through::default() }))
    }

    /// Serve a client on a connection it just opened. (Its TLS starts inside MySQL's protocol.)
    pub async fn accept(&self, io: Io, peer: SocketAddr, tls: Option<&TlsAcceptor>) {
        if let Some((io, resume)) = self.node.accept(io, peer, tls).await {
            self.serve(io, resume, 0).await;
        }
    }

    /// Accept clients without TLS, for good: rolld's own port.
    pub async fn listen(self: Arc<Self>, listener: TcpListener) -> std::io::Result<()> {
        loop {
            match listener.accept().await {
                Ok((socket, peer)) => {
                    let _ = socket.set_nodelay(true);
                    keep_alive(&socket);
                    let me = self.clone();
                    tokio::spawn(async move { me.accept(Box::new(socket), peer, None).await });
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
    pub fn handler(self: &Arc<Self>) -> splice::Handler {
        let me = self.clone();
        Arc::new(move |mut io, hop| {
            let me = me.clone();
            Box::pin(async move {
                let Some(m) = &me.cluster else { return };
                let arriving = async {
                    let resume = m.seal.receive(&m.cluster.config().advertise_url, &hop.tenant, &mut io).await?;
                    // What this node remembers of the owner is older than what brought it here.
                    m.cluster.forget(&key(&hop.tenant));
                    let mine = matches!(m.cluster.route_async(&key(&hop.tenant)).await, Ok(Route::Local(_)));
                    Ok::<_, std::io::Error>(take(&mut io, mine).await?.then_some(resume))
                };
                match tokio::time::timeout(Duration::from_secs(10), arriving).await {
                    Ok(Ok(Some(resume))) => me.serve(Box::new(io), resume, hop.hops).await,
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => tracing::warn!(db = hop.tenant, error = %e, "mysql: a connection from another node was refused"),
                    Err(_) => tracing::debug!(db = hop.tenant, "mysql: a connection from another node didn't arrive whole"),
                }
            })
        })
    }

    async fn serve(&self, mut io: Io, mut resume: Resume, hops: u8) {
        let (mut ownerless, mut tries): (Option<Instant>, _) = (None, 0);
        while let End::Elsewhere { node, io: client, resume: rest } = self.node.serve(io, resume).await {
            let Some(m) = self.cluster.as_ref().filter(|_| hops < MAX_HOPS) else {
                tracing::debug!(db = rest.database(), hops, "mysql: a connection closes: its database moved too often");
                return;
            };
            match Box::pin(m.hand_over(&rest, &node, hops + 1)).await {
                Ok(owner) => {
                    drop(rest);
                    return Box::pin(self.pass(client, owner, &node, &m.cluster)).await;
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
                    (io, resume) = (client, *rest);
                }
            }
        }
    }

    /// Carry a connection whose database is `owner`'s, at `url`, until one of its ends is gone, that node
    /// is, or this one stops.
    async fn pass(&self, client: impl AsyncRead + AsyncWrite, owner: impl AsyncRead + AsyncWrite, url: &str, cluster: &Cluster) {
        let (cfg, t) = (&self.node.cfg, &self.through);
        t.count.fetch_add(1, SeqCst);
        let _count = Uncount(&t.count);
        let talk = Talk::new();
        // A node that says nothing counts as gone first, and its leases run out after that.
        let lease = cluster.config().lease_ttl.saturating_sub(cluster.config().node_ttl);
        tokio::select! {
            () = between(client, owner, &talk) => {}
            () = talk.stands_still(|| cluster.is_alive(url), lease) => tracing::info!(node = url, "mysql: a connection closes: its database's node doesn't answer any more"),
            () = async {
                t.leaving.cancelled().await;
                talk.rests(cfg.idle_grace, cfg.spread).await
            } => {}
            () = t.over.cancelled() => {}
        }
    }

    /// Before the process ends. Connections that pass through it have as long as its own.
    pub async fn shutdown(&self) {
        let t = &self.through;
        t.leaving.cancel();
        let passing = async {
            let until = Instant::now() + self.node.cfg.grace;
            while t.count.load(SeqCst) > 0 && Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            t.over.cancel();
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

/// How often it's looked whether a node that owes an answer is still there. That asks nobody.
const LOOK: Duration = Duration::from_secs(2);
/// So long after an owner's last byte its answer counts as whole. (What passes isn't read: its next part
/// may be on its way.)
const WHOLE: Duration = Duration::from_secs(30);

/// Who said something last on a connection that passes through, and when.
struct Talk {
    /// The client did, so it waits for an answer.
    last: Mutex<(bool, Instant)>,
    said: Notify,
}

impl Talk {
    /// A connection is handed on with a command.
    fn new() -> Self {
        let t = Talk { last: Mutex::new((true, Instant::now())), said: Notify::new() };
        t.said.notify_one();
        t
    }

    fn says(&self, client: bool) {
        *self.last.lock() = (client, Instant::now());
        self.said.notify_one();
    }

    /// Returns when an answer is awaited from a node that has been gone for `long`: it is paused, or its
    /// network is cut, so nothing ends the connection. While nobody says anything nothing happens here,
    /// no timer either.
    async fn stands_still(&self, is_there: impl Fn() -> bool, long: Duration) {
        loop {
            self.said.notified().await;
            let mut gone: Option<Instant> = None;
            loop {
                tokio::time::sleep(LOOK).await;
                if is_there() {
                    gone = None;
                } else if gone.get_or_insert_with(Instant::now).elapsed() >= long {
                    return;
                }
                let (waits, since) = *self.last.lock();
                if gone.is_none() && !waits && since.elapsed() > WHOLE {
                    break;
                }
            }
        }
    }

    /// Returns when nobody waits for an answer and the client has been silent for `silent` (it may be in
    /// a transaction), and then some time of `spread`, so that not all come back at once.
    async fn rests(&self, silent: Duration, spread: Duration) {
        loop {
            let (waits, since) = *self.last.lock();
            if waits || since.elapsed() < silent {
                tokio::time::sleep(if waits { Duration::from_millis(50) } else { silent.saturating_sub(since.elapsed()) }).await;
                continue;
            }
            tokio::time::sleep(spread.mul_f64(f64::from(u16::from_le_bytes(roll_crypto::random_array())) / f64::from(u16::MAX))).await;
            if self.last.lock().1 == since {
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
        let _ = carry(&mut from_client, &mut to_owner, || talk.says(true)).await;
        let _ = to_owner.shutdown().await;
        std::future::pending::<()>().await
    };
    tokio::select! {
        r = carry(&mut from_owner, &mut to_client, || talk.says(false)) => {
            if let Err(e) = r {
                tracing::debug!(error = %e, "mysql: a connection to another node ended");
            }
            let _ = to_client.shutdown().await;
        }
        () = asks => {}
    }
}

/// Everything from `from` to `to`, until its end. `some`: something came.
async fn carry(from: &mut (impl AsyncRead + Unpin), to: &mut (impl AsyncWrite + Unpin), some: impl Fn()) -> std::io::Result<()> {
    let mut buf = vec![0; 8 << 10];
    loop {
        let n = from.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        some();
        to.write_all(&buf[..n]).await?;
        to.flush().await?;
    }
}

impl Member {
    /// Give a connection to `node`, whose answer it is then to serve it. An error: it didn't take it.
    async fn hand_over(&self, resume: &Resume, node: &str, hops: u8) -> std::io::Result<impl AsyncRead + AsyncWrite + Unpin + use<>> {
        let hop = Hop { product: PRODUCT.into(), tenant: resume.database().into(), client: resume.peer(), sni: None, hops };
        let offered = async {
            let mut owner = splice::connect(node, &self.signer, &hop).await?;
            self.seal.send(resume, node, &mut owner).await?;
            wanted(&mut owner).await?;
            Ok::<_, std::io::Error>(owner)
        };
        let mut owner = tokio::time::timeout(Duration::from_secs(10), offered).await.map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
        give(&mut owner).await;
        Ok(owner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SCHEMA;

    /// A login for `app` of `my-1`, as [`Resume`] writes it.
    fn login() -> Vec<u8> {
        let text = |s: &str| [&[s.len() as u8][..], s.as_bytes()].concat();
        let body = [&[4, 7, 0, 0, 0][..], &text("my-1"), &text("app"), &text("127.0.0.1:5"), &text("%"), &[0; 29], &[100, 0, 0, 0], &[0; 4], &[0, 3, 1], &[0, 255, 0], &text(SCHEMA), &[0; 4]].concat();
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

    #[tokio::test]
    async fn a_login_from_another_node_counts_once_and_only_where_it_was_sent() {
        let resume = Resume::receive(&mut &login()[..]).await.unwrap();
        let (secret, no) = (b"the cluster's secret", std::io::ErrorKind::PermissionDenied);
        // Sent to `http://b`, received there or elsewhere.
        let take = async |by: &Seal, me: &str, db: &str| {
            let (mut from, mut to) = tokio::io::duplex(1 << 16);
            let from_seal = Seal::new(secret);
            let (sent, got) = tokio::join!(from_seal.send(&resume, "http://b", &mut from), by.receive(me, db, &mut to));
            sent.unwrap();
            got.map_err(|e| e.kind())
        };
        let b = Seal::new(secret);
        assert_eq!(take(&b, "http://b", "my-1").await.unwrap(), resume);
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
                Seal::new(secret).send(&resume, "http://b", &mut from).await.unwrap();
                drop(from);
                at.read_to_end(&mut heard).await.unwrap();
                let real = Seal::message(&number, "http://b", "my-1", &heard[32..]);
                assert!(hmac::verify(&b.0, &real, &heard[..32]).is_ok(), "that was a good one");
                if changed {
                    *heard.last_mut().unwrap() ^= 1;
                    assert!(hmac::verify(&b.0, &Seal::message(&number, "http://b", "my-1", &heard[32..]), &heard[..32]).is_err());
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
        let talk = Talk::new();
        let ended = talk.stands_still(|| there.load(SeqCst), long);
        tokio::pin!(ended);
        assert!(tokio::time::timeout(LOOK * 2, &mut ended).await.is_err(), "a long statement is no reason");
        there.store(false, SeqCst);
        tokio::time::timeout(LOOK * 3 + long, ended).await.expect("nobody tells the client");
    }
}
