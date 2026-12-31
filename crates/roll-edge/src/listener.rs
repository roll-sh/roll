//! The accept loop every public TCP listener shares: the PROXY header (when the NLB sends one),
//! then the TLS handshake, both under a deadline, then the product's handler. Each follows the
//! node's [`Drain`]: it stops accepting when the drain says so, and a product protocol's
//! connections still open when the edge closes are closed ([`crate::drain`] has the order).

use crate::drain::Drain;
use crate::leaving::{Ends, Leaving};
use crate::proxy_protocol;
use roll_sign_in::{Place, SignIns};
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::server::TlsStream;
use tokio_rustls::{LazyConfigAcceptor, TlsAcceptor};
use tracing::{debug, info, warn};

/// How a connection arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accepted {
    /// The client: the PROXY header's source, else the socket's peer.
    pub peer: SocketAddr,
    /// This node's address it reached.
    pub local: SocketAddr,
    /// The TLS server name, lowercase.
    pub sni: Option<String>,
    /// The protocol ALPN settled on.
    pub alpn: Option<Vec<u8>>,
    /// The client presented a certificate the config's verifier accepted (only configs with a
    /// client verifier ask for one).
    pub client_verified: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct ListenOptions {
    /// Every connection starts with a PROXY header (behind the NLB).
    pub proxy_protocol: bool,
    /// For the PROXY header and the TLS handshake together.
    pub handshake_timeout: Duration,
    /// Take no connection until the node serves ([`Drain::set_serving`]) and isn't held
    /// ([`Drain::set_held`]): the socket is shared with the process this one takes over from,
    /// which keeps accepting meanwhile.
    pub until_serving: bool,
    /// The edge itself ends the clients' connections when the node leaves, each between two commands ([`crate::leaving`]). For a
    /// protocol whose clients ask and wait, not for one with several requests at once on a connection, nor for a product that tells its
    /// clients in their protocol (the queues). Only [`serve_tls`]'s, and Postgres' always.
    pub between_commands: bool,
    /// So many connections may be at the point where nobody has signed in yet ([`roll_sign_in`]). With one more, one of the
    /// address that has the most ends.
    pub places: usize,
    /// So long a client has to sign in, its TLS handshake included, where the product says when it has ([`Leaving::place`]). `None`:
    /// its place is only for the handshake.
    pub signs_in: Option<Duration>,
}

impl Default for ListenOptions {
    fn default() -> Self {
        Self { proxy_protocol: false, handshake_timeout: Duration::from_secs(10), until_serving: false, between_commands: false, places: roll_sign_in::PLACES, signs_in: None }
    }
}

/// The client's address: read the PROXY header if one is expected. A `LOCAL` header (the NLB's
/// health check) leaves the socket's peer.
pub async fn client_addr(sock: &mut TcpStream, peer: SocketAddr, proxy_protocol: bool) -> std::io::Result<SocketAddr> {
    if !proxy_protocol {
        return Ok(peer);
    }
    Ok(proxy_protocol::read(sock).await?.source.unwrap_or(peer))
}

/// Finish a TLS handshake on an accepted socket.
pub async fn handshake(sock: TcpStream, peer: SocketAddr, tls: &TlsAcceptor) -> std::io::Result<(TlsStream<TcpStream>, Accepted)> {
    let local = sock.local_addr()?;
    let stream = tls.accept(sock).await?;
    let accepted = accepted(&stream, peer, local);
    Ok((stream, accepted))
}

fn accepted(stream: &TlsStream<TcpStream>, peer: SocketAddr, local: SocketAddr) -> Accepted {
    let conn = stream.get_ref().1;
    Accepted {
        peer,
        local,
        sni: conn.server_name().map(str::to_ascii_lowercase),
        alpn: conn.alpn_protocol().map(<[u8]>::to_vec),
        client_verified: conn.peer_certificates().is_some_and(|c| !c.is_empty()),
    }
}

/// Finish a TLS handshake with the config `pick` chooses for the ClientHello's server name.
pub async fn handshake_by_name<P>(sock: TcpStream, peer: SocketAddr, pick: &P) -> std::io::Result<(TlsStream<TcpStream>, Accepted)>
where
    P: Fn(Option<&str>) -> Arc<ServerConfig>,
{
    let local = sock.local_addr()?;
    let start = LazyConfigAcceptor::new(Default::default(), sock).await?;
    let config = pick(start.client_hello().server_name());
    let stream = start.into_stream(config).await?;
    let accepted = accepted(&stream, peer, local);
    Ok((stream, accepted))
}

/// Accept until the drain stops it: each connection gets its PROXY header read and its TLS
/// handshake done, then `handler` runs on it in its own task, until it ends or the edge closes
/// the connections left ([`Drain::close`]).
pub async fn serve_tls<F, Fut>(listener: TcpListener, tls: Arc<ServerConfig>, opts: ListenOptions, drain: Drain, handler: F) -> std::io::Result<()>
where
    F: Fn(Leaving<TlsStream<TcpStream>>, Accepted) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let acceptor = TlsAcceptor::from(tls);
    let sign_ins = sign_ins(&listener, &opts);
    serve_tcp(listener, opts, drain.clone(), move |sock, peer| {
        let (acceptor, handler, drain) = (acceptor.clone(), handler.clone(), drain.clone());
        // (Here and not before: until its PROXY header is read, everybody has the load balancer's address.)
        let place = place(&sign_ins, &opts, peer);
        let conn = {
            let place = place.clone();
            async move {
                match tokio::time::timeout(opts.handshake_timeout, handshake(sock, peer, &acceptor)).await {
                    Ok(Ok((stream, accepted))) => {
                        if opts.signs_in.is_none() {
                            place.signed_in();
                        }
                        let stream = Leaving::new(stream, &drain, if opts.between_commands { Ends::Quiet } else { Ends::Served }).with_place(place);
                        let conn = handler(stream, accepted);
                        // (Nobody waits for a client that the product tells: it's gone at once.)
                        if if opts.between_commands { drain.until_cut(conn).await } else { drain.until_closing(conn).await }.is_none() {
                            debug!(%peer, "edge: connection closed by the drain");
                        }
                    }
                    Ok(Err(e)) => debug!(%peer, error = %e, "edge: TLS handshake failed"),
                    Err(_) => debug!(%peer, "edge: TLS handshake timed out"),
                }
            }
        };
        async move {
            tokio::select! {
                biased;
                () = conn => {}
                () = place.lost() => debug!(%peer, "edge: a client that hadn't signed in lost its place"),
            }
        }
    })
    .await
}

/// The places of a listener's clients that haven't signed in: each has its own, so that a crowd at one takes nobody's at another.
pub(crate) fn sign_ins(listener: &TcpListener, opts: &ListenOptions) -> Arc<SignIns> {
    SignIns::new(listener.local_addr().map_or_else(|_| "edge".into(), |a| format!("edge, port {}", a.port())), opts.places)
}

pub(crate) fn place(at: &Arc<SignIns>, opts: &ListenOptions, client: SocketAddr) -> Place {
    at.enter(client.ip(), opts.signs_in.unwrap_or(opts.handshake_timeout)).into()
}

/// Accept until the drain stops it ([`Drain::stop_accepting`]; then the socket is closed, so
/// new connections are refused, and this never returns), read each connection's PROXY header
/// (under the handshake deadline) and hand the socket and the client's address to `handler` in
/// its own task. Connections already accepted are the handler's to end.
pub async fn serve_tcp<F, Fut>(listener: TcpListener, opts: ListenOptions, drain: Drain, handler: F) -> std::io::Result<()>
where
    F: Fn(TcpStream, SocketAddr) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    accept(listener, opts, drain, false, handler).await
}

/// [`serve_tcp`]; `http`: the connections are HTTP's, which a stop waits for ([`Drain::opened`]).
pub(crate) async fn accept<F, Fut>(listener: TcpListener, opts: ListenOptions, drain: Drain, http: bool, handler: F) -> std::io::Result<()>
where
    F: Fn(TcpStream, SocketAddr) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let listening = drain.listening();
    let refusing = drain.refusing();
    tokio::pin!(refusing);
    // Under a supervisor, a process that isn't serving yet leaves the shared queue to the one
    // that is.
    let refused = opts.until_serving
        && tokio::select! {
            biased;
            _ = &mut refusing => true,
            _ = drain.accepting() => false,
        };
    // Connections that came since the drain started, and when the last did: whether the delay
    // (`ROLL_EDGE_DRAIN_DELAY`) outlasts the load balancer.
    let (mut late, mut last) = (0u64, None);
    if !refused {
        loop {
            let accepted = tokio::select! {
                biased;
                _ = &mut refusing => break,
                r = listener.accept() => r,
            };
            let (mut sock, peer) = match accepted {
                Ok(x) => x,
                Err(e) => {
                    // Out of descriptors and the like: back off instead of spinning.
                    warn!(error = %e, "edge: accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            if drain.is_draining() {
                late += 1;
                last = Some(std::time::Instant::now());
            }
            let _ = sock.set_nodelay(true);
            let (handler, open) = (handler.clone(), http.then(|| drain.opened()));
            tokio::spawn(async move {
                let _open = open;
                let client = match tokio::time::timeout(opts.handshake_timeout, client_addr(&mut sock, peer, opts.proxy_protocol)).await {
                    Ok(Ok(c)) => c,
                    Ok(Err(e)) => return debug!(%peer, error = %e, "edge: bad PROXY header"),
                    Err(_) => return debug!(%peer, "edge: no PROXY header in time"),
                };
                handler(sock, client).await;
            });
        }
    }
    let addr = listener.local_addr().ok();
    drop(listener);
    drop(listening);
    match last {
        Some(at) => info!(?addr, late, quiet_ms = at.elapsed().as_millis() as u64, "edge: listener closed; connections came while draining"),
        None => debug!(?addr, "edge: listener closed (draining)"),
    }
    // Ending would read as the listener failing: whoever runs it stops on its own schedule.
    std::future::pending().await
}
