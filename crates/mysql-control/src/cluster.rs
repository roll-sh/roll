//! Connections in a cluster. A database is served by the holder of its lease, `mysql:db:<id>`, which
//! holds the lease for as long as the database is loaded. Any node takes a connection, greets the
//! client and checks its password; the connection then goes to the owner, where it continues
//! ([`Front`]). When the database moves later, so do its connections: at their next command.

use crate::engine::{Engine, Stored};
use futures::future::BoxFuture;
use parking_lot::Mutex;
use roll_crypto::ring::hmac;
use std::collections::HashMap;
use mysql_server::{End, Io, Node, Owner, Refused, Resume, Tenure};
use roll_cluster::{Cluster, Guard, Route};
use roll_edge::splice::{self, Hop, Signer};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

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
/// A hand-over is good for this long.
const FRESH_MS: i64 = 60_000;
/// More than [`Resume`] sends.
const MAX_RESUME: usize = 100 << 20;

/// Vouches for a [`Resume`]: it says who is logged in, so it counts only as this cluster's node
/// wrote it, for the node and the database it was written for, and once.
///
/// On the wire: a random number (16 bytes), the time (8), the HMAC (32), and what `Resume` writes.
struct Seal {
    key: hmac::Key,
    /// The numbers seen lately, and when they were made.
    seen: Mutex<HashMap<[u8; 16], i64>>,
}

impl Seal {
    fn new(secret: &[u8]) -> Self {
        Self { key: hmac::Key::new(hmac::HMAC_SHA256, &[b"roll-mysql-resume:", secret].concat()), seen: Mutex::default() }
    }

    /// (Every field but the last has its length before it.)
    fn message(number: &[u8; 16], ms: i64, node: &str, db: &str, resume: &[u8]) -> Vec<u8> {
        let mut m = Vec::with_capacity(resume.len() + node.len() + db.len() + 40);
        m.extend_from_slice(number);
        m.extend_from_slice(&ms.to_be_bytes());
        for s in [node, db] {
            m.extend_from_slice(&(s.len() as u64).to_be_bytes());
            m.extend_from_slice(s.as_bytes());
        }
        m.extend_from_slice(resume);
        m
    }

    async fn send(&self, resume: &Resume, node: &str, now_ms: i64, io: &mut (impl AsyncWrite + Unpin)) -> std::io::Result<()> {
        let mut bytes = Vec::new();
        resume.send(&mut bytes).await?;
        let number: [u8; 16] = roll_crypto::random_array();
        let mac = hmac::sign(&self.key, &Self::message(&number, now_ms, node, resume.database(), &bytes));
        io.write_all(&[&number[..], &now_ms.to_be_bytes(), mac.as_ref()].concat()).await?;
        io.write_all(&bytes).await?;
        io.flush().await
    }

    /// What [`Seal::send`] wrote for database `db` to this node, `me`.
    async fn receive(&self, me: &str, db: &str, now_ms: i64, io: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Resume> {
        let refused = |why: &str| std::io::Error::new(std::io::ErrorKind::PermissionDenied, why.to_string());
        let (mut number, mut ms, mut mac) = ([0; 16], [0; 8], [0; 32]);
        io.read_exact(&mut number).await?;
        io.read_exact(&mut ms).await?;
        io.read_exact(&mut mac).await?;
        let len = io.read_u32_le().await?;
        if len as usize > MAX_RESUME {
            return Err(refused("it is too large"));
        }
        let mut bytes = len.to_le_bytes().to_vec();
        io.take(len.into()).read_to_end(&mut bytes).await?;
        let ms = i64::from_be_bytes(ms);
        hmac::verify(&self.key, &Self::message(&number, ms, me, db, &bytes), &mac).map_err(|_| refused("it isn't this cluster's, or not for this node and database"))?;
        if now_ms.abs_diff(ms) > FRESH_MS as u64 {
            return Err(refused("it is old"));
        }
        {
            let mut seen = self.seen.lock();
            // An old one is refused by its time.
            seen.retain(|_, at| now_ms.abs_diff(*at) <= FRESH_MS as u64);
            if seen.insert(number, ms).is_some() {
                return Err(refused("it was used already"));
            }
        }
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
pub fn keep_alive(socket: &tokio::net::TcpStream) {
    let every = socket2::TcpKeepalive::new().with_time(Duration::from_secs(60)).with_interval(Duration::from_secs(15)).with_retries(4);
    if let Err(e) = socket2::SockRef::from(socket).set_tcp_keepalive(&every) {
        tracing::debug!(error = %e, "mysql: a connection has no keepalive");
    }
}

/// Every connection that reaches this node, from clients and from other nodes.
pub struct Front {
    node: Arc<Node<Stored>>,
    cluster: Option<Member>,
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
        Ok(Arc::new(Self { node, cluster }))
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
                    let resume = m.seal.receive(&m.cluster.config().advertise_url, &hop.tenant, code_sql::now_ms(), &mut io).await?;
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
        let mut ownerless: Option<Instant> = None;
        while let End::Elsewhere { node, io: client, resume: rest } = self.node.serve(io, resume).await {
            let Some(m) = self.cluster.as_ref().filter(|_| hops < MAX_HOPS) else {
                tracing::debug!(db = rest.database(), hops, "mysql: a connection closes: its database moved too often");
                return;
            };
            match Box::pin(m.hand_over(&rest, &node, hops + 1)).await {
                Ok(owner) => {
                    drop(rest);
                    return Box::pin(between(client, owner)).await;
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
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    (io, resume) = (client, *rest);
                }
            }
        }
    }

    /// Before the process ends.
    pub async fn shutdown(&self) {
        self.node.shutdown().await
    }
}

/// Carry a connection for as long as the owner has it. Its end is the client's: when the owner closes,
/// or its node dies, an idle client has to see that at once, not when it next sends something. (When
/// the client is gone the owner hears so, and ends what runs for it.)
async fn between(client: impl AsyncRead + AsyncWrite, owner: impl AsyncRead + AsyncWrite) {
    let (mut from_client, mut to_client) = tokio::io::split(client);
    let (mut from_owner, mut to_owner) = tokio::io::split(owner);
    let asks = async {
        let _ = tokio::io::copy(&mut from_client, &mut to_owner).await;
        let _ = to_owner.shutdown().await;
        std::future::pending::<()>().await
    };
    tokio::select! {
        r = tokio::io::copy(&mut from_owner, &mut to_client) => {
            if let Err(e) = r {
                tracing::debug!(error = %e, "mysql: a connection to another node ended");
            }
            let _ = to_client.shutdown().await;
        }
        () = asks => {}
    }
}

impl Member {
    /// Give a connection to `node`, whose answer it is then to serve it. An error: it didn't take it.
    async fn hand_over(&self, resume: &Resume, node: &str, hops: u8) -> std::io::Result<impl AsyncRead + AsyncWrite + Unpin + use<>> {
        let hop = Hop { product: PRODUCT.into(), tenant: resume.database().into(), client: resume.peer(), sni: None, hops };
        let offered = async {
            let mut owner = splice::connect(node, &self.signer, &hop).await?;
            self.seal.send(resume, node, code_sql::now_ms(), &mut owner).await?;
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
        let carried = tokio::spawn(between(a, b));
        drop(owner);
        let heard = tokio::time::timeout(Duration::from_secs(5), client.read(&mut [0; 9])).await;
        assert_eq!(heard.expect("an idle client isn't told").unwrap(), 0);
        // Also if the client never closes its side.
        tokio::time::timeout(Duration::from_secs(5), carried).await.expect("this node keeps the connection").unwrap();

        let ((client, a), (b, mut owner)) = (tokio::io::duplex(64), tokio::io::duplex(64));
        let carried = tokio::spawn(between(a, b));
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
        let (from, to) = (Seal::new(b"the cluster's secret"), Seal::new(b"the cluster's secret"));
        let mut sent = Vec::new();
        from.send(&resume, "http://b", 1_000_000, &mut sent).await.unwrap();
        let take = async |to: &Seal, me: &str, db: &str, now: i64, bytes: &[u8]| to.receive(me, db, now, &mut &bytes[..]).await.map_err(|e| e.kind());
        let no = std::io::ErrorKind::PermissionDenied;
        assert_eq!(take(&to, "http://c", "my-1", 1_000_000, &sent).await.unwrap_err(), no, "another node");
        assert_eq!(take(&to, "http://b", "my-2", 1_000_000, &sent).await.unwrap_err(), no, "another database");
        assert_eq!(take(&to, "http://b", "my-1", 1_000_000 + FRESH_MS + 1, &sent).await.unwrap_err(), no, "too old");
        assert_eq!(take(&Seal::new(b"another secret"), "http://b", "my-1", 1_000_000, &sent).await.unwrap_err(), no);
        let mut other = sent.clone();
        *other.last_mut().unwrap() ^= 1;
        assert_eq!(take(&to, "http://b", "my-1", 1_000_000, &other).await.unwrap_err(), no, "changed on the way");
        assert_eq!(take(&to, "http://b", "my-1", 1_000_500, &sent).await.unwrap(), resume);
        assert_eq!(take(&to, "http://b", "my-1", 1_000_600, &sent).await.unwrap_err(), no, "a second time");
    }
}
