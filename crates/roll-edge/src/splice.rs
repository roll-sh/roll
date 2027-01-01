//! Owner forwarding for TCP. Any node accepts any connection; once it has read the first message
//! that names the tenant (a startup packet, AUTH/HELLO, SASL, CQL STARTUP, the AMQP vhost) and
//! another node owns that tenant, it splices the client's stream to the owner.
//!
//! The hop is an HTTP/1.1 upgrade on the owner's internal port (`ROLL_ADVERTISE_URL`, 7070),
//! on the private network: its headers carry the [`Hop`] (product, tenant, the client's
//! address, its TLS server name) and an HMAC-SHA256 over it and the time, under the cluster
//! secret. The owner checks both, then gives the stream to the handler its product registered
//! in [`Handlers`]; the bytes the first node already read come first on it.

use crate::Io;
use crate::proxy_protocol::SkipHeader;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use bytes::Bytes;
use futures::future::BoxFuture;
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use roll_crypto::ring::hmac;
use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, BorrowedFd, RawFd};
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tracing::debug;

/// The route on the internal API.
pub const PATH: &str = "/internal/edge/splice";
const PROTOCOL: &str = "roll-splice";
const HOP_HEADER: &str = "x-roll-hop";
const TIME_HEADER: &str = "x-roll-hop-time";
const SIGNATURE_HEADER: &str = "x-roll-hop-signature";
/// Of the request: whoever passes the connection on waits for what the owner says before it answers. Of the answer: the owner does say it.
/// (Between two versions one of them isn't there.)
const SAYS_HEADER: &str = "x-roll-hop-says";
/// How far the two nodes' clocks (and the hop's age) may differ.
const MAX_SKEW_S: u64 = 60;
/// How long the owner may take to answer a connection attempt. The nodes are in one region, where that is
/// milliseconds, and a machine that is gone doesn't answer at all.
const CONNECT_WITHIN: Duration = Duration::from_secs(1);
/// And to take the hop, from the connection attempt on.
const OPEN_WITHIN: Duration = Duration::from_secs(5);

/// What the owner learns about a spliced connection.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Hop {
    /// `pg`, `redis`, `kafka`, `cql`, `amqp`, …: picks the owner's handler.
    pub product: String,
    pub tenant: String,
    /// The client (from the PROXY header on the first node).
    pub client: SocketAddr,
    pub sni: Option<String>,
    /// Who the connection signed in as on the first node, where the owner has to know (Kafka: the
    /// key's name, never its secret). A node from before this field says nothing.
    #[serde(default)]
    pub login: Option<String>,
    /// Splices before this one: a node the tenant moved away from while the connection was on
    /// its way passes it on to the new owner, a bounded number of times.
    #[serde(default)]
    pub hops: u8,
}

/// Notice within half a minute that the other end vanished without a word, if nothing is on its way to it. (Not by
/// `TCP_USER_TIMEOUT` when something is: that also ends a connection whose client reads slowly, for whom the owner's
/// answers wait here. Whoever passes a connection on asks the cluster whether the owner's node still is:
/// `roll_cluster::Cluster::attach`.)
fn keep_alive(tcp: &TcpStream) {
    let often = socket2::TcpKeepalive::new().with_time(Duration::from_secs(15)).with_interval(Duration::from_secs(5)).with_retries(3);
    if let Err(e) = socket2::SockRef::from(tcp).set_tcp_keepalive(&often) {
        debug!(error = %e, "splice: a hop has no keepalive");
    }
}

/// The socket under a hop, to ask the kernel something about it while it is open. Bytes go only through its stream.
#[derive(Clone)]
pub struct Under(Arc<Mutex<Option<RawFd>>>);

impl Under {
    /// `None` once it is closed: its number may be another's then. It isn't closed while `ask` runs, so `ask` must neither
    /// wait nor drop the stream: that takes the same lock, and would hang.
    pub fn with<T>(&self, ask: impl FnOnce(BorrowedFd<'_>) -> T) -> Option<T> {
        let open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: it is open for as long as its number is there ([`Open`]), which is locked.
        open.map(|fd| ask(unsafe { BorrowedFd::borrow_raw(fd) }))
    }
}

/// The stream's side of an [`Under`].
struct Open(Under);

impl Open {
    fn new(tcp: &TcpStream) -> Open {
        Open(Under(Arc::new(Mutex::new(Some(tcp.as_raw_fd())))))
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// An upgraded connection with [`keep_alive`]: its socket is taken back out of the HTTP server, of
/// either kind of listener. `None`: it is of neither, and goes unwatched.
fn watched(up: Upgraded) -> (Box<dyn Io>, Option<Under>) {
    use hyper_util::server::conn::auto::upgrade::downcast;
    let up = match downcast::<TokioIo<SkipHeader<TcpStream>>>(up) {
        Ok(parts) => {
            let io = parts.io.into_inner();
            keep_alive(io.get_ref());
            let open = Open::new(io.get_ref());
            let under = open.0.clone();
            return (Box::new(Ahead { first: Bytes::copy_from_slice(&parts.read_buf), _open: open, io }), Some(under));
        }
        Err(up) => up,
    };
    match downcast::<TokioIo<TcpStream>>(up) {
        Ok(parts) => {
            let io = parts.io.into_inner();
            keep_alive(&io);
            let open = Open::new(&io);
            let under = open.0.clone();
            (Box::new(Ahead { first: Bytes::copy_from_slice(&parts.read_buf), _open: open, io }), Some(under))
        }
        Err(up) => {
            debug!("splice: a hop's socket is of an unknown kind and has no keepalive");
            (Box::new(TokioIo::new(up)), None)
        }
    }
}

/// A stream with bytes that were read from it already.
struct Ahead<S> {
    /// (Of their own: the buffer they came in is 16 KB, also when it's empty, and would stay for as long as the stream.)
    first: Bytes,
    /// Before `io`, and it has to stay there: fields go in their order, and nobody may be asking about a socket's number
    /// when it closes.
    _open: Open,
    io: S,
}

impl<S: AsyncRead + Unpin> AsyncRead for Ahead<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.first.is_empty() {
            return Pin::new(&mut self.io).poll_read(cx, out);
        }
        let n = self.first.len().min(out.remaining());
        out.put_slice(&self.first.split_to(n));
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Ahead<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, b)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// Signs and checks hops with the cluster secret (`ROLL_CLUSTER_SECRET`).
#[derive(Clone)]
pub struct Signer {
    key: hmac::Key,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Signer")
    }
}

fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Signer {
    pub fn new(secret: &str) -> anyhow::Result<Self> {
        // The cluster's own rule (`ClusterConfig::validate`): hops are signed with the same secret.
        anyhow::ensure!(secret.len() >= 16, "the cluster secret must be at least 16 bytes");
        Ok(Self { key: hmac::Key::new(hmac::HMAC_SHA256, format!("roll-edge-splice:{secret}").as_bytes()) })
    }

    fn message(time: u64, hop: &str) -> String {
        format!("{time}\n{hop}")
    }

    fn sign(&self, time: u64, hop: &str) -> String {
        hex::encode(hmac::sign(&self.key, Self::message(time, hop).as_bytes()).as_ref())
    }

    /// The hop a request's headers carry, if they're signed by this secret and recent.
    fn verify(&self, headers: &HeaderMap) -> Option<Hop> {
        let get = |n: &str| headers.get(n).and_then(|v| v.to_str().ok());
        let (hop, time, sig) = (get(HOP_HEADER)?, get(TIME_HEADER)?.parse::<u64>().ok()?, hex::decode(get(SIGNATURE_HEADER)?).ok()?);
        hmac::verify(&self.key, Self::message(time, hop).as_bytes(), &sig).ok()?;
        if now_s().abs_diff(time) > MAX_SKEW_S {
            return None;
        }
        serde_json::from_slice(&B64.decode(hop).ok()?).ok()
    }
}

/// Open a hop to `node` (its advertise URL, `http://10.0.1.7:7070`). The stream that comes back
/// is the owner's product handler's.
///
/// An error comes within [`OPEN_WITHIN`], and nothing of the client's was sent by then: whoever has the
/// client may ask who the owner is and try again.
pub async fn connect(node: &str, signer: &Signer, hop: &Hop) -> io::Result<TokioIo<Upgraded>> {
    Ok(connect_with(node, signer, hop, false).await?.0)
}

/// [`connect`], and whether the owner says something before its answer ([`Handlers::register_saying`]).
pub async fn connect_asking(node: &str, signer: &Signer, hop: &Hop) -> io::Result<(TokioIo<Upgraded>, bool)> {
    connect_with(node, signer, hop, true).await
}

async fn connect_with(node: &str, signer: &Signer, hop: &Hop, asks: bool) -> io::Result<(TokioIo<Upgraded>, bool)> {
    let late = |what: &str| io::Error::new(io::ErrorKind::TimedOut, format!("splice to {node}: {what}"));
    tokio::time::timeout(OPEN_WITHIN, open(node, signer, hop, asks, late)).await.unwrap_or_else(|_| Err(late("it didn't take the hop in time")))
}

async fn open(node: &str, signer: &Signer, hop: &Hop, asks: bool, late: impl Fn(&str) -> io::Error) -> io::Result<(TokioIo<Upgraded>, bool)> {
    let other = |e: &dyn std::fmt::Display| io::Error::other(format!("splice to {node}: {e}"));
    let authority = node.strip_prefix("http://").unwrap_or(node).split('/').next().unwrap_or_default().to_string();
    let tcp = tokio::time::timeout(CONNECT_WITHIN, TcpStream::connect(&authority)).await.map_err(|_| late("no answer to the connection attempt"))??;
    let _ = tcp.set_nodelay(true);
    keep_alive(&tcp);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp)).await.map_err(|e| other(&e))?;
    tokio::spawn(async move {
        if let Err(e) = conn.with_upgrades().await {
            debug!(error = %e, "splice: hop connection ended");
        }
    });
    let encoded = B64.encode(serde_json::to_vec(hop).expect("a hop serializes"));
    let time = now_s();
    let mut req = axum::http::Request::get(PATH)
        .header(header::HOST, &authority)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, PROTOCOL)
        .header(TIME_HEADER, time.to_string())
        .header(SIGNATURE_HEADER, signer.sign(time, &encoded))
        .header(HOP_HEADER, encoded)
        .body(http_body_util::Empty::<Bytes>::new())
        .map_err(|e| other(&e))?;
    if asks {
        req.headers_mut().insert(SAYS_HEADER, HeaderValue::from_static("1"));
    }
    let resp = sender.send_request(req).await.map_err(|e| other(&e))?;
    if resp.status() != StatusCode::SWITCHING_PROTOCOLS {
        return Err(other(&format!("refused: {}", resp.status())));
    }
    let says = resp.headers().contains_key(SAYS_HEADER);
    Ok((TokioIo::new(hyper::upgrade::on(resp).await.map_err(|e| other(&e))?), says))
}

/// A product's side of a hop: serve the stream as if the client had connected here.
pub type Handler = Arc<dyn Fn(Box<dyn Io>, Hop) -> BoxFuture<'static, ()> + Send + Sync>;
/// The same for a product whose connections stay for days and hold something meanwhile (locks, a transaction): it gets
/// the socket under the stream too, if that was found, to ask after the other end.
pub type StayingHandler = Arc<dyn Fn(Box<dyn Io>, Hop, Option<Under>) -> BoxFuture<'static, ()> + Send + Sync>;

/// The same for a product that says something before its answer, if whoever passed the connection on waits for that (the last argument).
pub type SayingHandler = Arc<dyn Fn(Box<dyn Io>, Hop, bool) -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Clone)]
enum Kind {
    Usual(Handler),
    Saying(SayingHandler),
    Staying(StayingHandler),
}

/// The handlers products register, by [`Hop::product`]. Registering after the router is built is
/// fine (products start after the API does).
#[derive(Clone, Default)]
pub struct Handlers(Arc<RwLock<HashMap<String, Kind>>>);

impl Handlers {
    pub fn register(&self, product: &str, handler: Handler) {
        self.0.write().unwrap().insert(product.to_string(), Kind::Usual(handler));
    }

    /// `product`'s connections are opened with [`connect_asking`].
    pub fn register_saying(&self, product: &str, handler: SayingHandler) {
        self.0.write().unwrap().insert(product.to_string(), Kind::Saying(handler));
    }

    pub fn register_staying(&self, product: &str, handler: StayingHandler) {
        self.0.write().unwrap().insert(product.to_string(), Kind::Staying(handler));
    }

    fn get(&self, product: &str) -> Option<Kind> {
        self.0.read().unwrap().get(product).cloned()
    }
}

/// [`PATH`] for the internal API: checks a hop and hands its stream to the product's handler.
pub fn router(signer: Signer, handlers: Handlers) -> axum::Router {
    axum::Router::new().route(PATH, axum::routing::get(accept)).with_state(Arc::new((signer, handlers)))
}

async fn accept(State(st): State<Arc<(Signer, Handlers)>>, mut req: Request) -> Response {
    let (signer, handlers) = (&st.0, &st.1);
    let upgrade = req.headers().get(header::UPGRADE).and_then(|v| v.to_str().ok());
    if !upgrade.is_some_and(|u| u.eq_ignore_ascii_case(PROTOCOL)) {
        return (StatusCode::BAD_REQUEST, "expected an upgrade\n").into_response();
    }
    let Some(hop) = signer.verify(req.headers()) else { return (StatusCode::FORBIDDEN, "bad hop signature\n").into_response() };
    let Some(handler) = handlers.get(&hop.product) else { return (StatusCode::NOT_FOUND, "no such product here\n").into_response() };
    let says = matches!(handler, Kind::Saying(_)) && req.headers().contains_key(SAYS_HEADER);
    let on = hyper::upgrade::on(&mut req);
    tokio::spawn(async move {
        match on.await {
            Ok(up) => {
                let (io, under) = watched(up);
                match handler {
                    Kind::Usual(handler) => handler(io, hop).await,
                    Kind::Saying(handler) => handler(io, hop, says).await,
                    Kind::Staying(handler) => handler(io, hop, under).await,
                }
            }
            Err(e) => debug!(error = %e, "splice: upgrade failed"),
        }
    });
    let mut resp = StatusCode::SWITCHING_PROTOCOLS.into_response();
    resp.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    resp.headers_mut().insert(header::UPGRADE, HeaderValue::from_static(PROTOCOL));
    if says {
        resp.headers_mut().insert(SAYS_HEADER, HeaderValue::from_static("1"));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use std::future::IntoFuture;
    use tokio::net::TcpListener;

    struct Skipping(TcpListener);

    impl axum::serve::Listener for Skipping {
        type Io = SkipHeader<TcpStream>;
        type Addr = SocketAddr;
        async fn accept(&mut self) -> (Self::Io, Self::Addr) {
            let (tcp, peer) = self.0.accept().await.unwrap();
            (SkipHeader::new(tcp), peer)
        }
        fn local_addr(&self) -> io::Result<SocketAddr> {
            self.0.local_addr()
        }
    }

    /// The socket under a hop is found again behind rolld's listeners, and nothing sent on it is lost.
    #[tokio::test]
    async fn a_hop_that_stays_is_watched_at_the_owner() {
        let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
        let app = axum::Router::new().route("/", axum::routing::get(move |mut req: Request| async move {
            let on = hyper::upgrade::on(&mut req);
            tokio::spawn(async move {
                let (mut io, under) = watched(on.await.unwrap());
                let port = || under.as_ref()?.with(|fd| socket2::SockRef::from(&fd).peer_addr().unwrap().as_socket().unwrap().port());
                let mut got = [0; 10];
                io.read_exact(&mut got).await.unwrap();
                io.write_all(b"back").await.unwrap();
                let while_open = port();
                drop(io);
                tell.send((got, while_open, port())).unwrap();
            });
            (StatusCode::SWITCHING_PROTOCOLS, [(header::CONNECTION, "upgrade"), (header::UPGRADE, PROTOCOL)])
        }));
        let (a, b) = (TcpListener::bind("127.0.0.1:0").await.unwrap(), TcpListener::bind("127.0.0.1:0").await.unwrap());
        let addrs = [a.local_addr().unwrap(), b.local_addr().unwrap()];
        tokio::spawn(axum::serve(Skipping(a), app.clone()).into_future());
        tokio::spawn(axum::serve(b, app).into_future());
        for addr in addrs {
            let mut c = TcpStream::connect(addr).await.unwrap();
            // The first bytes come with the request.
            c.write_all(b"GET / HTTP/1.1\r\nhost: x\r\nconnection: upgrade\r\nupgrade: roll-splice\r\n\r\nfirst").await.unwrap();
            let mut head = [0; 4096];
            let n = c.read(&mut head).await.unwrap();
            assert!(head[..n].starts_with(b"HTTP/1.1 101"));
            c.write_all(b" then").await.unwrap();
            // And it is this one, for as long as it's open.
            assert_eq!(told.recv().await.unwrap(), (*b"first then", Some(c.local_addr().unwrap().port()), None));
            c.read_exact(&mut head[..4]).await.unwrap();
            assert_eq!(&head[..4], b"back");
        }
    }
}
