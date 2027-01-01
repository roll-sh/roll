//! Egress rules (docs/apps/README.md, "Egress"): an environment with `egress` `roll` runs on a
//! network of its own with no route out (`--internal`), so its code reaches roll (its links'
//! relays, the project's other services there) and nothing else. Hosts it may still reach go
//! through this proxy: HTTPS tunnels (`CONNECT host:443`) and plain HTTP requests (an absolute
//! URL, port 80) to a listed host, connected from rolld to the host's public addresses only (a
//! listed name that resolves privately is refused like an unlisted one). It listens on a unix
//! socket per host list (`<home>/apps/egress/<digest>/s.sock`), and a relay on the network
//! answers TCP for it as `roll-egress-<digest>:3128`, as links' relays do. What it refused is
//! kept (the latest few hosts) for the environment to show.

use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The proxy's port on its relay.
pub const PORT: u16 = 3128;
/// A relay's alias on its network: `roll-egress-<digest>`.
const ALIAS: &str = "roll-egress-";
/// A relay container's name starts so.
pub const NAME_PREFIX: &str = "roll-apps-egress-";
/// The most bytes of a request's head the proxy reads.
const MAX_HEAD: usize = 16 << 10;
/// Refused hosts kept for each list.
const KEEP_REFUSED: usize = 20;
/// The most connections one network's proxies hold at once, whatever their lists (head being
/// read, tunnel or plain request): past it a caller is closed at once, so an app can't make a
/// node hold unbounded sockets and tasks for it. Well above what an app's pooled clients open.
const MAX_CONNECTIONS: usize = 256;
/// How long a proxy no live template names is kept after it was last asked for: a deploy asks
/// for it before its template goes live.
const UNNAMED_GRACE: Duration = Duration::from_secs(3600);
/// How long the accept loop waits after an accept fails (out of file descriptors): never a spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// A closed network's proxy for a list of hosts, named (SHA-256 of both): one proxy, its
/// refusals and its relay belong to one network, never shared with another environment's.
pub fn digest(network: &str, hosts: &[String]) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    let mut sorted: Vec<&str> = hosts.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    let h = Sha256::digest(format!("{network}\n{}", sorted.join("\n")).as_bytes());
    h.iter().take(12).map(|b| format!("{b:02x}")).collect()
}

/// Where an instance sends what it may reach outside roll (`HTTP_PROXY`, `HTTPS_PROXY`).
pub fn proxy_url(network: &str, hosts: &[String]) -> String {
    format!("http://{ALIAS}{}:{PORT}", digest(network, hosts))
}

/// The digest a proxy URL ([`proxy_url`]) names.
pub fn digest_of_url(url: &str) -> Option<&str> {
    url.strip_prefix("http://")?.strip_prefix(ALIAS)?.strip_suffix(&format!(":{PORT}"))
}

/// What a node's instances use of its environments' egress proxies ([`Proxies::reap`]): every
/// proxy of `networks` (instances of an older deployment still run there, whose list this
/// doesn't know), and the proxies `digests` names (their live templates').
#[derive(Debug, Default)]
pub struct InUse {
    pub networks: HashSet<String>,
    pub digests: HashSet<String>,
}

/// The relay's alias for `digest`.
pub fn alias(digest: &str) -> String {
    format!("{ALIAS}{digest}")
}

/// The relay's container name for `digest` on `network` (`roll-apps-net-…`).
pub fn relay_name(network: &str, digest: &str) -> String {
    format!("{NAME_PREFIX}{}-{digest}", network.strip_prefix(super::PREFIX).unwrap_or(network).trim_start_matches("net-"))
}

/// The ports a listed host is reached on.
const WEB_PORTS: [u16; 2] = [443, 80];

/// The host list of a closed build's proxy: any host (on 443 and 80), connected to its public
/// addresses only. Never an environment's own (`egress.hosts` never takes `*`).
pub const ANY_PUBLIC: &str = "*";

/// Whether `host:port` is one `hosts` lets through: a listed name (`api.stripe.com`) or a
/// subdomain of a `*.` one (`*.sentry.io`: `o1.ingest.sentry.io`, never `sentry.io` itself),
/// on one of `ports`.
pub fn allowed(hosts: &[String], ports: &[u16], host: &str, port: u16) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    ports.contains(&port)
        && hosts.iter().any(|p| p == ANY_PUBLIC || match p.strip_prefix("*.") {
            Some(base) => h.len() > base.len() + 1 && h.ends_with(base) && h.as_bytes()[h.len() - base.len() - 1] == b'.',
            None => h == *p,
        })
}

/// What a closed network's interception did (roll previews' sheet shows it): requests filtered,
/// placeholders swapped, and the latest refusals' reasons (never a value or a placeholder).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Intercepted {
    pub requests: u64,
    pub swapped: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<String>,
}

/// A host the proxy refused: not listed, or listed but resolving only to private addresses.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Refused {
    pub host: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
}

struct Proxy {
    network: String,
    hosts: Vec<String>,
    ports: Vec<u16>,
    refused: Mutex<VecDeque<Refused>>,
    /// The network's interception: a listed host it covers has its TLS terminated and each
    /// request filtered (roll secrets' placeholders swapped), never tunnelled. The network's one
    /// [`roll_intercept::Interceptor`], shared by its proxies: one bound on its connections, one
    /// leaf a host.
    intercept: Mutex<Option<Arc<roll_intercept::Interceptor>>>,
    /// Every network's interception counts ([`Proxies::intercepted`]).
    counts: Arc<Mutex<HashMap<String, Intercepted>>>,
}

impl Proxy {
    fn refuse(&self, host: &str, private: bool) {
        let host: String = host.chars().take(253).map(|c| if c.is_ascii_alphanumeric() || ".-*".contains(c) { c.to_ascii_lowercase() } else { '?' }).collect();
        let mut r = self.refused.lock();
        r.retain(|x| x.host != host);
        r.push_back(Refused { host, private });
        while r.len() > KEEP_REFUSED {
            r.pop_front();
        }
    }
}

/// A proxy listening ([`Proxies::serve`]).
struct Served {
    proxy: Arc<Proxy>,
    /// An environment's (not a build's): gone once nothing names it ([`Proxies::reap`]).
    reaped: bool,
    /// When it was last asked for.
    asked: Mutex<std::time::Instant>,
    accept: tokio::task::AbortHandle,
}

pub struct Proxies {
    dir: PathBuf,
    /// Connect to private addresses too (local development and tests).
    allow_private: bool,
    serving: Mutex<HashMap<String, Served>>,
    /// Each network's one bound on its proxies' connections ([`MAX_CONNECTIONS`]).
    open: Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>,
    /// Each closed network's interception, for its proxies (one made later takes it too).
    intercepts: Mutex<HashMap<String, Arc<roll_intercept::Interceptor>>>,
    /// What each network's interception did, since this process started.
    counts: Arc<Mutex<HashMap<String, Intercepted>>>,
}

impl Proxies {
    /// Sockets under `dir`. A previous process's directories stay: a relay still running
    /// mounts one, and sees the socket made in it again ([`Proxies::serve`] replaces the file).
    pub fn new(dir: PathBuf, allow_private: bool) -> Proxies {
        Proxies { dir, allow_private, serving: Mutex::new(HashMap::new()), open: Mutex::new(HashMap::new()), intercepts: Mutex::new(HashMap::new()), counts: Arc::new(Mutex::new(HashMap::new())) }
    }

    /// What `network`'s interception did (none: nothing yet on this node).
    pub fn intercepted(&self, network: &str) -> Option<Intercepted> {
        self.counts.lock().get(network).cloned()
    }

    /// `network`'s interception from now on (none: its proxies tunnel every listed host).
    /// A new interception (a deploy, a renewed CA) makes its leaves again, but the network's
    /// connections in flight still count against its one bound.
    pub fn set_interception(&self, network: &str, i: Option<Arc<dyn roll_intercept::Interception>>) {
        let i = {
            let mut all = self.intercepts.lock();
            match i {
                Some(i) => {
                    let next = Arc::new(match all.get(network) {
                        Some(was) => was.renewed(i),
                        None => {
                            let dial = if self.allow_private { roll_intercept::any_dial() } else { roll_intercept::public_dial() };
                            roll_intercept::Interceptor::new(i, roll_intercept::system_upstream(), dial)
                        }
                    });
                    all.insert(network.to_string(), next.clone());
                    Some(next)
                }
                None => {
                    all.remove(network);
                    None
                }
            }
        };
        for p in self.serving.lock().values().filter(|p| p.proxy.network == network) {
            *p.proxy.intercept.lock() = i.clone();
        }
    }

    /// The list's socket directory (its relays mount it).
    pub fn socket_dir(&self, digest: &str) -> PathBuf {
        self.dir.join(digest)
    }

    /// A proxy for `hosts` on `network` listening (made once a list): its digest. `reaped`: an
    /// environment's, which goes once no live template names it ([`Proxies::reap`]); a build's
    /// stays with its network.
    pub fn serve(&self, network: &str, hosts: &[String], reaped: bool) -> anyhow::Result<String> {
        let d = digest(network, hosts);
        let mut sorted = hosts.to_vec();
        sorted.sort();
        sorted.dedup();
        if let Some(p) = self.serving.lock().get(&d) {
            // The same name is the same network and list, or nothing.
            anyhow::ensure!(p.proxy.network == network && p.proxy.hosts == sorted, "two egress lists named alike");
            *p.asked.lock() = std::time::Instant::now();
            return Ok(d);
        }
        let dir = self.socket_dir(&d);
        let path = dir.join("s.sock");
        std::fs::create_dir_all(&dir)?;
        let _ = std::fs::remove_file(&path);
        let l = std::os::unix::net::UnixListener::bind(&path)?;
        // The relay's process may not be this user (rootless Docker, user namespaces); the
        // socket reaches only the listed hosts.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
        l.set_nonblocking(true)?;
        let listener = tokio::net::UnixListener::from_std(l)?;
        let intercept = self.intercepts.lock().get(network).cloned();
        let proxy = Arc::new(Proxy { network: network.to_string(), hosts: sorted, ports: WEB_PORTS.to_vec(), refused: Mutex::new(VecDeque::new()), intercept: Mutex::new(intercept), counts: self.counts.clone() });
        let allow_private = self.allow_private;
        let open = self.open.lock().entry(network.to_string()).or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS))).clone();
        let p = proxy.clone();
        let accept = tokio::spawn(async move {
            let proxy = p;
            loop {
                let caller = match listener.accept().await {
                    Ok((c, _)) => c,
                    // Out of file descriptors, say: the backlog stays readable, so a retry at
                    // once would spin.
                    Err(_) => {
                        tokio::time::sleep(ACCEPT_BACKOFF).await;
                        continue;
                    }
                };
                // Past the cap: closed, never queued.
                let Ok(permit) = open.clone().try_acquire_owned() else { continue };
                let proxy = proxy.clone();
                tokio::spawn(async move {
                    // A caller has 30 s to say where it's going; once joined, no time limit, but
                    // it holds its place under the cap until it closes.
                    if let Ok(Some(joined)) = tokio::time::timeout(Duration::from_secs(30), handle(caller, &proxy, allow_private)).await {
                        joined.copy(permit);
                    }
                });
            }
        })
        .abort_handle();
        self.serving.lock().insert(d.clone(), Served { proxy, reaped, asked: Mutex::new(std::time::Instant::now()), accept });
        Ok(d)
    }

    /// Environments' proxies nothing uses any more (a list changed, a service went), unasked for
    /// [`UNNAMED_GRACE`]: their loops end and their sockets go. Their digests, for their relays.
    pub fn reap(&self, used: &InUse) -> Vec<(String, String)> {
        self.reap_after(used, UNNAMED_GRACE)
    }

    fn reap_after(&self, used: &InUse, grace: Duration) -> Vec<(String, String)> {
        let gone: Vec<(String, Served)> = {
            let mut all = self.serving.lock();
            let stale: Vec<String> = all
                .iter()
                .filter(|(d, p)| p.reaped && !used.networks.contains(&p.proxy.network) && !used.digests.contains(*d) && p.asked.lock().elapsed() >= grace)
                .map(|(d, _)| d.clone())
                .collect();
            stale.into_iter().filter_map(|d| all.remove(&d).map(|p| (d, p))).collect()
        };
        self.ended(gone)
    }

    /// Every proxy of `network`, its network gone: their digests, for their relays.
    pub fn drop_network(&self, network: &str) -> Vec<(String, String)> {
        let gone: Vec<(String, Served)> = {
            let mut all = self.serving.lock();
            let theirs: Vec<String> = all.iter().filter(|(_, p)| p.proxy.network == network).map(|(d, _)| d.clone()).collect();
            theirs.into_iter().filter_map(|d| all.remove(&d).map(|p| (d, p))).collect()
        };
        self.intercepts.lock().remove(network);
        self.ended(gone)
    }

    fn ended(&self, gone: Vec<(String, Served)>) -> Vec<(String, String)> {
        let out: Vec<(String, String)> = gone
            .into_iter()
            .map(|(d, p)| {
                p.accept.abort();
                let _ = std::fs::remove_dir_all(self.socket_dir(&d));
                (p.proxy.network.clone(), d)
            })
            .collect();
        // A network with no proxy left keeps no bound or counts (connections in flight hold
        // their permits on the semaphore they took).
        let live: HashSet<String> = self.serving.lock().values().map(|p| p.proxy.network.clone()).collect();
        let intercepting: HashSet<String> = self.intercepts.lock().keys().cloned().collect();
        self.open.lock().retain(|n, _| live.contains(n));
        self.counts.lock().retain(|n, _| live.contains(n) || intercepting.contains(n));
        out
    }

    /// The hosts `network`'s proxy for `hosts` refused lately, oldest first (none: it isn't
    /// running).
    pub fn refused(&self, network: &str, hosts: &[String]) -> Vec<Refused> {
        self.serving.lock().get(&digest(network, hosts)).filter(|p| p.proxy.network == network).map(|p| p.proxy.refused.lock().iter().cloned().collect()).unwrap_or_default()
    }
}

/// A connection through the proxy, once its target answered: the two ends to join. `body`: a
/// plain request's body still to send; the caller's bytes past it never go (one request a
/// connection, so a second one can't name another host).
struct Joined<C> {
    caller: C,
    up: tokio::net::TcpStream,
    body: Option<u64>,
}

impl<C: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static> Joined<C> {
    /// Copied both ways until either end closes (off the head's timeout): a tunnel whole, a
    /// plain request's body then its answer.
    fn copy(self, permit: tokio::sync::OwnedSemaphorePermit) {
        let Joined { mut caller, mut up, body } = self;
        tokio::spawn(async move {
            let _permit = permit;
            match body {
                None => {
                    let _ = roll_net::both_ways::both_ways(&mut caller, &mut up).await;
                }
                Some(n) => {
                    let (cr, mut cw) = tokio::io::split(caller);
                    let (mut ur, mut uw) = up.into_split();
                    let send = async move {
                        let _ = tokio::io::copy(&mut cr.take(n), &mut uw).await;
                        // Keep the write half open: the answer comes after.
                        let _keep = uw;
                        std::future::pending::<()>().await
                    };
                    let answer = async {
                        let _ = tokio::io::copy(&mut ur, &mut cw).await;
                        let _ = cw.shutdown().await;
                    };
                    tokio::select! {
                        _ = send => {}
                        _ = answer => {}
                    }
                }
            }
        });
    }
}

/// One caller: its request's head read and checked, its target connected. A refusal answers
/// 403 and keeps the host.
async fn handle<C: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static>(mut caller: C, proxy: &Proxy, allow_private: bool) -> Option<Joined<C>> {
    let mut head = Vec::with_capacity(1024);
    let end = loop {
        if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if head.len() >= MAX_HEAD {
            let _ = caller.write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nconnection: close\r\n\r\n").await;
            return None;
        }
        let mut buf = [0u8; 4096];
        let n = caller.read(&mut buf).await.ok().filter(|n| *n > 0)?;
        head.extend_from_slice(&buf[..n]);
    };
    let text = std::str::from_utf8(&head[..end]).ok()?;
    let (line, rest) = text.split_once("\r\n")?;
    let mut parts = line.split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    let connect = method.eq_ignore_ascii_case("CONNECT");
    // CONNECT names `host:port`; anything else is an absolute `http://` URL (an `https://` one
    // goes through CONNECT), passed on in origin form.
    let (host, port, origin) = if connect {
        let (h, p) = target.rsplit_once(':')?;
        (h.to_string(), p.parse::<u16>().ok()?, None)
    } else {
        let url = url::Url::parse(target).ok().filter(|u| u.scheme() == "http" && target.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://")));
        let Some(host) = url.as_ref().and_then(|u| Some((u.host_str()?.to_string(), u.port_or_known_default()?))) else {
            let _ = caller.write_all(b"HTTP/1.1 400 Bad Request\r\nconnection: close\r\n\r\n").await;
            return None;
        };
        let after = &target[7..];
        let path = &after[after.find(['/', '?']).unwrap_or(after.len())..];
        (host.0, host.1, Some(if path.starts_with('/') { path.to_string() } else { format!("/{path}") }))
    };
    let answer = |status: &str, why: &str| {
        let body = format!("roll apps: {why}\n");
        format!("HTTP/1.1 {status}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
    };
    // A listed host the network's keys are bound to: its TLS terminated with the interception
    // CA's leaf and each request filtered (placeholders swapped), re-dialled with real
    // verification (`roll_intercept::Interceptor`, which bounds the network's connections).
    // Listed first: the list decides what's reached.
    let intercept = proxy.intercept.lock().clone().filter(|i| connect && allowed(&proxy.hosts, &proxy.ports, &host, port) && i.covers(&host));
    if let Some(i) = intercept {
        if caller.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.is_err() {
            return None;
        }
        // Whatever followed the CONNECT's head (a ClientHello sent at once) is the TLS's start.
        let early = head[end..].to_vec();
        let (counts, network) = (proxy.counts.clone(), proxy.network.clone());
        tokio::spawn(async move {
            let (r, w) = tokio::io::split(caller);
            let client = tokio::io::join(std::io::Cursor::new(early).chain(r), w);
            let served = i.handle(client, &host, port).await;
            let mut all = counts.lock();
            let c = all.entry(network).or_default();
            match served {
                Ok(s) => {
                    c.requests += s.requests as u64;
                    c.swapped += s.swapped as u64;
                    c.refused.extend(s.blocked);
                }
                Err(e) => c.refused.push(format!("{host}: {e}")),
            }
            let over = c.refused.len().saturating_sub(KEEP_REFUSED);
            c.refused.drain(..over);
        });
        return None;
    }
    let up = match connect_to(&proxy.hosts, &proxy.ports, &host, port, allow_private).await {
        Ok(up) => up,
        Err(Refusal::Policy(why, private)) => {
            proxy.refuse(&host, private);
            let _ = caller.write_all(answer("403 Forbidden", why).as_bytes()).await;
            return None;
        }
        Err(Refusal::Unreachable(why)) => {
            let _ = caller.write_all(answer("502 Bad Gateway", why).as_bytes()).await;
            return None;
        }
    };
    let mut up = up;
    let mut body = None;
    if let Some(path) = origin {
        // One request, as its host takes it: origin form, its `Host` the URL's (never the one
        // it sent), roll's hop headers out, and closed after.
        let mut out = format!("{method} {path} {version}\r\n");
        let mut length = 0u64;
        for line in rest.split("\r\n").filter(|l| !l.is_empty()) {
            let Some((k, v)) = line.split_once(':') else { continue };
            match k.trim().to_ascii_lowercase().as_str() {
                "host" | "connection" | "proxy-connection" | "proxy-authorization" | "keep-alive" | "upgrade" | "te" => continue,
                "transfer-encoding" => {
                    let _ = caller.write_all(answer("411 Length Required", "send the body with a Content-Length (or over HTTPS)").as_bytes()).await;
                    return None;
                }
                "content-length" => match v.trim().parse::<u64>() {
                    Ok(n) => length = n,
                    Err(_) => {
                        let _ = caller.write_all(b"HTTP/1.1 400 Bad Request\r\nconnection: close\r\n\r\n").await;
                        return None;
                    }
                },
                _ => {}
            }
            out.push_str(line);
            out.push_str("\r\n");
        }
        let authority = if port == 80 { host.clone() } else { format!("{host}:{port}") };
        out.push_str(&format!("host: {authority}\r\nconnection: close\r\n\r\n"));
        if up.write_all(out.as_bytes()).await.is_err() {
            return None;
        }
        // What followed the head, to the body's length.
        let early = &head[end..];
        let early = &early[..early.len().min(length as usize)];
        if !early.is_empty() && up.write_all(early).await.is_err() {
            return None;
        }
        body = Some(length - early.len() as u64);
    } else {
        if caller.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.is_err() {
            return None;
        }
        // Whatever followed the head (a TLS hello sent early).
        if end < head.len() && up.write_all(&head[end..]).await.is_err() {
            return None;
        }
    }
    Some(Joined { caller, up, body })
}

/// Why a caller wasn't connected: the rules (kept, a 403; `true`: for resolving only to
/// private addresses) or the host (a 502).
enum Refusal {
    Policy(&'static str, bool),
    Unreachable(&'static str),
}

/// Whether `ip` is one of this machine's own addresses (a socket binds to it): its public
/// address reaches the host's own listeners from here, past whatever firewall faces outward.
fn own_address(ip: std::net::IpAddr) -> bool {
    std::net::UdpSocket::bind(SocketAddr::new(ip, 0)).is_ok()
}

/// `host:port`, if the list lets it through, connected at one of its public addresses (any,
/// with `allow_private`): a listed name that resolves privately is refused like an unlisted one.
async fn connect_to(hosts: &[String], ports: &[u16], host: &str, port: u16, allow_private: bool) -> Result<tokio::net::TcpStream, Refusal> {
    if !allowed(hosts, ports, host, port) {
        return Err(Refusal::Policy("this host isn't in the environment's egress hosts", false));
    }
    let addrs: Vec<SocketAddr> = match tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((host, port))).await {
        Ok(Ok(a)) => a.collect(),
        _ => return Err(Refusal::Unreachable("this host doesn't resolve")),
    };
    // The address checked is the one dialled (never the name again), so a name that resolves
    // elsewhere the second time (DNS rebinding) can't steer the connection.
    let public: Vec<SocketAddr> = addrs.into_iter().filter(|a| allow_private || !(crate::model::private_ip(a.ip()) || own_address(a.ip()))).collect();
    if public.is_empty() {
        return Err(Refusal::Policy("this host resolves to a private address or this machine's own", true));
    }
    for a in public {
        if let Ok(Ok(s)) = tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect(a)).await {
            return Ok(s);
        }
    }
    Err(Refusal::Unreachable("this host didn't answer"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// What the proxy answers a caller's `req` with, and what it kept as refused: `hosts` on
    /// `port` (a test server's, standing in for 443 and 80).
    async fn through(hosts: &[&str], port: u16, allow_private: bool, req: String) -> (String, Vec<Refused>) {
        let proxy = Proxy { network: "n".into(), hosts: hosts.iter().map(|h| h.to_string()).collect(), ports: vec![port], refused: Mutex::new(VecDeque::new()), intercept: Mutex::new(None), counts: Default::default() };
        let (mut a, b) = tokio::io::duplex(1 << 16);
        a.write_all(req.as_bytes()).await.unwrap();
        if let Some(j) = handle(b, &proxy, allow_private).await {
            j.copy(Arc::new(tokio::sync::Semaphore::new(1)).try_acquire_owned().unwrap());
        }
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), a.read_to_end(&mut out)).await;
        (String::from_utf8_lossy(&out).to_string(), proxy.refused.lock().iter().cloned().collect())
    }

    #[tokio::test]
    async fn tunnels_and_requests_reach_listed_hosts_and_nothing_else() {
        // An origin that answers with the request line it got, then closes.
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = server.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let got = String::from_utf8_lossy(&buf[..n]).to_string();
                    let host = got.lines().find_map(|l| l.strip_prefix("host: ")).unwrap_or("").to_string();
                    let first = format!("{}|{host}|{}", got.lines().next().unwrap_or(""), got.matches("GET ").count());
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{first}", first.len()).as_bytes()).await;
                });
            }
        });
        let connect = |h: &str, p: u16| format!("CONNECT {h}:{p} HTTP/1.1\r\nhost: {h}:{p}\r\n\r\n");
        // A listed host: a tunnel, then whatever the caller says goes through it.
        let (out, refused) = through(&["localhost"], port, true, connect("localhost", port) + "GET /in HTTP/1.1\r\n\r\n").await;
        assert!(out.starts_with("HTTP/1.1 200 Connection Established\r\n\r\nHTTP/1.1 200 OK"), "{out}");
        assert!(out.contains("GET /in HTTP/1.1|") && refused.is_empty(), "{out}");
        // A plain request goes out in origin form, named for the host it was checked for (not
        // the Host it sent), alone: a second request on the connection never goes.
        let (out, _) = through(&["localhost"], port, true, format!("GET http://localhost:{port}/a?b=1 HTTP/1.1\r\nhost: attacker.example\r\n\r\nGET http://localhost:{port}/b HTTP/1.1\r\nhost: localhost\r\n\r\n")).await;
        assert!(out.ends_with(&format!("GET /a?b=1 HTTP/1.1|localhost:{port}|1")), "{out}");
        let (out, _) = through(&["localhost"], port, true, format!("POST http://localhost:{port}/up HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n")).await;
        assert!(out.starts_with("HTTP/1.1 411"), "{out}");
        // Unlisted, or listed on another port: refused, and kept.
        let (out, refused) = through(&["api.example.com"], port, true, connect("other.example.com", port)).await;
        assert!(out.starts_with("HTTP/1.1 403"), "{out}");
        assert_eq!(refused, [Refused { host: "other.example.com".into(), private: false }]);
        let (out, _) = through(&["localhost"], port, true, connect("localhost", 22)).await;
        assert!(out.starts_with("HTTP/1.1 403"), "{out}");
        // A listed name that resolves to a private address: refused, unless private is allowed.
        let (out, refused) = through(&["localhost"], port, false, connect("localhost", port)).await;
        assert!(out.starts_with("HTTP/1.1 403") && out.contains("private address"), "{out}");
        assert_eq!(refused, [Refused { host: "localhost".into(), private: true }]);
        // Any public host (a closed build's list) is still never a private or metadata address,
        // by name or as an address.
        for h in ["localhost", "169.254.169.254", "10.0.0.1"] {
            let (out, _) = through(&[ANY_PUBLIC], port, false, connect(h, port)).await;
            assert!(out.starts_with("HTTP/1.1 403"), "{h}: {out}");
        }
        // Nor this machine's own address facing out (its public one reaches its own listeners).
        let probe = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        if probe.connect("192.0.2.1:9").is_ok() {
            let mine = probe.local_addr().unwrap().ip();
            assert!(own_address(mine), "{mine}");
            let (out, _) = through(&[ANY_PUBLIC], port, false, connect(&mine.to_string(), port)).await;
            assert!(out.starts_with("HTTP/1.1 403"), "{mine}: {out}");
        }
        assert!(!own_address("192.0.2.1".parse().unwrap()));
        // An https:// URL without CONNECT isn't a request a proxy forwards.
        let (out, _) = through(&["localhost"], port, true, "GET https://localhost/ HTTP/1.1\r\n\r\n".into()).await;
        assert!(out.starts_with("HTTP/1.1 400"), "{out}");
        // Listed hosts and their subdomains, on web ports only.
        let hosts = vec!["api.stripe.com".to_string(), "*.sentry.io".to_string()];
        let listed = |h: &str, p: u16| allowed(&hosts, &WEB_PORTS, h, p);
        assert!(listed("api.stripe.com", 443));
        assert!(listed("API.Stripe.com.", 80));
        assert!(!listed("api.stripe.com", 22));
        assert!(!listed("stripe.com", 443));
        assert!(!listed("evilapi.stripe.com", 443));
        assert!(listed("o1.ingest.sentry.io", 443));
        assert!(!listed("sentry.io", 443));
        assert!(!listed("notsentry.io", 443));
        assert_eq!(digest("net", &hosts), digest("net", &["*.sentry.io".to_string(), "api.stripe.com".to_string()]));
        assert_ne!(digest("net", &hosts), digest("another", &hosts), "one network's proxy is its own");
        assert_eq!(proxy_url("net", &hosts), format!("http://roll-egress-{}:3128", digest("net", &hosts)));
        // A closed build's list: any host, still only on web ports.
        let any = vec![ANY_PUBLIC.to_string()];
        assert!(allowed(&any, &WEB_PORTS, "registry.npmjs.org", 443) && !allowed(&any, &WEB_PORTS, "registry.npmjs.org", 22));
    }

    /// One network's lists share one bound, and an environment's list nothing names any more
    /// goes (its socket too); a build's stays.
    #[tokio::test]
    async fn a_networks_lists_share_a_bound_and_unused_ones_go() {
        let dir = tempfile::tempdir().unwrap();
        let p = Proxies::new(dir.path().to_path_buf(), true);
        let old = p.serve("n", &["a.example".into()], true).unwrap();
        let new = p.serve("n", &["b.example".into()], true).unwrap();
        let build = p.serve("b", &[ANY_PUBLIC.into()], false).unwrap();
        assert_eq!(p.open.lock().len(), 2, "one bound a network");
        let used = InUse { digests: [new.clone()].into(), ..Default::default() };
        assert_eq!(p.reap_after(&used, Duration::ZERO), [("n".to_string(), old.clone())]);
        assert!(!p.socket_dir(&old).exists() && p.socket_dir(&new).join("s.sock").exists() && p.socket_dir(&build).join("s.sock").exists());
        assert_eq!(p.reap_after(&InUse::default(), Duration::ZERO), [("n".to_string(), new)]);
        assert_eq!(p.open.lock().keys().collect::<Vec<_>>(), ["b"], "the build's stays");
    }

    /// A listed host the network's keys are bound to is intercepted (its CONNECT answered 200
    /// and handed to the interception, which is asked if it stands), never tunnelled.
    #[tokio::test]
    async fn a_covered_listed_host_is_intercepted() {
        struct Counting(std::sync::atomic::AtomicUsize);
        impl roll_intercept::Interception for Counting {
            fn live(&self) -> anyhow::Result<bool> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(false)
            }
            fn covers(&self, host: &str) -> bool {
                host == "api.stripe.com"
            }
            fn leaf(&self, _host: &str) -> anyhow::Result<roll_intercept::Leaf> {
                anyhow::bail!("none")
            }
            fn filter(&self, _req: roll_intercept::Outgoing<'_>) -> Result<roll_intercept::Filtered, String> {
                Ok(Default::default())
            }
        }
        let i = Arc::new(Counting(std::sync::atomic::AtomicUsize::new(0)));
        let interceptor = roll_intercept::Interceptor::new(i.clone(), roll_intercept::system_upstream(), roll_intercept::public_dial());
        let proxy = Proxy { network: "n".into(), hosts: vec!["api.stripe.com".into()], ports: WEB_PORTS.to_vec(), refused: Mutex::new(VecDeque::new()), intercept: Mutex::new(Some(Arc::new(interceptor))), counts: Default::default() };
        let (mut client, server) = tokio::io::duplex(4096);
        client.write_all(b"CONNECT api.stripe.com:443 HTTP/1.1\r\nhost: api.stripe.com:443\r\n\r\n").await.unwrap();
        assert!(handle(server, &proxy, false).await.is_none(), "not a tunnel");
        let mut got = [0u8; 39];
        client.read_exact(&mut got).await.unwrap();
        assert!(got.starts_with(b"HTTP/1.1 200 Connection established"), "{:?}", String::from_utf8_lossy(&got));
        for _ in 0..100 {
            if i.0.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(i.0.load(std::sync::atomic::Ordering::SeqCst) > 0, "handed to the interception");
        // Its refusal counted for the network (the CA no longer stands).
        for _ in 0..100 {
            if proxy.counts.lock().get("n").is_some_and(|c| !c.refused.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(proxy.counts.lock().get("n").is_some_and(|c| c.refused.iter().any(|r| r.starts_with("api.stripe.com"))), "{:?}", proxy.counts.lock());
    }
}
