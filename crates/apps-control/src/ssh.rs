//! Plain SSH to an instance (docs/apps/README.md, "Plain SSH, scp and rsync"), as Render's SSH and
//! Fly's `fly ssh console` and sftp are: a person's own `ssh`, `scp`, `sftp` and `rsync -e ssh`,
//! signed in with an SSH key on their roll account.
//!
//! - **Who.** Public keys only, looked up in roll accounts by fingerprint on every connection
//!   ([`crate::integrations::SshKeys`]); a security key's signature only if it was touched. A
//!   connection that ends without signing in after a key or username was refused counts once
//!   against the address in the accounts' durable throttle (a client offering its agent's keys in
//!   turn until one fits never does); past it every key is refused.
//! - **Where.** The username names the environment: its hostname's label (`<slug>`), or
//!   `svc_….<env>`; `.<instance>` picks one of its running instances, else it's the one a shell
//!   would get (a web service woken and held). A name that matches nothing reads exactly as one
//!   the person can't reach.
//! - **Still theirs.** The key that signed a connection in is looked up again before each
//!   session opens and every [`RECHECK`] while it lasts: removed (or its person gone), the
//!   connection ends, whatever runs in it. A person an admin cuts off loses their keys, and every
//!   connection they signed in before it ends ([`crate::cut_off`]).
//! - **May they.** Nothing is decided here. Each channel is a WebSocket to `GET …/exec` through the
//!   host's gated API ([`Apps::set_gated`]) as the person ([`roll_auth::ActAsPerson`], their
//!   address as [`roll_auth::ClientIp`]): the gate decides it as their session would be, now
//!   (admin, as a shell is; their company's sign-in policy too), the route runs on the service's
//!   owner (`Cluster::dispatch`, an upgrade forwarded there), checks roll secrets' reveal rule,
//!   takes one of the environment's shell places and audits the session. A refusal is the gate's
//!   own words on stderr.
//! - **What.** A shell (with a terminal when asked: `ssh` alone), a command (`ssh host cmd`, and
//!   so `scp -O`'s `scp -t` and `rsync --server`, which the image must have), and the `sftp`
//!   subsystem (the image's own `sftp-server`, which OpenSSH 9's `scp` uses too); `HUP`, `INT`
//!   and `TERM` signal requests go to the command, and a session that ends before its command
//!   hangs it up ([`Apps::hang_up`]). Never port
//!   forwarding, agent forwarding, X11 or the client's environment.
//! - **Behind a load balancer.** Connections from its addresses (`ROLL_APPS_SSH_PROXY_FROM`)
//!   must start with a PROXY protocol v2 header, whose client address is the one every limit, the
//!   throttle and the gate's network rules see; one without it is refused.
//! - **Limits.** Connections per address and per person, sessions per connection, a deadline to
//!   sign in, keepalives, and SSH's own flow control: what a client sends waits in bounded
//!   buffers. The exec ends after ten idle minutes or eight hours, as `…/exec` says.

use crate::{Apps, Result};
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use russh::keys::{HashAlg, PrivateKey};
use russh::server::{Auth, Msg, Session};
use russh::{Channel, ChannelId, ChannelMsg, ChannelOpenFailure};
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

/// Connections from one address at once (signed in or not), on one node; an IPv6 address counts
/// as its /64 ([`subnet`]).
const PER_ADDRESS: usize = 16;
/// Connections that haven't signed in yet, at once, on one node (OpenSSH's MaxStartups): past it
/// new ones are refused, and people already in keep their places…
const PRE_AUTH: usize = 64;
/// …from this many on, a new one is dropped at random, [`PRE_AUTH_EARLY_RATE`] of them at first
/// and more as it fills, all at [`PRE_AUTH`] (OpenSSH's `MaxStartups 10:30:64`)…
const PRE_AUTH_EARLY: usize = 10;
const PRE_AUTH_EARLY_RATE: f64 = 0.3;
/// …and one source holds at most this many of them: an IPv4 address or an IPv6 /64…
const PRE_AUTH_PER_SOURCE: usize = 4;
/// …and an IPv6 /48 (a site's /64s together), so a few addresses can't hold every place.
const PRE_AUTH_PER_SITE: usize = 16;
/// Signed-in connections of one person at once, on one node.
const PER_PERSON: usize = 10;
/// Connections at once, on one node.
const PER_NODE: usize = 1024;
/// Sessions (shells, commands, sftp) one connection keeps open at once (OpenSSH's MaxSessions).
const PER_CONNECTION: usize = 10;
/// Keys a connection may offer that are refused (OpenSSH's MaxAuthTries): russh doesn't count
/// offers without a signature toward its own `max_auth_attempts`.
const REFUSALS: u32 = 6;
/// Other keys than the one that signed in that one person's connections may offer on a node in
/// [`PROBE_WINDOW`] (each answer says whether a key is registered; a client's agent offers the same
/// few every time): past it their sign-ins are refused until the window ends.
const PROBES: usize = 30;
const PROBE_WINDOW: Duration = Duration::from_secs(600);
/// How often a signed-in connection's key is looked up again.
const RECHECK: Duration = Duration::from_secs(60);
/// How long a connection has to send its banner…
const BANNER: Duration = Duration::from_secs(10);
/// …and to sign in, from when it connected.
const SIGN_IN: Duration = Duration::from_secs(20);
/// The longest a connection stays, however busy.
const CONNECTION_MAX: Duration = crate::shell::EXEC_MAX;

/// What a session's client sent that its command hasn't taken yet: this much waits at most…
const INBOX: usize = 1 << 20;
/// …and up to this much while the session's output waits to go out. russh opens a channel's
/// window as its data arrives, not as it's taken, and stops reading the whole connection while a
/// channel's own buffer is full: output can't go out then either, so a command that has to write
/// before it reads more (`ssh host cat < big`) would wait on itself.
const INBOX_SPILL: usize = 32 << 20;
/// What every session on this node holds past [`INBOX`] at once; past it they wait as above…
const NODE_SPILL: usize = 512 << 20;
/// …and what one person's sessions on this node hold past it, so one person can't take it all.
const PERSON_SPILL: usize = 64 << 20;
static SPILLED: AtomicUsize = AtomicUsize::new(0);

/// The signature algorithms taken (and advertised in `server-sig-algs`): never `ssh-rsa`'s SHA-1.
/// Security keys' (`sk-…@openssh.com`, as accounts take them) only with a touch ([`touched`]).
const KEY_ALGORITHMS: &[russh::keys::Algorithm] = &[
    russh::keys::Algorithm::Ed25519,
    russh::keys::Algorithm::SkEd25519,
    russh::keys::Algorithm::SkEcdsaSha2NistP256,
    russh::keys::Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP256 },
    russh::keys::Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP384 },
    russh::keys::Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP521 },
    russh::keys::Algorithm::Rsa { hash: Some(russh::keys::HashAlg::Sha512) },
    russh::keys::Algorithm::Rsa { hash: Some(russh::keys::HashAlg::Sha256) },
];

/// Whether a verified signature may sign in: a security key's only if the key was touched for it
/// (PROTOCOL.u2f's user-presence flag), as sshd and accounts' `sshsig.rs` refuse one without.
/// Its application string (`ssh:` by default) is in what the key signed (russh's ssh-key
/// verifies `SHA-256(application) ‖ flags ‖ counter ‖ SHA-256(data)`, as `sshsig.rs` does) and in
/// its fingerprint, which is how the account's key is found: a key made for another application
/// is another key. A security key is judged by its own type too, not only by the signature's
/// algorithm: one whose signature came under a plain algorithm is refused, never let in untouched.
fn touched(key: &russh::server::VerifiedPublicKey<'_>) -> bool {
    use russh::keys::Algorithm::{SkEcdsaSha2NistP256, SkEd25519};
    let sk = |a: &russh::keys::Algorithm| matches!(a, SkEd25519 | SkEcdsaSha2NistP256);
    if !sk(key.algorithm) && !sk(&key.public_key.algorithm()) {
        return true;
    }
    key.security_key.is_some_and(|sk| sk.flags & russh::server::SecurityKeySignature::USER_PRESENT != 0)
}

/// The key exchanges taken: russh's defaults without group exchange (the client picks the
/// group's size, and the server does the work) and groups 17 and 18 (8192 bits: costly to make
/// a node compute for anyone who connects).
const KEX: &[russh::kex::Name] = &[
    russh::kex::MLKEM768X25519_SHA256,
    russh::kex::CURVE25519,
    russh::kex::CURVE25519_PRE_RFC_8731,
    russh::kex::DH_G16_SHA512,
    russh::kex::DH_G15_SHA512,
    russh::kex::DH_G14_SHA256,
    russh::kex::EXTENSION_SUPPORT_AS_CLIENT,
    russh::kex::EXTENSION_SUPPORT_AS_SERVER,
    russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
    russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
];

/// What the `sftp` subsystem runs: the image's own `sftp-server`, wherever its distribution puts
/// it, or a clear refusal.
const SFTP: &str = r#"for p in /usr/lib/openssh/sftp-server /usr/libexec/openssh/sftp-server /usr/lib/ssh/sftp-server /usr/libexec/ssh/sftp-server /usr/libexec/sftp-server /usr/lib/sftp-server /usr/sbin/sftp-server; do if [ -x "$p" ]; then exec "$p"; fi; done; if command -v sftp-server >/dev/null 2>&1; then exec sftp-server; fi; echo "roll: this image has no sftp-server (install openssh-sftp-server; or use scp -O, or rsync, with scp or rsync in the image)" >&2; exit 127"#;

/// Where a username points: a service's environment, and maybe one of its instances.
#[derive(Clone, Debug, PartialEq)]
pub enum Dest {
    /// `<slug>[.<instance>]`: an environment by its hostname's label.
    Slug(String, Option<String>),
    /// `svc_….<env>[.<instance>]`.
    Service(String, String, Option<String>),
}

impl Dest {
    /// A username read: at most 200 characters of `a-z`, `0-9`, `-`, `_` and `.`, in two or three
    /// parts for a service's id.
    pub fn parse(user: &str) -> Option<Dest> {
        if user.is_empty() || user.len() > 200 || !user.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')) {
            return None;
        }
        let parts: Vec<&str> = user.split('.').collect();
        if parts.iter().any(|p| p.is_empty()) {
            return None;
        }
        let inst = |p: Option<&&str>| p.map(|s| s.to_string());
        match parts.as_slice() {
            [svc, env, rest @ ..] if svc.starts_with("svc_") && rest.len() <= 1 => Some(Dest::Service(svc.to_string(), env.to_string(), inst(rest.first()))),
            [svc, ..] if svc.starts_with("svc_") => None,
            [slug, rest @ ..] if rest.len() <= 1 && !slug.contains('_') => Some(Dest::Slug(slug.to_string(), inst(rest.first()))),
            _ => None,
        }
    }
}

/// What `GET /v1/apps/ssh` answers: where the listener is and its host key, to pin.
pub fn info(apps: &Apps, key: &PrivateKey) -> serde_json::Value {
    let public = key.public_key();
    let line = public.to_openssh().unwrap_or_default();
    let (host, port) = apps.cfg.ssh.clone().unzip();
    let known = host.as_ref().map(|h| match port {
        Some(22) | None => format!("{h} {line}"),
        Some(p) => format!("[{h}]:{p} {line}"),
    });
    serde_json::json!({
        "listening": host.is_some(),
        "host": host,
        "port": port,
        "host_key": line,
        "fingerprint": public.fingerprint(HashAlg::Sha256).to_string(),
        "known_hosts": known,
    })
}

impl Apps {
    /// The SSH listener's host key, the same on every node.
    pub async fn ssh_host_key(self: &Arc<Self>) -> Result<PrivateKey> {
        let seed = self.db(|s| s.ssh_host_seed()).await?;
        Ok(PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&seed)))
    }

    /// Serve SSH on `listener` until it fails (`ROLL_APPS_SSH_LISTEN`). Connections from
    /// `proxy_from` (load balancers, `ROLL_APPS_SSH_PROXY_FROM`) start with a PROXY protocol v2
    /// header naming the client, or are refused.
    /// How many connections the SSH server holds on this node. Each is given back as its
    /// connection is dropped, after a failed sign-in is counted: what a test waits on.
    #[doc(hidden)]
    pub fn ssh_connections(&self) -> usize {
        self.ssh_limits.get().map_or(0, |l| l.by_address.lock().values().sum())
    }

    pub async fn serve_ssh(self: Arc<Self>, listener: tokio::net::TcpListener, proxy_from: Vec<ipnet::IpNet>) -> anyhow::Result<()> {
        let key = self.ssh_host_key().await.map_err(|e| anyhow::anyhow!("the SSH host key: {e}"))?;
        let config = Arc::new(russh::server::Config {
            server_id: russh::SshId::Standard("SSH-2.0-roll".into()),
            methods: russh::MethodSet::from(&[russh::MethodKind::PublicKey][..]),
            auth_rejection_time: Duration::from_millis(500),
            auth_rejection_time_initial: Some(Duration::ZERO),
            keys: vec![key],
            max_auth_attempts: 6,
            inactivity_timeout: Some(Duration::from_secs(1800)),
            keepalive_interval: Some(Duration::from_secs(30)),
            keepalive_max: 4,
            nodelay: true,
            preferred: russh::Preferred { key: std::borrow::Cow::Borrowed(KEY_ALGORITHMS), kex: std::borrow::Cow::Borrowed(KEX), ..russh::Preferred::DEFAULT },
            ..Default::default()
        });
        let limits = self.ssh_limits.get_or_init(Default::default).clone();
        loop {
            let (socket, peer) = match listener.accept().await {
                Ok(c) => c,
                Err(e) => {
                    // Out of descriptors, say: a moment, then on.
                    tracing::warn!(error = %e, "apps ssh: accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let peer = peer.ip().to_canonical();
            let proxied = proxy_from.iter().any(|n| n.contains(&peer));
            let (apps, config, limits) = (self.clone(), config.clone(), limits.clone());
            tokio::spawn(async move {
                let opened = tokio::time::Instant::now();
                let mut socket = socket;
                // Behind a balancer, the client is who its header names; a balancer's own
                // connection (`LOCAL`: a health check), or one it can't name (`UNSPEC`), is the
                // balancer.
                let ip = if !proxied {
                    peer
                } else {
                    match tokio::time::timeout(BANNER, proxy_v2(&mut socket)).await {
                        Ok(Ok(client)) => client.map_or(peer, |c| c.to_canonical()),
                        _ => return,
                    }
                };
                let Some((place, pre_auth)) = limits.connect(ip, roll()) else { return };
                let signed = Arc::new(Mutex::new(None));
                let keys = apps.ssh_keys();
                let gate_apps = apps.clone();
                let cut = tokio_util::sync::CancellationToken::new();
                let conn = Conn { apps, limits, ip, signed: signed.clone(), person: None, dest: None, waiting: HashMap::new(), sessions: 0, refused: 0, offered: Vec::new(), at_limit: false, lookup_failed: false, pre_auth: Some(pre_auth), _place: place, cut: cut.clone(), _hold: None };
                let running = match tokio::time::timeout(BANNER, russh::server::run_stream(config, socket, conn)).await {
                    Ok(Ok(r)) => r,
                    _ => return,
                };
                let handle = running.handle();
                let deadline = async {
                    tokio::time::sleep_until(opened + SIGN_IN).await;
                    if signed.lock().is_some() {
                        tokio::time::sleep_until(opened + CONNECTION_MAX).await;
                    }
                };
                // The key that signed in, looked up again: gone, the connection goes with it; two
                // lookups in a row that fail (the accounts' database) count as gone too.
                // The gate is asked again too, whether they may still open a shell there: an admin
                // demoted meanwhile doesn't keep the sessions they have open.
                let removed = async {
                    let mut failed = 0;
                    loop {
                        tokio::time::sleep(RECHECK).await;
                        let Some(s) = signed.lock().clone() else { continue };
                        let Some(keys) = &keys else { continue };
                        let checked = match s.removed(keys.as_ref()).await {
                            Some(true) => return "roll: this key was removed from your account",
                            Some(false) => match s.shut_out(&gate_apps, ip).await {
                                Some(true) => return "roll: you can't open a shell here any more",
                                other => other.is_some(),
                            },
                            None => false,
                        };
                        failed = if checked { 0 } else { failed + 1 };
                        if failed >= 2 {
                            return "roll: this key couldn't be checked again: connect again in a moment";
                        }
                    }
                };
                tokio::select! {
                    r = running => if let Err(e) = r {
                        tracing::debug!(error = %e, "apps ssh: connection ended");
                    },
                    _ = deadline => {
                        let _ = handle.disconnect(russh::Disconnect::ByApplication, "roll: time's up".into(), "en".into()).await;
                    }
                    why = removed => {
                        let _ = handle.disconnect(russh::Disconnect::ByApplication, why.into(), "en".into()).await;
                    }
                    _ = cut.cancelled() => {
                        let _ = handle.disconnect(russh::Disconnect::ByApplication, "roll: an admin cut you off: sign in to roll again".into(), "en".into()).await;
                    }
                }
            });
        }
    }
}

/// PROXY protocol v2's signature, its first 12 bytes.
const PROXY_V2: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";

/// A PROXY protocol v2 header read off `socket`, and nothing past it: the client's address, or
/// none for the balancer's own connection (`LOCAL`).
async fn proxy_v2(socket: &mut tokio::net::TcpStream) -> std::io::Result<Option<IpAddr>> {
    use tokio::io::AsyncReadExt;
    let bad = |why: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("PROXY v2: {why}"));
    let mut head = [0u8; 16];
    socket.read_exact(&mut head).await?;
    let len = proxy_v2_len(&head).map_err(bad)?;
    let mut rest = vec![0u8; len];
    socket.read_exact(&mut rest).await?;
    proxy_v2_client(&head, &rest).map_err(bad)
}

/// The length of what follows a PROXY v2 header's first 16 bytes (at most 1 KiB: addresses and
/// a balancer's TLVs).
fn proxy_v2_len(head: &[u8; 16]) -> std::result::Result<usize, &'static str> {
    if head[..12] != PROXY_V2 {
        return Err("no header (a balancer's connections need one)");
    }
    if head[12] >> 4 != 2 {
        return Err("not version 2");
    }
    let len = usize::from(u16::from_be_bytes([head[14], head[15]]));
    if len > 1024 { Err("too long") } else { Ok(len) }
}

/// The client's address a PROXY v2 header names (TCP over IPv4 or IPv6); none for `LOCAL`, and
/// for `PROXY` with `UNSPEC` (the spec: the connection's own address is the one to use).
fn proxy_v2_client(head: &[u8; 16], rest: &[u8]) -> std::result::Result<Option<IpAddr>, &'static str> {
    match (head[12] & 0x0f, head[13]) {
        (0, _) | (1, 0x00) => Ok(None),
        (1, 0x11) if rest.len() >= 12 => Ok(Some(IpAddr::from(<[u8; 4]>::try_from(&rest[..4]).unwrap_or_default()))),
        (1, 0x21) if rest.len() >= 36 => Ok(Some(IpAddr::from(<[u8; 16]>::try_from(&rest[..16]).unwrap_or_default()))),
        (1, _) => Err("not TCP over IPv4 or IPv6"),
        _ => Err("an unknown command"),
    }
}

/// What counts as one client's address: an IPv4 address, or an IPv6 address's /64 (what one
/// subscriber gets, so one client can't take a place per address).
pub(crate) fn subnet(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(std::net::Ipv6Addr::from(u128::from(v6) & !((1u128 << 64) - 1))),
        v4 => v4,
    }
}

/// An IPv6 address's /48 (one site's); none for IPv4, whose address is its source.
fn site(ip: IpAddr) -> Option<IpAddr> {
    match ip.to_canonical() {
        IpAddr::V6(v6) => Some(IpAddr::V6(std::net::Ipv6Addr::from(u128::from(v6) & !((1u128 << 80) - 1)))),
        IpAddr::V4(_) => None,
    }
}

/// A number in [0, 1), for [`PRE_AUTH_EARLY`]'s drops.
fn roll() -> f64 {
    let b: [u8; 4] = roll_crypto::random_array();
    f64::from(u32::from_le_bytes(b)) / 4_294_967_296.0
}

/// Whether a new connection is dropped with `held` not signed in yet and `roll` drawn
/// ([`PRE_AUTH_EARLY`]).
fn dropped_early(held: usize, roll: f64) -> bool {
    match held {
        h if h >= PRE_AUTH => true,
        h if h < PRE_AUTH_EARLY => false,
        h => roll < PRE_AUTH_EARLY_RATE + (1.0 - PRE_AUTH_EARLY_RATE) * (h - PRE_AUTH_EARLY) as f64 / (PRE_AUTH - PRE_AUTH_EARLY) as f64,
    }
}

/// Connections not signed in yet: all of them, by source ([`subnet`]) and by IPv6 site ([`site`]).
#[derive(Default)]
struct PreAuth {
    held: usize,
    by_source: HashMap<IpAddr, usize>,
    by_site: HashMap<IpAddr, usize>,
}

/// Connections counted by address, by person and before signing in, on this node.
#[derive(Default)]
pub(crate) struct Limits {
    by_address: Mutex<HashMap<IpAddr, usize>>,
    by_person: Mutex<HashMap<String, usize>>,
    pre_auth: Mutex<PreAuth>,
    /// What each signed-in person's sessions hold past [`INBOX`] ([`PERSON_SPILL`]).
    spill_by_person: Mutex<HashMap<String, Arc<AtomicUsize>>>,
    /// The other keys each person's connections offered ([`PROBES`]), since when.
    probes_by_person: Mutex<HashMap<String, (std::time::Instant, std::collections::HashSet<String>)>>,
}

impl Limits {
    /// A connection's place by its address ([`subnet`]), and its place among those not signed in
    /// yet (given back when it signs in); `roll` decides an early drop ([`roll`]).
    fn connect(self: &Arc<Self>, ip: IpAddr, roll: f64) -> Option<(Place, Place)> {
        let (source, site) = (subnet(ip), site(ip));
        let mut m = self.by_address.lock();
        let mut pre = self.pre_auth.lock();
        let total: usize = m.values().sum();
        let n = m.get(&source).copied().unwrap_or(0);
        let from_source = pre.by_source.get(&source).copied().unwrap_or(0);
        let from_site = site.and_then(|s| pre.by_site.get(&s).copied()).unwrap_or(0);
        if n >= PER_ADDRESS || total >= PER_NODE || from_source >= PRE_AUTH_PER_SOURCE || from_site >= PRE_AUTH_PER_SITE || dropped_early(pre.held, roll) {
            return None;
        }
        *m.entry(source).or_default() += 1;
        pre.held += 1;
        *pre.by_source.entry(source).or_default() += 1;
        if let Some(s) = site {
            *pre.by_site.entry(s).or_default() += 1;
        }
        Some((Place { limits: self.clone(), key: Counted::Address(source) }, Place { limits: self.clone(), key: Counted::PreAuth(source, site) }))
    }

    /// What `person`'s sessions hold past [`INBOX`] on this node, shared by their connections.
    fn spill_of(&self, person: &str) -> Arc<AtomicUsize> {
        self.spill_by_person.lock().entry(person.to_string()).or_default().clone()
    }

    /// `others` (fingerprints a connection offered besides the one that signs `person` in)
    /// counted against their [`PROBES`]: whether they're still within it.
    fn probed<'a>(&self, person: &str, others: impl Iterator<Item = &'a String>) -> bool {
        let mut m = self.probes_by_person.lock();
        let now = std::time::Instant::now();
        m.retain(|_, (since, _)| now.duration_since(*since) < PROBE_WINDOW);
        let mut others = others.peekable();
        if others.peek().is_none() {
            return m.get(person).is_none_or(|(_, seen)| seen.len() <= PROBES);
        }
        let (_, seen) = m.entry(person.to_string()).or_insert_with(|| (now, Default::default()));
        for k in others {
            if seen.len() > PROBES {
                break;
            }
            seen.insert(k.clone());
        }
        seen.len() <= PROBES
    }

    fn sign_in(self: &Arc<Self>, person: &str) -> Option<Place> {
        let mut m = self.by_person.lock();
        let n = m.entry(person.to_string()).or_default();
        if *n >= PER_PERSON {
            return None;
        }
        *n += 1;
        Some(Place { limits: self.clone(), key: Counted::Person(person.to_string()) })
    }
}

enum Counted {
    Address(IpAddr),
    Person(String),
    /// Its source and site ([`PreAuth`]).
    PreAuth(IpAddr, Option<IpAddr>),
}

/// One connection's place in its [`Limits`], given back when dropped.
struct Place {
    limits: Arc<Limits>,
    key: Counted,
}

impl Drop for Place {
    fn drop(&mut self) {
        fn give_back<K: std::hash::Hash + Eq>(m: &mut HashMap<K, usize>, k: &K) {
            if let Some(n) = m.get_mut(k) {
                *n -= 1;
                if *n == 0 {
                    m.remove(k);
                }
            }
        }
        match &self.key {
            Counted::Address(ip) => give_back(&mut self.limits.by_address.lock(), ip),
            Counted::Person(p) => {
                let mut m = self.limits.by_person.lock();
                give_back(&mut m, p);
                // Their last connection here: their spill counter goes (sessions still ending keep
                // their own reference to it).
                if !m.contains_key(p) {
                    self.limits.spill_by_person.lock().remove(p);
                }
            }
            Counted::PreAuth(source, site) => {
                let mut pre = self.limits.pre_auth.lock();
                pre.held -= 1;
                give_back(&mut pre.by_source, source);
                if let Some(s) = site {
                    give_back(&mut pre.by_site, s);
                }
            }
        }
    }
}

/// Who a connection signed in as, with which key (its fingerprint), and where to.
#[derive(Clone)]
struct Signed {
    fingerprint: String,
    person: String,
    dest: Dest,
}

impl Signed {
    /// Whether the key is no longer this person's (removed, or they can't sign in any more); none
    /// when the lookup failed.
    async fn removed(&self, keys: &dyn crate::integrations::SshKeys) -> Option<bool> {
        match keys.person(&self.fingerprint, false).await {
            Ok(p) => Some(p.as_deref() != Some(self.person.as_str())),
            Err(e) => {
                tracing::warn!(error = %e, "apps ssh: a signed-in key's lookup failed");
                None
            }
        }
    }

    /// Whether the gate no longer lets this person open a shell where they signed in to (an admin
    /// demoted, a person cut off from the project or its networks): the exec route asked again as
    /// them, without an upgrade, so nothing opens. None when it couldn't tell.
    async fn shut_out(&self, apps: &Arc<Apps>, ip: IpAddr) -> Option<bool> {
        // No gated API here, no shell either (each session's exec says so).
        let Some(api) = apps.gated() else { return Some(false) };
        let Some((svc, env, _)) = resolve(apps, &self.dest).await else { return Some(true) };
        let mut req = axum::http::Request::get(format!("/v1/apps/services/{svc}/environments/{env}/exec")).body(axum::body::Body::empty()).ok()?;
        let who = roll_auth::ActAsPerson(self.person.as_str().into());
        req.extensions_mut().insert(roll_cluster::Acting(who.hop()));
        req.extensions_mut().insert(who);
        req.extensions_mut().insert(roll_auth::ClientIp(ip));
        let res = tower::ServiceExt::oneshot(api, req).await.ok()?;
        match res.status().as_u16() {
            403 | 404 => Some(true),
            s if s >= 500 => None,
            _ => Some(false),
        }
    }
}

/// A session channel opened and not started yet: its terminal, if one was asked for.
struct Waiting {
    channel: Channel<Msg>,
    pty: Option<(u32, u32)>,
}

/// One connection.
struct Conn {
    apps: Arc<Apps>,
    limits: Arc<Limits>,
    ip: IpAddr,
    /// The key and person that signed in, shared with the connection's task (its deadline and
    /// [`RECHECK`]).
    signed: Arc<Mutex<Option<Signed>>>,
    /// Who signed in, and their place in [`PER_PERSON`].
    person: Option<(String, Place)>,
    dest: Option<Dest>,
    waiting: HashMap<ChannelId, Waiting>,
    /// Session channels opened so far that haven't closed.
    sessions: usize,
    /// Keys or usernames refused so far (past [`REFUSALS`] it ends). A connection that refused any and
    /// then ends without signing in counts once against the address (on drop), so a client
    /// offering every key in its agent counts as one try, and one whose second key signs in counts
    /// against the person's [`PROBES`] only.
    refused: u32,
    /// The keys offered or tried so far, each once (past [`REFUSALS`] + 1 it ends: accepted
    /// offers say a key is someone's as surely as refused ones say it isn't).
    offered: Vec<String>,
    /// It signed in (a good signature) and was refused only for the person's other connections
    /// ([`PER_PERSON`]): no failed sign-in, whatever it offered first (the person's [`PROBES`]
    /// counted those).
    at_limit: bool,
    /// A key's lookup failed (the accounts' database): keys offered and accepted don't count then,
    /// only ones refused.
    lookup_failed: bool,
    /// Its place among connections not signed in yet ([`PRE_AUTH`], [`PRE_AUTH_PER_SOURCE`]),
    /// until it signs in.
    pre_auth: Option<Place>,
    _place: Place,
    /// Cancelled when the person who signed in is cut off ([`crate::cut_off`]), with their hold
    /// on it once they've signed in.
    cut: tokio_util::sync::CancellationToken,
    _hold: Option<crate::cut_off::PersonHold>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        // Keys offered and accepted count too: each said a key is someone's. Never a refusal
        // that wasn't a failed sign-in (the person's limit, a lookup that failed).
        let failed = self.refused > 0 || (!self.offered.is_empty() && !self.lookup_failed);
        if failed && self.person.is_none() && !self.at_limit
            && let Some(keys) = self.apps.ssh_keys()
        {
            let ip = self.ip;
            tokio::spawn(async move { keys.failed(ip).await });
        }
    }
}

impl Conn {
    /// A key offered for `user`: whose it is, if the username names something and the address
    /// isn't throttled. What's refused counts against the address if the connection never signs
    /// in; a lookup that failed (the accounts' database) is an error, refused without counting.
    async fn who(&mut self, user: &str, key: &russh::keys::PublicKey, used: bool) -> std::result::Result<Option<(String, Dest)>, ()> {
        let Some(keys) = self.apps.ssh_keys() else { return Ok(None) };
        if !keys.allowed(self.ip).await {
            return Ok(None);
        }
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        if !self.offered.contains(&fingerprint) {
            self.offered.push(fingerprint.clone());
        }
        let found = match Dest::parse(user) {
            Some(d) => match keys.person(&fingerprint, used).await {
                Ok(p) => p.map(|p| (p, d)),
                Err(e) => {
                    tracing::warn!(error = %e, "apps ssh: a key's lookup failed");
                    self.lookup_failed = true;
                    return Err(());
                }
            },
            None => None,
        };
        self.refused += u32::from(found.is_none());
        Ok(found)
    }

    /// Accept, or refuse; past [`REFUSALS`] the connection ends (probing keys one by one costs a
    /// connection each six).
    fn refuse_or(&self, accept: bool) -> std::result::Result<Auth, russh::Error> {
        if self.refused > REFUSALS || self.offered.len() > REFUSALS as usize + 1 {
            return Err(russh::Error::Disconnect);
        }
        Ok(if accept { Auth::Accept } else { Auth::reject() })
    }

    /// Start a session channel: `command` (none: a login shell) through the gated exec route,
    /// on its own task. The key is looked up again first, as when a channel opens: a channel
    /// opened before it was removed starts nothing.
    async fn start(&mut self, id: ChannelId, command: Option<String>, session: &mut Session) -> std::result::Result<(), russh::Error> {
        let (Some(w), Some((person, _)), Some(dest)) = (self.waiting.remove(&id), self.person.as_ref(), self.dest.clone()) else {
            return session.channel_failure(id);
        };
        let signed = self.signed.lock().clone();
        if let (Some(signed), Some(keys)) = (signed, self.apps.ssh_keys())
            && signed.removed(keys.as_ref()).await == Some(true)
        {
            session.channel_failure(id)?;
            return session.disconnect(russh::Disconnect::ByApplication, "roll: this key was removed from your account", "en");
        }
        session.channel_success(id)?;
        let (apps, spill, person, ip) = (self.apps.clone(), self.limits.spill_of(person), person.clone(), self.ip);
        tokio::spawn(async move { bridge(apps, person, spill, ip, dest, w, command).await });
        Ok(())
    }
}

impl russh::server::Handler for Conn {
    type Error = russh::Error;

    async fn auth_none(&mut self, _user: &str) -> std::result::Result<Auth, Self::Error> {
        Ok(Auth::Reject { proceed_with_methods: Some(russh::MethodSet::from(&[russh::MethodKind::PublicKey][..])), partial_success: false })
    }

    async fn auth_publickey_offered(&mut self, user: &str, offer: russh::server::PublicKeyOffer<'_>) -> std::result::Result<Auth, Self::Error> {
        if !KEY_ALGORITHMS.contains(offer.algorithm) {
            self.refused += 1;
            return self.refuse_or(false);
        }
        match self.who(user, offer.public_key, false).await {
            Ok(found) => self.refuse_or(found.is_some()),
            Err(()) => Ok(Auth::reject()),
        }
    }

    async fn auth_publickey(&mut self, user: &str, key: russh::server::VerifiedPublicKey<'_>) -> std::result::Result<Auth, Self::Error> {
        // A signature in an algorithm not offered here (`ssh-rsa`'s SHA-1) is refused whatever key,
        // and so is a security key's made without a touch: a failed sign-in, as sshd counts it.
        if !KEY_ALGORITHMS.contains(key.algorithm) || !touched(&key) {
            self.refused += 1;
            return self.refuse_or(false);
        }
        let (person, dest) = match self.who(user, key.public_key, true).await {
            Ok(Some(found)) => found,
            Ok(None) => return self.refuse_or(false),
            Err(()) => return Ok(Auth::reject()),
        };
        // The other keys this connection offered count against the person: signing in doesn't
        // make probing others' keys free. Past their budget it's a failed sign-in.
        let fingerprint = key.public_key.fingerprint(HashAlg::Sha256).to_string();
        if !self.limits.probed(&person, self.offered.iter().filter(|f| **f != fingerprint)) {
            self.refused += 1;
            return self.refuse_or(false);
        }
        // Their other connections count here only: it isn't a failed sign-in.
        let Some(place) = self.limits.sign_in(&person) else {
            self.at_limit = true;
            return Ok(Auth::reject());
        };
        *self.signed.lock() = Some(Signed { fingerprint, person: person.clone(), dest: dest.clone() });
        self._hold = Some(self.apps.hold_person(&person, code_sql::now_ms(), self.cut.clone()));
        self.person = Some((person, place));
        self.dest = Some(dest);
        self.pre_auth = None;
        Ok(Auth::Accept)
    }

    async fn channel_open_session(&mut self, channel: Channel<Msg>, reply: russh::server::ChannelOpenHandle, session: &mut Session) -> std::result::Result<(), Self::Error> {
        let signed = self.signed.lock().clone();
        let (Some(signed), Some(keys)) = (signed, self.apps.ssh_keys()) else {
            reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
            return Ok(());
        };
        // The key is looked up again for every session: one removed since sign-in ends the
        // connection. (A lookup that failed is the minute's re-check's to count.)
        if signed.removed(keys.as_ref()).await == Some(true) {
            reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
            return session.disconnect(russh::Disconnect::ByApplication, "roll: this key was removed from your account", "en");
        }
        if self.sessions >= PER_CONNECTION {
            reply.reject(ChannelOpenFailure::ResourceShortage).await;
            return Ok(());
        }
        self.sessions += 1;
        self.waiting.insert(channel.id(), Waiting { channel, pty: None });
        reply.accept().await;
        Ok(())
    }

    async fn channel_close(&mut self, id: ChannelId, _session: &mut Session) -> std::result::Result<(), Self::Error> {
        self.waiting.remove(&id);
        self.sessions = self.sessions.saturating_sub(1);
        Ok(())
    }

    // Port forwarding (either way), sockets, X11 and the agent: never.
    async fn channel_open_direct_tcpip(&mut self, _: Channel<Msg>, _: &str, _: u32, _: &str, _: u32, reply: russh::server::ChannelOpenHandle, _: &mut Session) -> std::result::Result<(), Self::Error> {
        reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
        Ok(())
    }

    async fn channel_open_forwarded_tcpip(&mut self, _: Channel<Msg>, _: &str, _: u32, _: &str, _: u32, reply: russh::server::ChannelOpenHandle, _: &mut Session) -> std::result::Result<(), Self::Error> {
        reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
        Ok(())
    }

    async fn channel_open_direct_streamlocal(&mut self, _: Channel<Msg>, _: &str, reply: russh::server::ChannelOpenHandle, _: &mut Session) -> std::result::Result<(), Self::Error> {
        reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
        Ok(())
    }

    async fn channel_open_x11(&mut self, _: Channel<Msg>, _: &str, _: u32, reply: russh::server::ChannelOpenHandle, _: &mut Session) -> std::result::Result<(), Self::Error> {
        reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
        Ok(())
    }

    async fn x11_request(&mut self, id: ChannelId, _: bool, _: &str, _: &str, _: u32, session: &mut Session) -> std::result::Result<(), Self::Error> {
        session.channel_failure(id)
    }

    async fn env_request(&mut self, id: ChannelId, _: &str, _: &str, session: &mut Session) -> std::result::Result<(), Self::Error> {
        session.channel_failure(id)
    }

    #[allow(clippy::too_many_arguments)]
    async fn pty_request(&mut self, id: ChannelId, _term: &str, cols: u32, rows: u32, _: u32, _: u32, _: &[(russh::Pty, u32)], session: &mut Session) -> std::result::Result<(), Self::Error> {
        match self.waiting.get_mut(&id) {
            Some(w) => {
                w.pty = Some((cols, rows));
                session.channel_success(id)
            }
            None => session.channel_failure(id),
        }
    }

    async fn shell_request(&mut self, id: ChannelId, session: &mut Session) -> std::result::Result<(), Self::Error> {
        self.start(id, None, session).await
    }

    async fn exec_request(&mut self, id: ChannelId, data: &[u8], session: &mut Session) -> std::result::Result<(), Self::Error> {
        match std::str::from_utf8(data) {
            Ok(c) if !c.trim().is_empty() => self.start(id, Some(c.to_string()), session).await,
            _ => session.channel_failure(id),
        }
    }

    async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut Session) -> std::result::Result<(), Self::Error> {
        if name != "sftp" {
            return session.channel_failure(id);
        }
        // Binary both ways: never on a terminal, whatever was asked.
        if let Some(w) = self.waiting.get_mut(&id) {
            w.pty = None;
        }
        self.start(id, Some(SFTP.to_string()), session).await
    }
}

/// An SSH username's environment as `(service, environment)`: a slug looked up (none: no such
/// environment, which reads as one the person can't reach).
async fn resolve(apps: &Arc<Apps>, dest: &Dest) -> Option<(String, String, Option<String>)> {
    match dest {
        Dest::Service(svc, env, inst) => Some((svc.clone(), env.clone(), inst.clone())),
        Dest::Slug(slug, inst) => {
            let s = slug.clone();
            let row = apps.db(move |st| st.environment_by_slug(&s)).await.ok().flatten()?;
            Some((row.service, row.name, inst.clone()))
        }
    }
}

/// The gated exec route as `person`, over an in-memory HTTP connection (the WebSocket upgrade
/// needs one): its socket, or the refusal's words.
async fn open_exec(apps: &Arc<Apps>, person: &str, ip: IpAddr, path: &str) -> std::result::Result<tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>, String> {
    let api = apps.gated().ok_or_else(|| "roll apps can't reach its API on this node".to_string())?;
    let (ours, theirs) = tokio::io::duplex(256 << 10);
    let who = roll_auth::ActAsPerson(person.into());
    let service = hyper::service::service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
        let mut req = req.map(axum::body::Body::new);
        // Who, for the gate (looked up now, as their session would be) and for the hop to the
        // service's owner, which signs it and looks them up again there.
        req.extensions_mut().insert(roll_cluster::Acting(who.hop()));
        req.extensions_mut().insert(who.clone());
        req.extensions_mut().insert(roll_auth::ClientIp(ip));
        tower::ServiceExt::oneshot(api.clone(), req)
    });
    tokio::spawn(async move {
        let conn = hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(theirs), service).with_upgrades();
        if let Err(e) = conn.await {
            tracing::debug!(error = %e, "apps ssh: the exec's connection ended");
        }
    });
    let cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default().max_message_size(Some(1 << 20)).max_frame_size(Some(1 << 20));
    match tokio_tungstenite::client_async_with_config(format!("ws://localhost{path}"), ours, Some(cfg)).await {
        Ok((ws, _)) => Ok(ws),
        Err(tokio_tungstenite::tungstenite::Error::Http(res)) => {
            let status = res.status();
            let said = res.body().as_deref().and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok()).and_then(|v| v["error"].as_str().map(str::to_string));
            Err(match (status.as_u16(), said) {
                // A stranger's service reads as a missing one: never its id.
                (404, _) => String::new(),
                (_, Some(s)) => s,
                (s, None) => format!("roll answered {s}"),
            })
        }
        Err(e) => Err(format!("the exec didn't open: {e}")),
    }
}

/// One session channel, to its end: the exec route's socket and the channel copied both ways,
/// then the command's exit status.
async fn bridge(apps: Arc<Apps>, person: String, spill: Arc<AtomicUsize>, ip: IpAddr, dest: Dest, w: Waiting, command: Option<String>) {
    let Waiting { channel, pty } = w;
    let user = match &dest {
        Dest::Slug(s, i) => [Some(s.as_str()), i.as_deref()].into_iter().flatten().collect::<Vec<_>>().join("."),
        Dest::Service(s, e, i) => [Some(s.as_str()), Some(e.as_str()), i.as_deref()].into_iter().flatten().collect::<Vec<_>>().join("."),
    };
    // Told on stderr, exit status 1. Empty: a name that reaches nothing of theirs.
    let refuse = async |why: String| {
        let why = if why.is_empty() { format!("no environment {user} that you can reach (a slug, or svc_<id>.<environment>, with .<instance> to pick one)") } else { why };
        let _ = channel.extended_data_bytes(1, bytes::Bytes::from(format!("roll: {why}\r\n"))).await;
        let _ = channel.exit_status(1).await;
        let _ = channel.eof().await;
        let _ = channel.close().await;
    };
    let Some((svc, env, inst)) = resolve(&apps, &dest).await else { return refuse(String::new()).await };
    let mut path = format!("/v1/apps/services/{svc}/environments/{env}/exec");
    if let Some(i) = &inst {
        path.push_str(&format!("?instance={i}"));
    }
    let ws = match open_exec(&apps, &person, ip, &path).await {
        Ok(ws) => ws,
        Err(why) => return refuse(why).await,
    };
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (cols, rows) = pty.map_or((None, None), |(c, r)| (Some(c.clamp(10, 1000)), Some(r.clamp(2, 500))));
    let start = serde_json::json!({ "command": command, "tty": pty.is_some(), "cols": cols, "rows": rows });
    if ws_tx.send(Message::Text(start.to_string().into())).await.is_err() {
        return refuse("the exec closed before it started".into()).await;
    }
    let (mut from_client, to_client) = channel.split();
    let inbox = Inbox::new(spill);
    // The client's side: its bytes, its end of input, its terminal's size, read into the inbox
    // while it has room ([`INBOX`]: the connection waits on this channel past it, as russh's
    // backpressure is)…
    let read = async {
        loop {
            loop {
                let changed = inbox.changed.notified();
                if inbox.room() {
                    break;
                }
                changed.await;
            }
            let m = match from_client.wait().await {
                Some(ChannelMsg::Data { data }) => Up::Data(data),
                Some(ChannelMsg::Eof) => Up::Eof,
                Some(ChannelMsg::WindowChange { col_width, row_height, .. }) => Up::Resize(col_width.clamp(10, 1000), row_height.clamp(2, 500)),
                Some(ChannelMsg::Signal { signal: russh::Sig::HUP }) => Up::Signal("HUP"),
                Some(ChannelMsg::Signal { signal: russh::Sig::INT }) => Up::Signal("INT"),
                Some(ChannelMsg::Signal { signal: russh::Sig::TERM }) => Up::Signal("TERM"),
                Some(ChannelMsg::Close) | None => Up::Closed,
                Some(_) => continue,
            };
            let closed = matches!(m, Up::Closed);
            inbox.push(m);
            if closed {
                return;
            }
        }
    };
    // …and on to the exec. Ends when the client closes.
    let write = async {
        loop {
            let changed = inbox.changed.notified();
            let sent = match inbox.pop() {
                None => {
                    changed.await;
                    continue;
                }
                Some(Up::Data(data)) => ws_tx.send(Message::Binary(data)).await,
                Some(Up::Eof) => ws_tx.send(Message::Text(r#"{"eof":true}"#.into())).await,
                Some(Up::Resize(c, r)) => ws_tx.send(Message::Text(serde_json::json!({ "resize": [c, r] }).to_string().into())).await,
                Some(Up::Signal(name)) => ws_tx.send(Message::Text(serde_json::json!({ "signal": name }).to_string().into())).await,
                Some(Up::Closed) => break,
            };
            if sent.is_err() {
                break;
            }
        }
        let _ = ws_tx.send(Message::Close(None)).await;
    };
    let up = async {
        tokio::select! {
            _ = write => {}
            _ = async { read.await; std::future::pending::<()>().await } => {}
        }
    };
    // The instance's side: what the command writes, then how it ended.
    let down = async {
        let mut exit = None;
        while let Some(Ok(m)) = ws_rx.next().await {
            match m {
                Message::Binary(b) if !b.is_empty() => {
                    // While this waits, the inbox takes more (see [`INBOX_SPILL`]).
                    inbox.out_waiting(true);
                    let sent = match b[0] {
                        2 => to_client.extended_data_bytes(1, b.slice(1..)).await,
                        _ => to_client.data_bytes(b.slice(1..)).await,
                    };
                    inbox.out_waiting(false);
                    if sent.is_err() {
                        return None;
                    }
                }
                Message::Text(t) => {
                    let v: serde_json::Value = serde_json::from_str(&t).unwrap_or_default();
                    if let Some(why) = v["error"].as_str() {
                        let _ = to_client.extended_data_bytes(1, bytes::Bytes::from(format!("roll: {why}\r\n"))).await;
                        exit = Some(1);
                    } else if let Some(code) = v["exit"].as_i64() {
                        exit = Some(code);
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        Some(exit)
    };
    let ended = tokio::select! {
        _ = up => None,
        e = down => e,
    };
    if let Some(exit) = ended {
        if let Some(code) = exit {
            let _ = to_client.exit_status(u32::try_from(code).ok().filter(|c| *c <= 255).unwrap_or(255)).await;
        }
        let _ = to_client.eof().await;
    }
    let _ = to_client.close().await;
}

/// One thing a session's client sent, in order.
enum Up {
    Data(bytes::Bytes),
    Eof,
    Resize(u32, u32),
    /// `HUP`, `INT` or `TERM` for the command.
    Signal(&'static str),
    Closed,
}

/// A session's input on its way to the exec ([`INBOX`], [`INBOX_SPILL`]).
struct Inbox {
    /// Its person's spill on this node ([`PERSON_SPILL`]).
    person: Arc<AtomicUsize>,
    /// What waits, and its size (data's bytes, and 64 for anything else).
    queue: Mutex<(VecDeque<Up>, usize)>,
    /// Whether the session's output is waiting to go out to the client.
    out_waiting: AtomicBool,
    /// Something was taken or added, or the output started waiting.
    changed: tokio::sync::Notify,
}

impl Inbox {
    fn new(person: Arc<AtomicUsize>) -> Inbox {
        Inbox { person, queue: Mutex::default(), out_waiting: AtomicBool::new(false), changed: tokio::sync::Notify::new() }
    }

    fn size(m: &Up) -> usize {
        match m {
            Up::Data(d) => d.len().max(64),
            _ => 64,
        }
    }

    /// What `held` bytes count against [`NODE_SPILL`].
    fn spilled(held: usize) -> usize {
        held.saturating_sub(INBOX)
    }

    fn room(&self) -> bool {
        let held = self.queue.lock().1;
        held < INBOX || (self.out_waiting.load(Ordering::SeqCst) && held < INBOX_SPILL && SPILLED.load(Ordering::SeqCst) < NODE_SPILL && self.person.load(Ordering::SeqCst) < PERSON_SPILL)
    }

    fn push(&self, m: Up) {
        let mut q = self.queue.lock();
        let before = Self::spilled(q.1);
        q.1 += Self::size(&m);
        q.0.push_back(m);
        SPILLED.fetch_add(Self::spilled(q.1) - before, Ordering::SeqCst);
        self.person.fetch_add(Self::spilled(q.1) - before, Ordering::SeqCst);
        drop(q);
        self.changed.notify_waiters();
    }

    fn pop(&self) -> Option<Up> {
        let mut q = self.queue.lock();
        let m = q.0.pop_front()?;
        let before = Self::spilled(q.1);
        q.1 -= Self::size(&m);
        SPILLED.fetch_sub(before - Self::spilled(q.1), Ordering::SeqCst);
        self.person.fetch_sub(before - Self::spilled(q.1), Ordering::SeqCst);
        drop(q);
        self.changed.notify_waiters();
        Some(m)
    }

    fn out_waiting(&self, waiting: bool) {
        self.out_waiting.store(waiting, Ordering::SeqCst);
        if waiting {
            self.changed.notify_waiters();
        }
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        let held = Self::spilled(self.queue.get_mut().1);
        SPILLED.fetch_sub(held, Ordering::SeqCst);
        self.person.fetch_sub(held, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::Dest;
    use std::net::IpAddr;
    use std::sync::Arc;

    #[test]
    fn a_source_holds_a_share_of_the_places_before_sign_in() {
        let limits = Arc::new(super::Limits::default());
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        // A roll that drops nothing early, until every place is taken.
        let keep = 1.0;
        let mut held = Vec::new();
        for _ in 0..4 {
            held.push(limits.connect(ip("198.51.100.1"), keep).expect("one address's first four"));
        }
        assert!(limits.connect(ip("198.51.100.1"), keep).is_none(), "a fifth from one address");
        // An IPv6 /64 is one source; a /48's /64s hold 16 together.
        for net in 0..4 {
            for host in 1..=4 {
                held.push(limits.connect(ip(&format!("2001:db8:7:{net}::{host}")), keep).expect("a site's first sixteen"));
            }
            assert!(limits.connect(ip(&format!("2001:db8:7:{net}::99")), keep).is_none(), "a fifth from one /64");
        }
        assert!(limits.connect(ip("2001:db8:7:4::1"), keep).is_none(), "a seventeenth from one /48");
        assert!(limits.connect(ip("2001:db8:8::1"), keep).is_some(), "another site has its own");
        // Given back when it goes (or signs in).
        held.truncate(3);
        assert!(limits.connect(ip("198.51.100.1"), keep).is_some(), "a place came back");
        // Past ten waiting, a new one is dropped at random: 30% at first, all at 64.
        let mut held = Vec::new();
        let limits = Arc::new(super::Limits::default());
        for i in 0..10 {
            held.push(limits.connect(ip(&format!("203.0.113.{i}")), 0.0).expect("under ten, nothing is dropped"));
        }
        assert!(limits.connect(ip("203.0.113.10"), 0.29).is_none());
        held.push(limits.connect(ip("203.0.113.10"), 0.31).expect("past the rate at ten"));
        for i in 11..64 {
            held.push(limits.connect(ip(&format!("203.0.113.{i}")), keep).unwrap());
        }
        assert!(limits.connect(ip("203.0.113.64"), keep).is_none(), "all past 64");
    }

    #[test]
    fn proxy_v2_headers_name_the_client() {
        let header = |cmd: u8, fam: u8, addrs: &[u8]| {
            let mut h = [0u8; 16];
            h[..12].copy_from_slice(&super::PROXY_V2);
            (h[12], h[13]) = (0x20 | cmd, fam);
            h[14..].copy_from_slice(&(addrs.len() as u16).to_be_bytes());
            (h, addrs.to_vec())
        };
        let (h, rest) = header(1, 0x11, &[198, 51, 100, 9, 10, 0, 0, 1, 0xd4, 0x31, 0, 22]);
        assert_eq!(super::proxy_v2_len(&h), Ok(12));
        assert_eq!(super::proxy_v2_client(&h, &rest), Ok(Some("198.51.100.9".parse().unwrap())));
        let mut v6 = vec![0u8; 36];
        v6[..16].copy_from_slice(&"2001:db8::7".parse::<std::net::Ipv6Addr>().unwrap().octets());
        let (h, rest) = header(1, 0x21, &v6);
        assert_eq!(super::proxy_v2_client(&h, &rest), Ok(Some("2001:db8::7".parse().unwrap())));
        // A health check, and a proxied connection of an unknown family: the balancer itself.
        let (h, rest) = header(0, 0, &[]);
        assert_eq!(super::proxy_v2_client(&h, &rest), Ok(None));
        let (h, rest) = header(1, 0, &[]);
        assert_eq!(super::proxy_v2_client(&h, &rest), Ok(None));
        // A client's own banner isn't a header; nor is a UNIX socket's.
        assert!(super::proxy_v2_len(b"SSH-2.0-OpenSSH_").is_err());
        let (h, rest) = header(1, 0x31, &[0; 216]);
        assert!(super::proxy_v2_client(&h, &rest).is_err());
    }

    #[test]
    fn usernames_name_an_environment_and_maybe_an_instance() {
        assert_eq!(Dest::parse("shop-prod"), Some(Dest::Slug("shop-prod".into(), None)));
        assert_eq!(Dest::parse("shop-prod.roll-apps-x-production-abc123-1"), Some(Dest::Slug("shop-prod".into(), Some("roll-apps-x-production-abc123-1".into()))));
        assert_eq!(Dest::parse("svc_ab12.staging"), Some(Dest::Service("svc_ab12".into(), "staging".into(), None)));
        assert_eq!(Dest::parse("svc_ab12.staging.i-1"), Some(Dest::Service("svc_ab12".into(), "staging".into(), Some("i-1".into()))));
        for bad in ["", "svc_ab12", "a..b", "Shop", "a.b.c", "svc_a.b.c.d", "a/b", "root@x", "a_b"] {
            assert_eq!(Dest::parse(bad), None, "{bad}");
        }
    }
}
