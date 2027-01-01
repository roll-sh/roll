//! Postgres wire-protocol proxy.
//!
//! Clients connect here instead of to a database. The proxy reads the startup packet,
//! resolves the target endpoint (`options=endpoint=<id>`), asks the [`Router`] to wake it
//! (starting a scaled-to-zero compute if needed), then relays bytes in both directions.
//! Authentication is end-to-end between client and Postgres; the proxy only watches the
//! handshake long enough to learn the backend's cancel key so `pg_cancel` keeps working. The
//! exception is a decoy role ([`decoy`]): the proxy refuses its login itself, as Postgres would.
//!
//! An endpoint named with `-pooler` (`<id>-pooler`) is its pooled URL, when the router pools
//! ([`Router::pooling`], rolld's `ROLL_PG_POOLER`): the same relay to [`Path::Pooled`], the
//! compute's pooler port, where a pooler of the compute's own (PgBouncer in roll's image) shares
//! its backends between the role's clients a transaction at a time (docs/postgres/pooled-url.md,
//! "Phase 2b"). The proxy only routes: which port pools is the control plane's, and how it pools
//! is the compute's.

pub mod decoy;
pub mod passed;
pub mod protocol;

use bytes::BytesMut;
use passed::Passed;
use protocol::{Startup, error_response, read_message, read_startup, take_endpoint_option, write_all};
use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tracing::{debug, info, warn};

#[derive(Debug)]
pub enum RouteError {
    /// No such endpoint (or it was deleted).
    NotFound(String),
    /// The endpoint exists but could not be started.
    Unavailable(String),
    /// It's another node's by now, or on its way there.
    Moved(String),
    /// The pooled URL of an endpoint whose compute has no pooler (an image without one).
    NoPooler(String),
}

/// Which of a compute's ports a connection goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    /// Postgres itself.
    Direct,
    /// The compute's pooler (`<id>-pooler`).
    Pooled,
}

/// A stream to a client, or to another node.
pub trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

/// Which node an endpoint's connections are served by.
pub enum Located {
    /// This one.
    Here,
    /// Another, which has the connection's start already: a stream to its proxy ([`Proxy::serve_spliced`]).
    Elsewhere(Box<dyn Io>),
    /// Another, or none right now: for a connection [`By::Asking`].
    NotHere,
    /// None right now (it's moving, or its node can't be reached).
    Unavailable(String),
}

/// Who brought a connection here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Client,
    /// Another node, which sent it to its owner. It's served here or nowhere.
    Node,
    /// The same, and that node asks elsewhere if it hears that this isn't the owner ([`passed`]).
    Asking,
}

/// Resolves endpoints to live compute addresses. Implemented by the control plane.
pub trait Router: Send + Sync + 'static {
    /// Where `endpoint` is served. `host`: how the connection names it (`<id>`, `<id>-pooler`).
    /// `start`: its startup packet, for the node it's passed on to.
    fn locate(&self, endpoint: &str, host: &str, peer: Option<SocketAddr>, by: By, start: &[u8]) -> impl Future<Output = Located> + Send {
        let _ = (endpoint, host, peer, by, start);
        async { Located::Here }
    }
    /// Streams to every other node's proxy: a cancel request says nothing of whose query it's
    /// about, and can arrive at a node that doesn't know its key.
    fn others(&self) -> impl Future<Output = Vec<Box<dyn Io>>> + Send {
        async { Vec::new() }
    }
    /// The address of `endpoint`'s compute on `path`, starting it if suspended.
    fn wake(&self, endpoint: &str, path: Path) -> impl Future<Output = Result<SocketAddr, RouteError>> + Send;
    /// Whether `user` is a decoy role at `endpoint` (roll secrets' Postgres decoys). Asked on
    /// every login before [`Router::wake`], so it's one indexed read (it may wait, once per
    /// compute image, while the image's answers are learned). A decoy's login is told to whoever
    /// listens (`peer`: the client), and the proxy refuses it without a compute when it knows the
    /// image's [`decoy::Answers`].
    fn decoy(&self, endpoint: &str, user: &str, peer: Option<SocketAddr>) -> impl Future<Output = Option<decoy::Decoy>> + Send {
        let _ = (endpoint, user, peer);
        async { None }
    }
    /// Why `user` may not log in at `endpoint` at all, if it may not (the project's superuser on
    /// roll's hosted fleet): the proxy answers that, as Postgres refuses a login it doesn't
    /// allow, before anything else is asked or woken.
    fn refuse(&self, endpoint: &str, user: &str) -> Option<String> {
        let _ = (endpoint, user);
        None
    }
    /// A direct connection: these keep the compute awake.
    fn connection_opened(&self, endpoint: &str);
    fn connection_closed(&self, endpoint: &str);
    /// Whether `<id>-pooler` is the pooled URL of `<id>`; while it isn't, it's just an endpoint
    /// that doesn't exist.
    fn pooling(&self) -> bool {
        false
    }
    /// A pooled client's traffic, at most once every [`TOUCH_EVERY`] a connection: it moves the
    /// endpoint's last activity, but a pooled client doesn't keep the compute awake as a
    /// connection does (its pooler's clients are disconnected when it suspends).
    fn touch(&self, endpoint: &str) {
        let _ = endpoint;
    }
}

/// How often a pooled connection with traffic tells [`Router::touch`].
pub const TOUCH_EVERY: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub struct ProxyConfig {
    pub listen: SocketAddr,
    /// Endpoint used when a client doesn't name one (handy for tools that can't set `options`).
    pub default_endpoint: Option<String>,
}

type CancelKey = (i32, Vec<u8>);

/// So many cancel requests of clients of other nodes are passed on to those at once; the next wait their turn.
const PASSED_ON: usize = 16;
/// So long one has to reach them. (They're all connected to first.)
const PASSES_ON: Duration = Duration::from_secs(10);

/// How long an endpoint's compute takes to answer a startup when it's up, until one is measured.
const WARM_DEFAULT: Duration = Duration::from_millis(2);
/// A first answer slower than this came from a compute that was started for it: not a sample.
const WARM_MAX: Duration = Duration::from_millis(250);

/// So long a client has for its session's last words when its compute ended that.
const LAST_WORDS: Duration = Duration::from_secs(5);

/// What the proxy saw of an endpoint's real logins: a decoy's refusal copies them.
#[derive(Default)]
struct Seen {
    /// From asking to wake a running compute to its first answer, smoothed.
    warm: Option<Duration>,
}

pub struct Proxy<R: Router> {
    router: Arc<R>,
    config: ProxyConfig,
    cancel_map: Arc<Mutex<HashMap<CancelKey, SocketAddr>>>,
    /// By endpoint, for endpoints that woke (so only real ones).
    seen: Mutex<HashMap<String, Seen>>,
    /// [`PASSED_ON`].
    passes_on: Semaphore,
}

impl<R: Router> Proxy<R> {
    pub fn new(router: Arc<R>, config: ProxyConfig) -> Self {
        Self { router, config, cancel_map: Arc::default(), seen: Mutex::default(), passes_on: Semaphore::new(PASSED_ON) }
    }

    pub async fn serve(self) -> anyhow::Result<()> {
        Arc::new(self).serve_shared().await
    }

    /// [`Proxy::serve`] for a proxy that also serves connections from elsewhere (the edge).
    pub async fn serve_shared(self: Arc<Self>) -> anyhow::Result<()> {
        let listener = TcpListener::bind(self.config.listen).await?;
        self.serve_listener(listener).await
    }

    /// [`Proxy::serve_shared`] on a listener already bound.
    pub async fn serve_listener(self: Arc<Self>, listener: TcpListener) -> anyhow::Result<()> {
        info!(addr = %listener.local_addr()?, "postgres proxy listening");
        let this = self;
        loop {
            let (socket, peer) = listener.accept().await?;
            let this = this.clone();
            tokio::spawn(async move {
                if let Err(e) = this.handle(socket, peer).await {
                    debug!(%peer, error = %e, "connection ended with error");
                }
            });
        }
    }

    async fn handle(&self, client: TcpStream, peer: SocketAddr) -> anyhow::Result<()> {
        client.set_nodelay(true)?;
        self.serve_connection(client, None, Some(peer)).await
    }

    /// Serve a connection another node's proxy sent here ([`Located::Elsewhere`]); `named` is what
    /// it was told as `host` (empty for a cancel request); `asks`: it waits for what [`passed`] says.
    pub async fn serve_spliced<S: Io>(&self, client: S, named: String, peer: SocketAddr, asks: bool) -> anyhow::Result<()> {
        let by = if asks { By::Asking } else { By::Node };
        self.serve_from(Passed::new(client, asks), Some(named).filter(|n| !n.is_empty()), Some(peer), by, || ()).await
    }

    /// Serve a connection whose transport is already set up (the edge's TLS stream).
    /// `named`: the endpoint the connection's host named (`<id>.pg.<region>.<domain>` in its
    /// TLS server name); a client may name one in `options=endpoint=` instead, but not another.
    /// `peer`: the client's address (after a PROXY header), for a decoy's alert.
    pub async fn serve_connection<S: Io>(&self, client: S, named: Option<String>, peer: Option<SocketAddr>) -> anyhow::Result<()> {
        self.serve_client(client, named, peer, || ()).await
    }

    /// [`Proxy::serve_connection`]; `known` is called once the client has said where it wants to go: until then whoever took the
    /// connection sees to its time.
    pub async fn serve_client<S: Io>(&self, client: S, named: Option<String>, peer: Option<SocketAddr>, known: impl FnOnce() + Send) -> anyhow::Result<()> {
        self.serve_from(Passed::new(client, false), named, peer, By::Client, known).await
    }

    async fn serve_from<S: Io>(&self, mut client: Passed<S>, named: Option<String>, peer: Option<SocketAddr>, by: By, known: impl FnOnce() + Send) -> anyhow::Result<()> {
        // At most one request for each kind of encryption, as libpq asks.
        let mut asked = 0;
        let (version, mut params) = loop {
            match read_startup(&mut client).await? {
                // Plain listener: no TLS here (roll-edge terminates it in front). Inside TLS: already encrypted.
                Startup::Ssl | Startup::GssEnc if asked < 2 => {
                    asked += 1;
                    write_all(&mut client, b"N").await?;
                }
                Startup::Ssl | Startup::GssEnc => anyhow::bail!("a client asks for encryption again and again"),
                Startup::Cancel { pid, key } => return self.forward_cancel(pid, key, by != By::Client).await,
                Startup::Params { version, params } => break (version, params),
            }
        };
        known();

        let mut endpoint = None;
        let mut named = named;
        if let Some(i) = params.iter().position(|(k, _)| k == "options") {
            let (ep, rest) = take_endpoint_option(&params[i].1);
            endpoint = ep;
            if rest.is_empty() {
                params.remove(i);
            } else {
                params[i].1 = rest;
            }
        }
        // `<id>-pooler` in either is the pooled URL of `<id>`, when there is one.
        let mut pooled = false;
        if self.router.pooling() {
            for name in [&mut named, &mut endpoint].into_iter().flatten() {
                let (id, p) = protocol::pooled(name);
                if p {
                    *name = id.to_string();
                    pooled = true;
                }
            }
        }
        if let (Some(named), Some(asked)) = (&named, &endpoint)
            && named != asked
        {
            let msg = format!("the host names endpoint {named} but options name {asked}");
            write_all(&mut client, &error_response("08004", &msg)).await?;
            return Ok(());
        }
        let Some(endpoint) = endpoint.or(named).or_else(|| self.config.default_endpoint.clone()) else {
            let msg = "no endpoint specified: add ?options=endpoint%3D<endpoint_id> to the connection string";
            write_all(&mut client, &error_response("08004", msg)).await?;
            return Ok(());
        };

        // Every `user` the packet names: Postgres signs in as the last, this reads the first.
        if let Some(why) = params.iter().filter(|(k, _)| k == "user").find_map(|(_, v)| self.router.refuse(&endpoint, v)) {
            write_all(&mut client, &error_response("28000", &why)).await?;
            return Ok(());
        }
        let host = if pooled { format!("{endpoint}-pooler") } else { endpoint.clone() };
        let start = protocol::encode_startup(version, &params);
        match self.router.locate(&endpoint, &host, peer, by, &start).await {
            Located::Here => client.here().await?,
            Located::NotHere => {
                client.not_here().await?;
                return Ok(());
            }
            Located::Elsewhere(mut node) => {
                let _ = roll_net::both_ways::both_ways(&mut client, &mut node).await;
                return Ok(());
            }
            Located::Unavailable(why) => {
                write_all(&mut client, &error_response("57P03", &why)).await?;
                return Ok(());
            }
        }
        // Postgres cuts a longer name to 63 bytes, and no decoy's name is that long.
        let user = params.iter().find(|(k, _)| k == "user").map(|(_, v)| v.as_str()).filter(|u| !u.is_empty() && u.len() < 64);
        // A decoy whose image's answers roll doesn't know goes to Postgres, told all the same; so
        // does one on the pooled URL, whose answers are the pooler's, not the image's Postgres'.
        if let Some(user) = user
            && let Some(d) = self.router.decoy(&endpoint, user, peer).await
            && let Some(answers) = d.answers.as_ref().filter(|_| !pooled)
        {
            let warm = self.seen.lock().unwrap().get(&endpoint).and_then(|s| s.warm).unwrap_or(WARM_DEFAULT);
            decoy::refuse(&mut client, version, &params, user, &d, warm, answers).await?;
            return Ok(());
        }
        let path = if pooled { Path::Pooled } else { Path::Direct };
        // A replication connection holds a server of its own for good, and one the role may not
        // open fails the pool's next logins for a while (PgBouncer's server_login_retry).
        if path == Path::Pooled && params.iter().any(|(k, v)| k == "replication" && decoy::parse_bool(v) != Some(false)) {
            let msg = "replication connections aren't pooled: use the endpoint's direct URL (DATABASE_URL)";
            write_all(&mut client, &error_response("0A000", msg)).await?;
            return Ok(());
        }

        let asked = Instant::now();
        let addr = match self.router.wake(&endpoint, path).await {
            Ok(addr) => addr,
            // (It was here a moment ago: the node that has the client asks where it is now.)
            Err(RouteError::Moved(_)) if client.not_here().await? => return Ok(()),
            Err(e) => {
                let (code, m) = match e {
                    RouteError::NotFound(m) => ("3D000", m),
                    RouteError::Unavailable(m) | RouteError::Moved(m) => ("57P03", m),
                    RouteError::NoPooler(m) => ("0A000", m),
                };
                write_all(&mut client, &error_response(code, &m)).await?;
                return Ok(());
            }
        };

        let mut backend = match TcpStream::connect(addr).await {
            Ok(s) => s,
            Err(e) => {
                warn!(%endpoint, %addr, error = %e, "compute unreachable");
                let msg = format!("endpoint {endpoint} is not reachable");
                write_all(&mut client, &error_response("57P03", &msg)).await?;
                return Ok(());
            }
        };
        backend.set_nodelay(true)?;
        client.goes().await?;
        write_all(&mut backend, &start).await?;

        let _guard = (path == Path::Direct).then(|| {
            self.router.connection_opened(&endpoint);
            ConnGuard { router: self.router.as_ref(), endpoint: &endpoint }
        });
        let mut cancel_key = None;
        let login = Login { endpoint: &endpoint, asked, path };
        let result = self.relay(client, backend, addr, &mut cancel_key, login).await;
        if let Some(key) = cancel_key {
            self.cancel_map.lock().unwrap().remove(&key);
        }
        result
    }

    async fn relay<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        client: S,
        backend: TcpStream,
        addr: SocketAddr,
        cancel_key: &mut Option<CancelKey>,
        login: Login<'_>,
    ) -> anyhow::Result<()> {
        let (client_r, mut client_w) = tokio::io::split(client);
        let (backend_r, mut backend_w) = backend.into_split();
        // A pooled client's traffic, either way (a long result streaming back too), moves the
        // endpoint's last activity (`Router::touch`).
        let moved = AtomicBool::new(false);
        let watching = (login.path == Path::Pooled).then_some(&moved);
        let mut client_r = Watched { inner: client_r, moved: watching };
        let mut backend_r = Watched { inner: backend_r, moved: watching };

        let client_to_backend = async {
            let _ = copy(&mut client_r, &mut backend_w).await;
            let _ = backend_w.shutdown().await;
        };
        let touching = async {
            if login.path == Path::Direct {
                return std::future::pending().await;
            }
            let mut every = tokio::time::interval(TOUCH_EVERY);
            loop {
                every.tick().await;
                if moved.swap(false, Ordering::Relaxed) {
                    self.router.touch(login.endpoint);
                }
            }
        };

        let backend_to_client = async {
            // Watch the handshake until ReadyForQuery to capture BackendKeyData, then splice.
            let mut buf = BytesMut::with_capacity(1024);
            let mut first = true;
            loop {
                buf.clear();
                let tag = match read_message(&mut backend_r, &mut buf).await {
                    Ok(t) => t,
                    Err(_) => return,
                };
                if std::mem::take(&mut first) {
                    self.saw_answer(&login);
                }
                if tag == b'K' && buf.len() >= 13 {
                    let pid = i32::from_be_bytes(buf[5..9].try_into().unwrap());
                    let key = (pid, buf[9..].to_vec());
                    self.cancel_map.lock().unwrap().insert(key.clone(), addr);
                    *cancel_key = Some(key);
                }
                if client_w.write_all(&buf).await.is_err() {
                    return;
                }
                if tag == b'Z' || tag == b'E' {
                    break;
                }
            }
            let _ = client_w.flush().await;
            let _ = copy(&mut backend_r, &mut client_w).await;
            let _ = client_w.shutdown().await;
        };

        // Whichever side finishes first ends the session.
        let by_compute = tokio::select! {
            _ = client_to_backend => false,
            _ = backend_to_client => true,
            _ = touching => false,
        };
        if by_compute {
            // Its last words, why it ends the session among them, reach a client that is still sending.
            roll_net::ends::in_order(async { client_w.shutdown().await.is_ok() }, client_r, LAST_WORDS).await;
        }
        Ok(())
    }

    /// A compute answered a startup: how long it took, when it was up already.
    fn saw_answer(&self, login: &Login<'_>) {
        let took = login.asked.elapsed();
        if took >= WARM_MAX {
            return;
        }
        let mut seen = self.seen.lock().unwrap();
        match seen.get_mut(login.endpoint) {
            Some(s) => s.warm = Some(s.warm.map_or(took, |w| (w * 7 + took) / 8)),
            None => drop(seen.insert(login.endpoint.to_string(), Seen { warm: Some(took) })),
        }
    }

    async fn forward_cancel(&self, pid: i32, key: Vec<u8>, spliced: bool) -> anyhow::Result<()> {
        // A pooled client's key is its pooler's, mapped to the pooler's address: the pooler sends
        // it on to whichever server runs the client's query. Unknown keys are dropped silently,
        // exactly like Postgres does.
        let target = self.cancel_map.lock().unwrap().get(&(pid, key.clone())).copied();
        if let Some(addr) = target {
            let mut s = TcpStream::connect(addr).await?;
            write_all(&mut s, &protocol::encode_cancel(pid, &key)).await?;
        } else if !spliced {
            let _turn = self.passes_on.acquire().await?;
            let pass_on = async {
                for mut node in self.router.others().await {
                    let _ = write_all(&mut node, &protocol::encode_cancel(pid, &key)).await;
                    let _ = node.shutdown().await;
                }
            };
            tokio::time::timeout(PASSES_ON, pass_on).await?;
        }
        Ok(())
    }
}

/// A login the proxy relays.
struct Login<'a> {
    endpoint: &'a str,
    /// When the proxy asked to wake its compute.
    asked: Instant,
    path: Path,
}

/// A client's reads, noting that bytes moved (`moved`, for a pooled connection).
struct Watched<'a, R> {
    inner: R,
    moved: Option<&'a AtomicBool>,
}

impl<R: AsyncRead + Unpin> AsyncRead for Watched<'_, R> {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = std::pin::Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Some(moved) = self.moved
            && buf.filled().len() > before
        {
            moved.store(true, Ordering::Relaxed);
        }
        polled
    }
}

struct ConnGuard<'a, R: Router> {
    router: &'a R,
    endpoint: &'a str,
}

impl<R: Router> Drop for ConnGuard<'_, R> {
    fn drop(&mut self) {
        self.router.connection_closed(self.endpoint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    /// Records each wake and answers it with an error: the code the client gets says which.
    struct Fake {
        pooling: bool,
        woken: Mutex<Vec<(String, Path)>>,
    }

    /// Counts the cancel requests passed on: now, the most at once, and in all.
    #[derive(Default)]
    struct Passes(Mutex<[usize; 3]>);

    impl Router for Passes {
        async fn others(&self) -> Vec<Box<dyn Io>> {
            {
                let mut n = self.0.lock().unwrap();
                *n = [n[0] + 1, n[1].max(n[0] + 1), n[2] + 1];
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            self.0.lock().unwrap()[0] -= 1;
            Vec::new()
        }
        async fn wake(&self, _: &str, _: Path) -> Result<SocketAddr, RouteError> {
            unreachable!()
        }
        fn connection_opened(&self, _: &str) {}
        fn connection_closed(&self, _: &str) {}
    }

    #[tokio::test]
    async fn a_few_cancel_requests_are_passed_on_at_once() {
        let router = Arc::new(Passes::default());
        let proxy = Arc::new(Proxy::new(router.clone(), ProxyConfig { listen: "127.0.0.1:0".parse().unwrap(), default_endpoint: None }));
        let mut asked = tokio::task::JoinSet::new();
        for pid in 0..50 {
            let proxy = proxy.clone();
            asked.spawn(async move {
                let (mut client, server) = tokio::io::duplex(64);
                write_all(&mut client, &protocol::encode_cancel(pid, &[1, 2, 3, 4])).await.unwrap();
                proxy.serve_connection(server, None, None).await.unwrap();
            });
        }
        asked.join_all().await;
        assert_eq!(*router.0.lock().unwrap(), [0, PASSED_ON, 50]);
    }

    /// A compute that says why it ends the session.
    struct Ends(SocketAddr);

    impl Router for Ends {
        async fn wake(&self, _: &str, _: Path) -> Result<SocketAddr, RouteError> {
            Ok(self.0)
        }
        fn connection_opened(&self, _: &str) {}
        fn connection_closed(&self, _: &str) {}
    }

    #[tokio::test]
    async fn a_client_that_sends_on_hears_why_its_session_ends() {
        let (compute, proxies) = (TcpListener::bind("127.0.0.1:0").await.unwrap(), TcpListener::bind("127.0.0.1:0").await.unwrap());
        let proxy = Proxy::new(Arc::new(Ends(compute.local_addr().unwrap())), ProxyConfig { listen: proxies.local_addr().unwrap(), default_endpoint: Some("ep".into()) });
        let mut client = TcpStream::connect(proxies.local_addr().unwrap()).await.unwrap();
        tokio::spawn(Arc::new(proxy).serve_listener(proxies));
        write_all(&mut client, &protocol::encode_startup(196608, &[("user".into(), "u".into())])).await.unwrap();
        let (mut session, _) = compute.accept().await.unwrap();
        read_startup(&mut session).await.unwrap();
        write_all(&mut session, b"Z\0\0\0\x05I").await.unwrap();
        client.read_exact(&mut [0; 6]).await.unwrap();
        // (More than is on its way at a time, either way.)
        let ((mut from, mut to), last) = (client.into_split(), error_response("57P01", &"why ".repeat(5_000_000)));
        let sends = tokio::spawn(async move { while to.write_all(&[b'Q'; 10_000]).await.is_ok() {} });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let n = last.len();
        tokio::spawn(async move {
            write_all(&mut session, &last).await.unwrap();
            session.shutdown().await.unwrap();
            while session.read(&mut [0; 10_000]).await.is_ok_and(|n| n > 0) {}
        });
        let (mut heard, mut b) = (0, vec![0; 512 << 10]);
        loop {
            match from.read(&mut b).await {
                Ok(0) => break,
                Ok(n) => heard += n,
                Err(e) => panic!("after {heard} of {n} bytes: {e}"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(heard, n);
        sends.abort();
    }

    impl Router for Fake {
        async fn wake(&self, endpoint: &str, path: Path) -> Result<SocketAddr, RouteError> {
            self.woken.lock().unwrap().push((endpoint.to_string(), path));
            Err(match path {
                Path::Pooled => RouteError::NoPooler("no pooler".into()),
                Path::Direct => RouteError::NotFound("no such endpoint".into()),
            })
        }
        fn pooling(&self) -> bool {
            self.pooling
        }
        fn connection_opened(&self, _: &str) {}
        fn connection_closed(&self, _: &str) {}
    }

    /// The SQLSTATE a login with `params` is refused with, and what was woken for it.
    async fn login(pooling: bool, params: &[(&str, &str)]) -> (String, Vec<(String, Path)>) {
        let router = Arc::new(Fake { pooling, woken: Mutex::default() });
        let proxy = Proxy::new(router.clone(), ProxyConfig { listen: "127.0.0.1:0".parse().unwrap(), default_endpoint: None });
        let (mut client, server) = tokio::io::duplex(4096);
        let params: Vec<(String, String)> = params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        write_all(&mut client, &protocol::encode_startup(196608, &params)).await.unwrap();
        proxy.serve_connection(server, None, None).await.unwrap();
        let mut answer = Vec::new();
        client.read_to_end(&mut answer).await.unwrap();
        assert_eq!(answer.first(), Some(&b'E'));
        let woken = router.woken.lock().unwrap().clone();
        (protocol::error_fields(&answer[5..]).0, woken)
    }

    #[tokio::test]
    async fn the_pooler_suffix_chooses_the_computes_pooler() {
        let user = ("user", "app");
        let woke = |e: &str, p| vec![(e.to_string(), p)];
        assert_eq!(login(true, &[user, ("options", "endpoint=ep_a-pooler")]).await, ("0A000".into(), woke("ep_a", Path::Pooled)));
        assert_eq!(login(true, &[user, ("options", "endpoint=ep_a")]).await, ("3D000".into(), woke("ep_a", Path::Direct)));
        // While the pooled URL is off, the suffix is part of a name that doesn't exist.
        assert_eq!(login(false, &[user, ("options", "endpoint=ep_a-pooler")]).await, ("3D000".into(), woke("ep_a-pooler", Path::Direct)));
        // A replication connection isn't pooled, and nothing is woken for it.
        assert_eq!(login(true, &[user, ("replication", "database"), ("options", "endpoint=ep_a-pooler")]).await, ("0A000".into(), vec![]));
        assert_eq!(login(true, &[user, ("replication", "of"), ("options", "endpoint=ep_a-pooler")]).await.1, woke("ep_a", Path::Pooled));
    }
}
