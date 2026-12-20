//! roll previews' egress proxy on the fleet (docs/previews.md, "Roll-only egress on the fleet"):
//! the one way out of a closed preview's Fargate task, whose subnets have no other route than
//! the endpoints it starts with. Every node serves it (`ROLL_PREVIEWS_EGRESS`); a closed task is
//! told its own node's (`HTTPS_PROXY`).
//!
//! It keeps `egress.js`'s rules, Docker's per-preview proxy: HTTPS tunnels (`CONNECT`) and plain
//! HTTP to a listed host (`egress_hosts`) on port 443 or 80, connected to at a public address
//! it resolved itself, a key's bound host handed to the preview's interception, and anything
//! else a 403, said in the preview's activity.
//!
//! **Whose list a connection gets** is the isolation's to say, by the address it comes from
//! ([`Isolation::closed_at`]: on Fargate, the closed task with that address, from ECS, and its
//! tag, which rolld wrote and the task can't): never by anything the connection sends. An
//! address that isn't a closed task's is closed before a byte is read. A shut-in job's task (a
//! run on a copy that acts: a replay's, a flows run's) is tagged with a network of its own
//! ([`shut_in_network`]): it gets no host and no key of its preview's, so a replayed `POST` to a
//! listed payment provider goes nowhere.

use super::Runtime;
use crate::intercept::Interceptor;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing::warn;

/// The most a request's head may hold (its request line and headers).
const MAX_HEAD: usize = 16 << 10;
/// How long a connection has to send its head, and the proxy to reach its host.
const HEAD_WITHIN: Duration = Duration::from_secs(10);
const DIAL_WITHIN: Duration = Duration::from_secs(10);
/// How long one of a host's addresses has to answer before the next is tried, and how many are.
const DIAL_EACH: Duration = Duration::from_secs(4);
const DIAL_MOST: usize = 4;
/// Connections one node serves at once: past it a new one is closed at once.
const MAX_CONNECTIONS: usize = 4096;
/// Connections one address (one closed task) has open at once: past it its new one is closed
/// at once, so one task can't take the node's [`MAX_CONNECTIONS`] from the others.
const MAX_PER_TASK: usize = 256;
/// How long a tunnel or a plain request's connection may carry nothing either way before it's
/// closed.
const IDLE_FOR: Duration = Duration::from_secs(300);
/// The most refused hosts kept per preview for its activity (Docker's proxy's log tail is read
/// the same way).
const MAX_REFUSED: usize = 200;
/// How long a preview's interception is used before it's read again.
const INTERCEPT_FOR: Duration = Duration::from_secs(30);

/// A preview's interception as the proxy last read it: what it covers (its hosts and CA's
/// record), its interceptor, its CA, and when it was read. `None`: it has none.
pub(super) struct Kept {
    made: String,
    it: Option<(Arc<Interceptor>, String)>,
    read: Instant,
}

const FORBIDDEN: &[u8] = b"HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nroll previews: this host isn't in the project's egress_hosts\n";
const NO_PUBLIC: &[u8] = b"HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nroll previews: this host has no public address\n";
const BOUND_KEY: &[u8] = b"HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nroll previews: a key is bound to this host: call it over HTTPS\n";
const BAD: &[u8] = b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n";
const UNREACHED: &[u8] = b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n";
const TUNNEL: &[u8] = b"HTTP/1.1 200 Connection Established\r\n\r\n";

/// What a shut-in job's closed network's name ends in ([`shut_in_network`]). A preview's id has
/// no `@`.
const SHUT_IN: &str = "@shut-in";

/// The closed network a shut-in job of `preview` runs on on the fleet ([`crate::shut_in`]: a
/// replay's or a flows run's copy): what its task is tagged with, so the nodes' proxy tells it
/// from its preview's own services.
pub(super) fn shut_in_network(preview: &str) -> String {
    format!("{preview}{SHUT_IN}")
}

/// Whose a closed network is ([`Isolation::closed_at`]'s answer): its preview, and whether it's a
/// shut-in job's ([`shut_in_network`]).
fn whose(network: &str) -> (&str, bool) {
    match network.strip_suffix(SHUT_IN) {
        Some(preview) => (preview, true),
        None => (network, false),
    }
}

/// What a connection asks for: a tunnel, or one plain HTTP request (its head rewritten to the
/// origin's form).
#[derive(Debug, PartialEq)]
enum Ask {
    Connect { host: String, port: u16 },
    Http { host: String, port: u16, head: Vec<u8> },
}

impl Ask {
    fn target(&self) -> (&str, u16) {
        match self {
            Ask::Connect { host, port } | Ask::Http { host, port, .. } => (host, *port),
        }
    }
}

/// A host as a request names it: a DNS name (lowercase, no trailing dot), never an address or
/// anything with a port or user in it.
fn host_name(h: &str) -> Option<String> {
    let h = h.trim_end_matches('.').to_ascii_lowercase();
    let ok = !h.is_empty() && h.len() <= 253 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') && h.parse::<IpAddr>().is_err();
    ok.then_some(h)
}

/// Read a request's head (`MAX_HEAD` at most): it, and what came after it.
async fn read_head(s: &mut TcpStream) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(end + 4);
            return Ok((buf, rest));
        }
        if buf.len() > MAX_HEAD {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "a request's head too long"));
        }
        let n = s.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// The ask in a head: `CONNECT host:port`, or a request for an absolute `http://` URL.
fn parse(head: &[u8]) -> Option<Ask> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target, version) = (first.next()?, first.next()?, first.next()?);
    if first.next().is_some() || !version.starts_with("HTTP/1.") {
        return None;
    }
    if method == "CONNECT" {
        let (host, port) = target.rsplit_once(':')?;
        return Some(Ask::Connect { host: host_name(host)?, port: port.parse().ok()? });
    }
    let rest = target.strip_prefix("http://")?;
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let path = if path.starts_with('?') { format!("/{path}") } else { path.to_string() };
    if authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (authority, 80),
    };
    let host = host_name(host)?;
    // To the origin as it'd be asked directly: its path, its own `Host`, and nothing of the
    // proxy's (`Proxy-*`).
    let mut out = format!("{method} {path} {version}\r\nHost: {authority}\r\n");
    for line in lines.filter(|l| !l.is_empty()) {
        let name = line.split(':').next().unwrap_or_default().trim().to_ascii_lowercase();
        if name != "host" && !name.starts_with("proxy-") {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    out.push_str("\r\n");
    Some(Ask::Http { host, port, head: out.into_bytes() })
}

/// The connections each address has open ([`MAX_PER_TASK`]).
#[derive(Default)]
struct PerTask(parking_lot::Mutex<HashMap<IpAddr, usize>>);

/// One of an address's connections, counted while it lives.
struct Counted(Arc<PerTask>, IpAddr);

impl PerTask {
    fn take(self: &Arc<Self>, ip: IpAddr) -> Option<Counted> {
        let mut all = self.0.lock();
        let n = all.entry(ip).or_default();
        if *n >= MAX_PER_TASK {
            return None;
        }
        *n += 1;
        Some(Counted(self.clone(), ip))
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        let mut all = self.0.0.lock();
        if let Some(n) = all.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                all.remove(&self.1);
            }
        }
    }
}

/// Carry bytes both ways between `a` and `b` until both ends are done or nothing has moved
/// either way for `idle`. One end done shuts the other's writing side, as
/// `copy_bidirectional` does.
async fn tunnel(a: TcpStream, b: TcpStream, idle: Duration) {
    let began = Instant::now();
    let last = AtomicU64::new(0);
    let moved = || last.store(began.elapsed().as_millis() as u64, Ordering::Relaxed);
    async fn pump(mut from: tokio::net::tcp::OwnedReadHalf, mut to: tokio::net::tcp::OwnedWriteHalf, moved: &(dyn Fn() + Sync)) {
        let mut buf = vec![0u8; 16 << 10];
        loop {
            match from.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if to.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                    moved();
                }
            }
        }
        let _ = to.shutdown().await;
    }
    let ((ar, aw), (br, bw)) = (a.into_split(), b.into_split());
    let both = async { tokio::join!(pump(ar, bw, &moved), pump(br, aw, &moved)) };
    let quiet = async {
        loop {
            let since = began.elapsed().saturating_sub(Duration::from_millis(last.load(Ordering::Relaxed)));
            if since >= idle {
                return;
            }
            tokio::time::sleep(idle - since).await;
        }
    };
    tokio::select! {
        _ = both => {}
        _ = quiet => {}
    }
}

impl Runtime {
    /// This node was to serve the fleet's egress proxy and can't (`why`): its closed jobs don't
    /// start, rather than start with no way out.
    pub fn fleet_egress_down(&self, why: String) {
        *self.fleet_egress_down.lock() = Some(why);
    }

    /// Serve the fleet's egress proxy on `l` until it ends.
    pub async fn serve_fleet_egress(self: Arc<Self>, l: TcpListener) {
        let room = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
        let per_task = Arc::new(PerTask::default());
        loop {
            let (s, peer) = match l.accept().await {
                Ok(c) => c,
                Err(e) => {
                    warn!(error = %e, "previews: the egress proxy's accept");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let ip = peer.ip().to_canonical();
            let Some(counted) = per_task.take(ip) else { continue };
            let Ok(permit) = room.clone().try_acquire_owned() else { continue };
            let rt = self.clone();
            tokio::spawn(async move {
                let _held = (permit, counted);
                rt.egress_connection(s, ip).await;
            });
        }
    }

    async fn egress_connection(&self, mut s: TcpStream, ip: IpAddr) {
        // Whose it is, from the isolation's own records; nothing it sent. A shut-in job's gets no
        // host and no interception of its preview's: what it refused is still its preview's.
        let Some(network) = self.iso.closed_at(ip).await else { return };
        let (preview, shut_in) = whose(&network);
        let preview = preview.to_string();
        let Ok(Ok((head, rest))) = tokio::time::timeout(HEAD_WITHIN, read_head(&mut s)).await else { return };
        let Some(ask) = parse(&head) else {
            let _ = s.write_all(BAD).await;
            return;
        };
        let (host, port) = ask.target();
        let (host, port) = (host.to_string(), port);
        let hosts = if shut_in { Vec::new() } else { self.fleet_egress_hosts(&preview) };
        if !matches!(port, 443 | 80) || !crate::settings::egress_allows(&hosts, &host) {
            self.fleet_refused(&preview, &host, false);
            let _ = s.write_all(FORBIDDEN).await;
            return;
        }
        let intercepting = if shut_in { None } else { self.fleet_interceptor(&preview).await.map(|(it, _)| it).filter(|it| it.covers(&host)) };
        match ask {
            Ask::Connect { .. } => {
                // rolld swaps the placeholders, then dials a public address itself.
                if let Some(it) = intercepting {
                    if s.write_all(TUNNEL).await.is_err() {
                        return;
                    }
                    let (r, w) = s.into_split();
                    let client = tokio::io::join(std::io::Cursor::new(rest).chain(r), w);
                    let out = it.handle(client, &host, port).await;
                    (self.intercept_done(&preview))(host, out);
                    return;
                }
                let Some(mut up) = self.fleet_dial(&preview, &host, port, &mut s).await else { return };
                if s.write_all(TUNNEL).await.is_err() || up.write_all(&rest).await.is_err() {
                    return;
                }
                tunnel(s, up, IDLE_FOR).await;
            }
            Ask::Http { head, .. } => {
                // A key bound to this host goes to it over TLS only.
                if intercepting.is_some() {
                    let _ = s.write_all(BOUND_KEY).await;
                    return;
                }
                let Some(mut up) = self.fleet_dial(&preview, &host, port, &mut s).await else { return };
                if up.write_all(&head).await.is_err() || up.write_all(&rest).await.is_err() {
                    return;
                }
                // Whatever follows on this connection goes to the same host.
                tunnel(s, up, IDLE_FOR).await;
            }
        }
    }

    /// `host:port` at a public address it resolves to (roll-net's `private_ip`), connected to as
    /// resolved, each in turn until one answers: a listed name pointed at the cloud's metadata,
    /// a node or the VPC reaches nothing. `None` once the client was told why.
    async fn fleet_dial(&self, preview: &str, host: &str, port: u16, s: &mut TcpStream) -> Option<TcpStream> {
        let addrs: Vec<std::net::SocketAddr> = match tokio::time::timeout(DIAL_WITHIN, tokio::net::lookup_host((host, port))).await {
            Ok(Ok(a)) => a.filter(|a| !roll_net::private_ip(a.ip())).collect(),
            _ => Vec::new(),
        };
        if addrs.is_empty() {
            self.fleet_refused(preview, host, true);
            let _ = s.write_all(NO_PUBLIC).await;
            return None;
        }
        for addr in addrs.iter().take(DIAL_MOST) {
            if let Ok(Ok(up)) = tokio::time::timeout(DIAL_EACH, TcpStream::connect(addr)).await {
                return Some(up);
            }
        }
        let _ = s.write_all(UNREACHED).await;
        None
    }

    /// The hosts outside roll a preview's code may reach (its project's `egress_hosts`), read at
    /// every connection: a list that changed holds at once.
    fn fleet_egress_hosts(&self, preview: &str) -> Vec<String> {
        let Ok(row) = self.store.row(preview) else { return Vec::new() };
        let Ok(s) = self.store.settings(&row.project_id) else { return Vec::new() };
        s.egress_hosts.into_iter().filter(|h| crate::settings::egress_host_ok(h)).take(crate::settings::MAX_EGRESS_HOSTS).collect()
    }

    /// Note a refused host for the preview's activity, as Docker's proxy's log says it
    /// (`<host>`, `<host> private` when it's listed and has no public address).
    fn fleet_refused(&self, preview: &str, host: &str, private: bool) {
        let host: String = host.chars().take(253).collect();
        let said = if private { format!("{host} private") } else { host };
        let mut all = self.fleet_refused.lock();
        let seen = all.entry(preview.to_string()).or_default();
        if !seen.contains(&said) && seen.len() < MAX_REFUSED {
            seen.push(said);
        }
    }

    /// The preview's interception on the fleet (keys it holds placeholders for: docs/previews.md,
    /// "Keys a preview never holds"), and its CA: read again past [`INTERCEPT_FOR`], made again
    /// when what it covers changed. `None`: it has none, or this node intercepts nothing.
    async fn fleet_interceptor(&self, preview: &str) -> Option<(Arc<Interceptor>, String)> {
        if let Some(k) = self.fleet_interceptors.lock().get(preview).filter(|k| k.read.elapsed() < INTERCEPT_FOR) {
            return k.it.clone();
        }
        let source = self.intercepts.get()?.clone();
        let p = preview.to_string();
        let i = match tokio::task::spawn_blocking(move || source.of(&p)).await {
            Ok(Ok(i)) => i,
            Ok(Err(e)) => {
                warn!(preview, error = %format!("{e:#}"), "previews: reading a preview's interception");
                return None;
            }
            Err(_) => return None,
        };
        let made = i.as_ref().map(|i| format!("{}#{}", serde_json::to_string(&i.hosts).unwrap_or_default(), i.id)).unwrap_or_default();
        let mut all = self.fleet_interceptors.lock();
        if let Some(k) = all.get_mut(preview).filter(|k| k.made == made) {
            k.read = Instant::now();
            return k.it.clone();
        }
        let it = match i {
            Some(i) => {
                let (upstream, dial) = match &self.cfg.intercept_private {
                    Some(root) => (crate::intercept::with_root(root).ok()?, crate::intercept::any_dial()),
                    None => (crate::intercept::system_upstream(), crate::intercept::public_dial()),
                };
                Some((Arc::new(Interceptor::new(i.interception, upstream, dial)), i.ca_pem))
            }
            None => None,
        };
        all.insert(preview.to_string(), Kept { made, it: it.clone(), read: Instant::now() });
        it
    }

    /// A closed fleet job of an intercepted preview trusts its interception's CA, as Docker's
    /// do ([`Runtime::trust_intercept_ca`]).
    pub(super) async fn fleet_trust_intercept_ca(&self, preview: &str, job: &mut code_preview::isolation::Job) {
        if let Some((_, pem)) = self.fleet_interceptor(preview).await {
            job.env.push(("ROLL_INTERCEPT_CA".into(), pem));
            job.run = format!("{}\n{}", super::TRUST_INTERCEPT_CA, job.run);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use code_preview::isolation::{Can, Isolation, Job, Kind};
    use parking_lot::Mutex;

    /// An isolation whose one closed job, if any, is at this test's address (loopback).
    struct Closed(Mutex<Option<String>>);

    #[async_trait]
    impl Isolation for Closed {
        fn name(&self) -> &'static str {
            "fargate"
        }
        fn can(&self) -> Can {
            Can { closed_egress: true, ..Can::NOTHING }
        }
        async fn prepare(&self, _: &Job, _: &std::path::Path) -> anyhow::Result<()> {
            anyhow::bail!("not in this test")
        }
        async fn attach(&self, _: &str, _: Arc<Mutex<code_preview::docker::Tail>>) -> anyhow::Result<i32> {
            anyhow::bail!("not in this test")
        }
        async fn start(&self, _: &str, _: u16) -> anyhow::Result<std::net::SocketAddr> {
            anyhow::bail!("not in this test")
        }
        async fn running(&self, _: &str) -> bool {
            false
        }
        async fn logs_tail(&self, _: &str, _: usize) -> String {
            String::new()
        }
        async fn remove(&self, _: &str) {}
        async fn release(&self, _: &str) {}
        async fn remove_leftovers(&self, _: Kind) {}
        fn reach(&self, url: &str) -> String {
            url.to_string()
        }
        async fn closed_at(&self, ip: IpAddr) -> Option<String> {
            self.0.lock().clone().filter(|_| ip.is_loopback())
        }
        /// As Fargate's: the stack's one closed network, named as asked (what the task is tagged
        /// with).
        async fn network(&self, of: &str, closed: bool) -> anyhow::Result<Option<code_preview::isolation::Network>> {
            Ok(closed.then(|| code_preview::isolation::Network { name: of.to_string(), gateway: "http://node:3128".into(), closed: true }))
        }
    }

    struct NoTrees;

    #[async_trait]
    impl super::super::Trees for NoTrees {
        async fn prepare(&self, _: &dyn Isolation, _: &Job, _: &str, _: &str, _: Option<&str>) -> anyhow::Result<()> {
            anyhow::bail!("not in this test")
        }
        async fn run(&self, _: &Arc<dyn Isolation>, _: &code_preview::config::CheckSpec, _: &str, _: &str, _: &[(String, String)], _: Option<code_preview::isolation::Network>, _: Option<code_preview::docker::Watch>) -> anyhow::Result<code_preview::runner::RunOutput> {
            anyhow::bail!("not in this test")
        }
    }

    async fn ask(addr: std::net::SocketAddr, line: &str) -> String {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(format!("{line}\r\nHost: x\r\n\r\n").as_bytes()).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut out)).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    /// The fleet's proxy gives a connection the allow-list of the closed job its address is, as
    /// the isolation says, and nothing at all to an address that's no closed job's: another
    /// preview's list never applies, whatever the request names. What it refused is the
    /// preview's activity's.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_fleets_proxy_keeps_the_list_of_the_closed_job_a_connection_comes_from() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let new = |project: &str, number: i64| crate::store::New {
            project_id: project.into(),
            key: format!("pr{number}"),
            project_name: project.into(),
            repo: format!("acme/{project}"),
            change_id: Some(format!("chg_{number}")),
            branch: None,
            number: Some(number),
            title: "t".into(),
            github_pr: Some(number),
            head: "cs_1".into(),
            trusted: true,
            state: crate::State::Ready,
            expires_at: None,
            created_by: "roll".into(),
        };
        let (mine, _) = store.create(&new("prj_1", 1)).unwrap();
        store.create(&new("prj_2", 2)).unwrap();
        let held = |hosts: &[&str]| crate::Settings { egress: crate::settings::EgressRule::Roll, egress_hosts: hosts.iter().map(|h| h.to_string()).collect(), ..Default::default() };
        store.put_settings("prj_1", &held(&["listed.invalid"])).unwrap();
        store.put_settings("prj_2", &held(&["theirs.invalid"])).unwrap();
        let iso = Arc::new(Closed(Mutex::new(None)));
        let rt = Runtime::new(super::super::RuntimeConfig::default(), iso.clone(), Arc::new(NoTrees), store);
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(rt.clone().serve_fleet_egress(l));

        // No closed job here: closed with nothing said, even for a listed host.
        assert_eq!(ask(addr, "CONNECT listed.invalid:443 HTTP/1.1").await, "");
        *iso.0.lock() = Some(mine.id.clone());
        let theirs = ask(addr, "CONNECT theirs.invalid:443 HTTP/1.1").await;
        assert!(theirs.starts_with("HTTP/1.1 403") && theirs.contains("egress_hosts"), "another project's host: {theirs}");
        let port = ask(addr, "CONNECT listed.invalid:22 HTTP/1.1").await;
        assert!(port.starts_with("HTTP/1.1 403") && port.contains("egress_hosts"), "a listed host on another port: {port}");
        // Its own listed host passes the list, and is then reached only at a public address.
        let listed = ask(addr, "GET http://listed.invalid/ HTTP/1.1").await;
        assert!(listed.starts_with("HTTP/1.1 403") && listed.contains("no public address"), "{listed}");
        use crate::ports::Apps;
        assert_eq!(rt.egress_refused(&mine.id).await, ["theirs.invalid", "listed.invalid", "listed.invalid private"]);
    }

    /// The head of what the proxy answered (a tunnel it intercepts says no more until spoken
    /// to).
    async fn head(addr: std::net::SocketAddr, line: &str) -> String {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(format!("{line}\r\nHost: x\r\n\r\n").as_bytes()).await.unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        while !out.windows(4).any(|w| w == b"\r\n\r\n") {
            match tokio::time::timeout(Duration::from_secs(20), s.read(&mut buf)).await {
                Ok(Ok(n)) if n > 0 => out.extend_from_slice(&buf[..n]),
                _ => break,
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// A replay's run on a copy (`web@replay-…`, a shut-in job) gets a closed network of its
    /// own on the fleet, the name its task is tagged with, and the nodes' proxy gives that no
    /// host and no key of its preview's: a kept `POST` to a listed payment provider, replayed,
    /// goes nowhere. Its preview's own services keep both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_replays_copy_on_the_fleet_gets_no_host_and_no_key_of_its_previews() {
        struct Swaps;
        impl crate::intercept::Interception for Swaps {
            fn live(&self) -> anyhow::Result<bool> {
                Ok(true)
            }
            fn covers(&self, host: &str) -> bool {
                host == "api.stripe.invalid"
            }
            fn leaf(&self, _: &str) -> anyhow::Result<crate::intercept::Leaf> {
                anyhow::bail!("not in this test")
            }
            fn filter(&self, _: crate::intercept::Outgoing<'_>) -> Result<crate::intercept::Filtered, String> {
                Ok(Default::default())
            }
        }
        /// A key bound to the listed host, and whose interception was read.
        struct Keys(Mutex<Vec<String>>);
        impl crate::ports::Intercepts for Keys {
            fn of(&self, preview: &str) -> anyhow::Result<Option<crate::ports::Intercepted>> {
                self.0.lock().push(preview.to_string());
                Ok(Some(crate::ports::Intercepted { id: "ica_1".into(), hosts: vec!["api.stripe.invalid".into()], ca_pem: String::new(), interception: Arc::new(Swaps) }))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let new = crate::store::New {
            project_id: "prj_1".into(),
            key: "pr1".into(),
            project_name: "prj_1".into(),
            repo: "acme/shop".into(),
            change_id: Some("chg_1".into()),
            branch: None,
            number: Some(1),
            title: "t".into(),
            github_pr: Some(1),
            head: "cs_1".into(),
            trusted: true,
            state: crate::State::Ready,
            expires_at: None,
            created_by: "roll".into(),
        };
        let (p, _) = store.create(&new).unwrap();
        let held = crate::Settings { egress: crate::settings::EgressRule::Roll, egress_hosts: vec!["api.stripe.invalid".into()], replay_writes: true, ..Default::default() };
        store.put_settings("prj_1", &held).unwrap();
        let iso = Arc::new(Closed(Mutex::new(None)));
        let rt = Runtime::new(super::super::RuntimeConfig::default(), iso.clone(), Arc::new(NoTrees), store);
        let keys = Arc::new(Keys(Mutex::new(Vec::new())));
        rt.set_intercepts(keys.clone());
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(rt.clone().serve_fleet_egress(l));
        let roll = crate::settings::EgressRule::Roll;
        let own = rt.closed_network(&p.id, "web", roll, false).await.unwrap().expect("the preview's closed network");
        let copy = rt.closed_network(&p.id, &format!("web@replay-{}", p.id), roll, true).await.unwrap().expect("the copy's closed network");
        assert!(copy.closed && copy.name != own.name, "a network of its own: {copy:?} {own:?}");

        // The copy's task: neither the listed host nor its key.
        *iso.0.lock() = Some(copy.name.clone());
        for line in ["CONNECT api.stripe.invalid:443 HTTP/1.1", "POST http://api.stripe.invalid/v1/charges HTTP/1.1"] {
            let said = head(addr, line).await;
            assert!(said.starts_with("HTTP/1.1 403") && said.contains("egress_hosts"), "{line}: {said}");
        }
        assert!(keys.0.lock().is_empty(), "its preview's interception is never read for it");
        use crate::ports::Apps;
        assert_eq!(rt.egress_refused(&p.id).await, ["api.stripe.invalid"], "what it was refused is its preview's to read");

        // The preview's own service: its listed host, with the key swapped in.
        *iso.0.lock() = Some(own.name.clone());
        let said = head(addr, "CONNECT api.stripe.invalid:443 HTTP/1.1").await;
        assert!(said.starts_with("HTTP/1.1 200"), "intercepted: {said}");
        assert_eq!(*keys.0.lock(), vec![p.id.clone()]);
    }

    /// One closed task can't take the node's proxy from the others: past [`MAX_PER_TASK`]
    /// connections open from its address, its next one is closed with nothing said, and once
    /// one of its own ends it's served again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_task_holds_only_so_many_of_the_proxys_connections() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let iso = Arc::new(Closed(Mutex::new(Some("pv_1".into()))));
        let rt = Runtime::new(super::super::RuntimeConfig::default(), iso, Arc::new(NoTrees), store);
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(rt.serve_fleet_egress(l));
        // Held open, each waiting to send its head.
        let mut held = Vec::new();
        for _ in 0..MAX_PER_TASK {
            held.push(TcpStream::connect(addr).await.unwrap());
        }
        assert_eq!(ask(addr, "CONNECT unlisted.invalid:443 HTTP/1.1").await, "", "one past the cap is closed at once");
        drop(held.pop());
        let waited = Instant::now();
        let mut again = String::new();
        while !again.starts_with("HTTP/1.1 403") && waited.elapsed() < Duration::from_secs(5) {
            tokio::time::sleep(Duration::from_millis(20)).await;
            again = ask(addr, "CONNECT unlisted.invalid:443 HTTP/1.1").await;
        }
        assert!(again.starts_with("HTTP/1.1 403"), "served again once one of its own ended: {again:?}");
    }

    #[test]
    fn a_request_names_its_host_and_nothing_of_the_proxys_reaches_it() {
        assert_eq!(parse(b"CONNECT API.Stripe.com.:443 HTTP/1.1\r\nHost: x\r\n\r\n"), Some(Ask::Connect { host: "api.stripe.com".into(), port: 443 }));
        let Some(Ask::Http { host, port, head }) = parse(b"POST http://hooks.example/a?b=1 HTTP/1.1\r\nHost: elsewhere.example\r\nProxy-Authorization: x\r\nContent-Length: 2\r\n\r\n") else { panic!() };
        assert_eq!((host.as_str(), port), ("hooks.example", 80));
        assert_eq!(String::from_utf8(head).unwrap(), "POST /a?b=1 HTTP/1.1\r\nHost: hooks.example\r\nContent-Length: 2\r\n\r\n");
        // Never an address, a user, another scheme or an origin-form request.
        for bad in ["CONNECT 169.254.169.254:80 HTTP/1.1\r\n\r\n", "GET http://u@a.example/ HTTP/1.1\r\n\r\n", "GET https://a.example/ HTTP/1.1\r\n\r\n", "GET / HTTP/1.1\r\n\r\n", "CONNECT [::1]:443 HTTP/1.1\r\n\r\n"] {
            assert_eq!(parse(bad.as_bytes()), None, "{bad}");
        }
    }
}
