//! rolld's listeners. One given port 0 gets its port from the OS as rolld starts ([`reserve`],
//! before anything reads the flags), every product takes its socket through [`bind`], and once all
//! of them accept, rolld writes where each one is to `--addr-file` ([`announce`]). Tests start
//! rolld on port 0 and read the file: a port picked by the caller and let go before rolld binds
//! it can be taken by another process in between.
//!
//! Under `rolld supervise` (`crate::supervise`) the shared listeners are the supervisor's, open
//! for good, and each child gets them as file descriptors (`ROLL_LISTEN_FDS`, `<address>=<fd>,…`):
//! two children of one node share each socket's accept queue while one takes over from the other,
//! so no connection is refused or reset. Every other listener of a child is given port 0, so the
//! two never collide; nothing outside the process reaches those (the instance only admits the
//! shared ports and the child's own `--cluster-listen`).
//!
//! `rolld --eval` ([`loopback_only`]) binds nothing off loopback: every socket comes through
//! [`reserve`] or [`bind`], which refuse any other address then.

use crate::Args;
use std::net::SocketAddr;
use std::os::fd::{FromRawFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use tokio::net::{TcpListener, TcpSocket};

/// The API's listener, until `drain` stops it: then it lets go of the socket and takes nothing
/// more, and what it took is counted on `drain` until it ends. The load balancer's health checks
/// (`/healthz`) come in on it with a PROXY protocol header in front, everyone else's requests
/// without one.
pub struct Api {
    socket: Option<(TcpListener, roll_edge::drain::Listening)>,
    drain: roll_edge::Drain,
}

impl Api {
    pub fn new(listener: TcpListener, drain: roll_edge::Drain) -> Self {
        Self { socket: Some((listener, drain.listening())), drain }
    }
}

impl axum::serve::Listener for Api {
    type Io = roll_edge::proxy_protocol::SkipHeader<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        if let Some((listener, _)) = &mut self.socket {
            tokio::select! {
                biased;
                _ = self.drain.refusing() => {}
                (tcp, peer) = axum::serve::Listener::accept(listener) => {
                    // No Nagle: a WebSocket's small frames (a gateway's `open`, roll code's events)
                    // would otherwise wait for the peer's delayed ACK.
                    let _ = tcp.set_nodelay(true);
                    return (roll_edge::proxy_protocol::SkipHeader::new(tcp).counted(self.drain.opened()), peer);
                }
            }
        }
        self.socket = None;
        std::future::pending().await
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        match &self.socket {
            Some((listener, _)) => listener.local_addr(),
            None => Err(std::io::ErrorKind::NotConnected.into()),
        }
    }
}

/// Sockets [`reserve`] bound for port-0 listeners and no product took yet, `--cluster-listen`'s
/// listener (listening from the start), the address of every listener [`bind`] opened, and the
/// supervisor's sockets not taken yet.
static STATE: Mutex<State> = Mutex::new(State { reserved: Vec::new(), early: Vec::new(), listening: Vec::new(), inherited: Vec::new() });

struct State {
    reserved: Vec<TcpSocket>,
    early: Vec<TcpListener>,
    listening: Vec<SocketAddr>,
    inherited: Vec<(SocketAddr, RawFd)>,
}

/// The addresses the supervisor handed this process (`ROLL_LISTEN_FDS`); empty when it runs alone.
static SHARED: OnceLock<Vec<SocketAddr>> = OnceLock::new();

/// `rolld --eval`: no listener off loopback ([`loopback_only`]).
static LOOPBACK_ONLY: AtomicBool = AtomicBool::new(false);

/// From here on, [`reserve`] and [`bind`] refuse an address that isn't loopback (`rolld --eval`).
pub fn loopback_only() {
    LOOPBACK_ONLY.store(true, Ordering::Relaxed);
}

fn check_loopback(name: &str, addr: SocketAddr) -> std::io::Result<()> {
    if LOOPBACK_ONLY.load(Ordering::Relaxed) && !addr.ip().is_loopback() {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("{name} {addr}: rolld --eval listens on loopback only (127.0.0.1 or [::1])")));
    }
    Ok(())
}

/// Whether this process runs under `rolld supervise` (it was handed shared listeners).
pub fn supervised() -> bool {
    SHARED.get().is_some_and(|s| !s.is_empty())
}

/// Whether the supervisor started this process held (`ROLL_SWAP_HOLD=1`): beside the one
/// serving, taking no connection on the shared listeners until SIGHUP.
pub fn held() -> bool {
    supervised() && std::env::var("ROLL_SWAP_HOLD").is_ok_and(|v| v == "1")
}

/// Read `ROLL_LISTEN_FDS` once: `<address>=<fd>,…`. Each descriptor is marked close-on-exec here,
/// so nothing this process starts inherits it.
fn take_inherited() -> anyhow::Result<()> {
    if SHARED.get().is_some() {
        return Ok(());
    }
    let mut shared = Vec::new();
    let mut state = STATE.lock().unwrap();
    if let Some(v) = std::env::var("ROLL_LISTEN_FDS").ok().filter(|v| !v.trim().is_empty()) {
        for item in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (addr, fd) = item.rsplit_once('=').ok_or_else(|| anyhow::anyhow!("ROLL_LISTEN_FDS: {item:?} isn't <address>=<fd>"))?;
            let addr: SocketAddr = addr.parse().map_err(|e| anyhow::anyhow!("ROLL_LISTEN_FDS: {addr:?}: {e}"))?;
            let fd: RawFd = fd.parse().map_err(|e| anyhow::anyhow!("ROLL_LISTEN_FDS: {fd:?}: {e}"))?;
            // SAFETY: fcntl on a descriptor number only reads and sets its flags.
            if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
                anyhow::bail!("ROLL_LISTEN_FDS: {addr} (fd {fd}): {}", std::io::Error::last_os_error());
            }
            shared.push(addr);
            state.inherited.push((addr, fd));
        }
    }
    let _ = SHARED.set(shared);
    Ok(())
}

/// Every listener rolld may open, by its flag's name (the names `--addr-file` reports).
fn named(a: &mut Args) -> Vec<(&'static str, &mut SocketAddr)> {
    let Args { api, proxy, redis, redis_http, sqlite, mysql, kafka, s3, storage_api, previews_smtp, previews_egress, queues: q, nosql: n, search, apps, edge: e, code, .. } = a;
    let mut l = vec![("api", api), ("proxy", proxy), ("redis", redis), ("redis-http", redis_http), ("sqlite", sqlite), ("mysql", mysql), ("kafka", kafka), ("s3", s3), ("storage-api", storage_api)];
    l.extend([
        ("queues-amqp", &mut q.amqp),
        ("queues-management", &mut q.management),
        ("queues-stomp", &mut q.stomp),
        ("queues-web-stomp", &mut q.web_stomp),
        ("queues-mqtt", &mut q.mqtt),
        ("queues-web-mqtt", &mut q.web_mqtt),
        ("queues-stream", &mut q.stream),
        ("queues-http", &mut q.http),
    ]);
    l.extend([
        ("nosql-cql", &mut n.nosql_cql),
        ("nosql-cql-shard-aware", &mut n.nosql_cql_shard_aware),
        ("nosql-alternator", &mut n.nosql_alternator),
        ("nosql-rest", &mut n.nosql_rest),
    ]);
    let optional = [
        ("nosql-alternator-https", &mut n.nosql_alternator_https),
        ("nosql-cql-tls", &mut n.nosql_cql_tls),
        ("nosql-cql-shard-aware-tls", &mut n.nosql_cql_shard_aware_tls),
        ("nosql-metrics", &mut n.nosql_metrics),
        ("edge-http", &mut e.http_listen),
        ("apps-ssh-listen", &mut apps.ssh_listen),
        ("cluster-listen", &mut code.cluster.listen),
        ("previews-egress", previews_egress),
    ];
    l.extend(optional.into_iter().filter_map(|(name, v)| v.as_mut().map(|v| (name, v))));
    l.extend([("search-http", &mut search.search_http), ("apps-listen", &mut apps.listen), ("previews-smtp", previews_smtp)]);
    l.extend([
        ("edge-https", &mut e.https_listen),
        ("edge-pg", &mut e.pg_listen),
        ("edge-redis", &mut e.redis_listen),
        ("edge-mysql", &mut e.mysql_listen),
        ("edge-kafka", &mut e.kafka_listen),
        ("edge-nosql", &mut e.nosql_listen),
        ("edge-amqps", &mut e.amqps_listen),
        ("edge-mqtts", &mut e.mqtts_listen),
        ("edge-stomps", &mut e.stomps_listen),
        ("edge-mq-stream", &mut e.mq_stream_listen),
    ]);
    l
}

/// The listeners' names and addresses, as the flags are now.
pub fn names(a: &mut Args) -> Vec<(&'static str, SocketAddr)> {
    named(a).into_iter().map(|(name, a)| (name, *a)).collect()
}

/// Bind every listener given port 0 and put the port the OS chose in its flag, before anything
/// reads the flags (connection strings, advertised addresses, public URLs). The socket doesn't
/// listen until its product takes it ([`bind`]), so connections to it are refused until then; a
/// product this node doesn't run never takes its sockets, and [`announce`] lets them go.
///
/// Under the supervisor, every listener it didn't hand over, but `--cluster-listen` (the
/// process's own address for the other nodes), is given port 0 first.
///
/// `--cluster-listen` listens from here on: the node joins the cluster long before its API
/// serves, and another node that forwards to it meanwhile waits in the backlog rather than be
/// refused.
pub fn reserve(args: &mut Args) -> anyhow::Result<()> {
    take_inherited()?;
    let shared = SHARED.get().cloned().unwrap_or_default();
    let mut state = STATE.lock().unwrap();
    for (name, addr) in named(args) {
        if addr.port() == 0 || name == "cluster-listen" {
            check_loopback(name, *addr)?;
        }
        if !shared.is_empty() && name != "cluster-listen" && !shared.contains(addr) {
            addr.set_port(0);
        }
        if name == "cluster-listen" && !shared.contains(addr) {
            let socket = if addr.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
            // As `bind` makes a fixed port's: the last process on it may have left TIME_WAITs.
            if addr.port() != 0 {
                socket.set_reuseaddr(true)?;
            }
            socket.bind(*addr).map_err(|e| anyhow::anyhow!("bind {name} {addr}: {e}"))?;
            let listener = socket.listen(1024).map_err(|e| anyhow::anyhow!("listen {name} {addr}: {e}"))?;
            *addr = listener.local_addr()?;
            state.early.push(listener);
            continue;
        }
        if addr.port() != 0 || shared.contains(addr) {
            continue;
        }
        // No SO_REUSEADDR: nothing else may bind the port while it waits for its product.
        let socket = if addr.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
        socket.bind(*addr).map_err(|e| anyhow::anyhow!("bind {name} {addr}: {e}"))?;
        *addr = socket.local_addr()?;
        state.reserved.push(socket);
    }
    Ok(())
}

/// A listener on `addr`: the supervisor's socket for it, else the one [`reserve`] bound (and, for
/// `--cluster-listen`, listened on) for
/// it, else a new one (as `TcpListener::bind` makes it: SO_REUSEADDR, a backlog of 1024).
pub fn bind(addr: SocketAddr) -> std::io::Result<TcpListener> {
    check_loopback("listener", addr)?;
    let inherited = {
        let mut state = STATE.lock().unwrap();
        let i = state.inherited.iter().position(|(a, _)| *a == addr);
        i.map(|i| state.inherited.swap_remove(i).1)
    };
    if let Some(fd) = inherited {
        // SAFETY: the supervisor handed this process `fd`, a listening TCP socket on `addr`, and
        // it's taken once (removed above).
        let std = unsafe { std::net::TcpListener::from_raw_fd(fd) };
        std.set_nonblocking(true)?;
        let listener = TcpListener::from_std(std)?;
        STATE.lock().unwrap().listening.push(addr);
        return Ok(listener);
    }
    let early = {
        let mut state = STATE.lock().unwrap();
        let i = state.early.iter().position(|l| l.local_addr().ok() == Some(addr));
        i.map(|i| state.early.swap_remove(i))
    };
    if let Some(listener) = early {
        STATE.lock().unwrap().listening.push(addr);
        return Ok(listener);
    }
    let reserved = {
        let mut state = STATE.lock().unwrap();
        let i = state.reserved.iter().position(|s| s.local_addr().ok() == Some(addr));
        i.map(|i| state.reserved.swap_remove(i))
    };
    let socket = match reserved {
        Some(socket) => socket,
        None => {
            let socket = if addr.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
            socket.set_reuseaddr(true)?;
            socket.bind(addr)?;
            socket
        }
    };
    let listener = socket.listen(1024)?;
    STATE.lock().unwrap().listening.push(listener.local_addr()?);
    Ok(listener)
}

/// Write `{"<flag name>": "<address>", …}` to `path` (a temporary file, then a rename, so a reader
/// never sees half of it). Running: every listener accepting now, and the reserved sockets no
/// product took are let go. `sealed`: the API alone accepts (the unseal); the file has every
/// listener's address and `"sealed": true`, and is written again once the node is unsealed.
pub fn announce(path: &Path, names: &[(&'static str, SocketAddr)], sealed: bool) -> anyhow::Result<()> {
    let mut state = STATE.lock().unwrap();
    let mut out = serde_json::Map::new();
    for (name, addr) in names {
        if sealed || state.listening.contains(addr) {
            out.insert(name.to_string(), addr.to_string().into());
        }
    }
    if sealed {
        out.insert("sealed".into(), true.into());
    } else {
        state.reserved.clear();
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, serde_json::to_vec(&out)?).map_err(|e| anyhow::anyhow!("--addr-file {}: {e}", path.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| anyhow::anyhow!("--addr-file {}: {e}", path.display()))?;
    Ok(())
}
