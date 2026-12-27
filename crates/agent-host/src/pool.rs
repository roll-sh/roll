//! An org's pool on this machine (docs/code/bots.md §6.3, Appendix B): CLIProxyAPI run from the
//! binary `[pool] proxy` names, with the config roll writes, managed through [`Management`].
//!
//! - **The config** ([`config_yaml`]) is fixed: management on loopback only with a key this daemon
//!   made, no control panel, no request log, cloaking off (the clients are the real CLIs), session
//!   affinity on. Only the routing strategy, the client keys and accounts' order and switches
//!   change after setup, through the management API.
//! - **Who gets the key.** Where agents run as a user of their own (docs/code/agents.md, "Two
//!   users"), they share the proxy's loopback and could listen on its port while it's down. The
//!   proxy can't listen on a Unix socket, so the daemon checks every connection before it sends
//!   the management key over it, from the kernel's own records (`/proc/net/tcp`, `tcp6`): the
//!   socket that accepted it belongs to the daemon's user, and every socket listening where it
//!   connected is one the proxy process it started holds (`/proc/<pid>/fd`). Anything else, or
//!   no proxy of its own running, gets nothing, and the call fails.
//! - **The management client** ([`Management`]) can make exactly the calls in [`Call`], each one of
//!   the proxy's endpoints. There is no call for downloading or uploading a credential, the
//!   proxy's request tool, its logs or any other part of its config: no code path reaches them.
//! - **What it reads** is typed ([`Credential`]): every field the proxy adds that isn't listed is
//!   dropped as it's read, so a summary that grows a secret still doesn't leak it. Errors never
//!   hold a body the proxy sent.
//! - **Sign-ins** stay in the proxy's directory (`<home>/pool/auths`, 0700). Nothing here reads
//!   them.

pub mod front;

use agent_proto::{PoolAccountSettings, PoolAccountState, PoolHealth, PoolSettings, PoolStrategy, PoolWindow, pool_limits};
use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use zeroize::Zeroizing;

/// The `agent.db` setting the pool is kept under.
pub const SETTING: &str = "pool";

/// The largest answer read from the proxy.
const MAX_ANSWER: usize = 4 << 20;

/// What the daemon keeps about the pool (`agent.db`, 0600): the management key, the client keys
/// it handed out, and each account's switch and cap. `Debug` prints none of the keys.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Stored {
    pub management_key: Zeroizing<String>,
    #[serde(default)]
    pub settings: PoolSettings,
    /// Client id (a bot home's machine id) → its key.
    #[serde(default)]
    pub clients: BTreeMap<String, Zeroizing<String>>,
    /// The proxy's credential name → its member's switch and cap.
    #[serde(default)]
    pub accounts: BTreeMap<String, Hold>,
}

impl std::fmt::Debug for Stored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stored").field("settings", &self.settings).field("clients", &self.clients.keys().collect::<Vec<_>>()).field("accounts", &self.accounts).finish_non_exhaustive()
    }
}

/// One account's switch and cap, and whether the cap holds it off now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub enabled: bool,
    pub cap_percent: u8,
    /// Off at its cap until then (unix seconds; unset with `capped`: until the provider reports
    /// less).
    #[serde(default)]
    pub capped_until: Option<i64>,
    #[serde(default)]
    pub capped: bool,
}

impl Default for Hold {
    fn default() -> Self {
        Hold { enabled: true, cap_percent: pool_limits::CAP_PERCENT, capped_until: None, capped: false }
    }
}

impl Hold {
    pub fn set(&mut self, s: &PoolAccountSettings) {
        self.enabled = s.enabled;
        self.cap_percent = s.cap_percent;
    }
}

/// A new random key (hex), for management and for clients.
pub fn new_key(prefix: &str) -> Zeroizing<String> {
    Zeroizing::new(format!("{prefix}{}", hex::encode(rand::random::<[u8; 32]>())))
}

fn strategy_name(s: PoolStrategy) -> &'static str {
    match s {
        PoolStrategy::RoundRobin => "round-robin",
        PoolStrategy::FillFirst => "fill-first",
        PoolStrategy::Weighted => "weighted-round-robin",
    }
}

/// The proxy's config (CLIProxyAPI v8's layout). Fixed but for the strategy and the client keys.
pub fn config_yaml(listen: Option<&str>, port: u16, dir: &Path, stored: &Stored) -> anyhow::Result<String> {
    let keys: Vec<&str> = stored.clients.values().map(|k| k.as_str()).collect();
    let config = serde_json::json!({
        "config-version": 8,
        // Loopback unless the host names the org's private network (`[pool] listen`).
        "server": { "host": listen.unwrap_or("127.0.0.1"), "port": port },
        "management": {
            "allow-remote": false,
            "secret-key": stored.management_key.as_str(),
            "disable-control-panel": true,
        },
        "access": { "api-keys": keys },
        "routing": {
            "strategy": strategy_name(stored.settings.strategy),
            "session-affinity": true,
            "session-affinity-rebind-on": "quota",
        },
        // The clients are the real CLIs: the proxy never presents one client as another.
        "upstream": {
            "claude": { "disable-claude-cloak-mode": true },
            "codex": { "disable-codex-cloaking": true },
        },
        "observability": {
            "logs": { "request-log": false },
            "usage": { "usage-statistics-enabled": true },
        },
        "oauth": { "auth-dir": dir.join("auths").to_str().context("the data directory is not UTF-8")? },
        "plugins": { "enabled": false },
    });
    Ok(serde_yaml_ng::to_string(&config)?)
}

/// Every call the daemon makes to the proxy's management API, and nothing else.
pub enum Call<'a> {
    /// `GET /credentials`: the accounts' summaries.
    Credentials,
    /// `PATCH /credentials/status`: an account on or off.
    CredentialStatus { name: &'a str, disabled: bool },
    /// `PATCH /credentials/fields`: an account's order.
    CredentialOrder { name: &'a str, priority: i32, weight: u32 },
    /// `DELETE /credentials?name=`: delete one account's sign-in.
    CredentialDelete { name: &'a str },
    /// `GET /oauth/auth-url?provider=`.
    SigninStart { provider: &'a str },
    /// `POST /oauth/callback`.
    SigninFinish { state: &'a str, redirect_url: &'a str },
    /// `GET /oauth/status?state=`.
    SigninStatus { state: &'a str },
    /// `DELETE /oauth/session?state=`.
    SigninCancel { state: &'a str },
    /// `PUT /config/access/api-keys`: the client keys, whole.
    ClientKeys { keys: Vec<&'a str> },
    /// `PUT /config/routing/strategy`.
    Strategy { strategy: PoolStrategy },
    /// `POST /routing/cooldown/reset`.
    CooldownReset,
}

impl Call<'_> {
    fn request(&self) -> (reqwest::Method, &'static str, Vec<(&'static str, &str)>, Option<serde_json::Value>) {
        use reqwest::Method as M;
        use serde_json::json;
        match self {
            Call::Credentials => (M::GET, "/credentials", vec![], None),
            Call::CredentialStatus { name, disabled } => (M::PATCH, "/credentials/status", vec![], Some(json!({ "name": name, "disabled": disabled }))),
            Call::CredentialOrder { name, priority, weight } => (M::PATCH, "/credentials/fields", vec![], Some(json!({ "name": name, "priority": priority, "weight": weight }))),
            Call::CredentialDelete { name } => (M::DELETE, "/credentials", vec![("name", name)], None),
            Call::SigninStart { provider } => (M::GET, "/oauth/auth-url", vec![("provider", provider)], None),
            Call::SigninFinish { state, redirect_url } => (M::POST, "/oauth/callback", vec![], Some(json!({ "state": state, "redirect_url": redirect_url }))),
            Call::SigninStatus { state } => (M::GET, "/oauth/status", vec![("state", state)], None),
            Call::SigninCancel { state } => (M::DELETE, "/oauth/session", vec![("state", state)], None),
            Call::ClientKeys { keys } => (M::PUT, "/config/access/api-keys", vec![], Some(json!(keys))),
            Call::Strategy { strategy } => (M::PUT, "/config/routing/strategy", vec![], Some(json!(strategy_name(*strategy)))),
            Call::CooldownReset => (M::POST, "/routing/cooldown/reset", vec![], Some(json!({}))),
        }
    }
}

/// The proxy's management API on loopback, with the management key.
pub struct Management {
    port: u16,
    key: Zeroizing<String>,
    /// The proxy process the daemon started (its pid), the only listener the key goes to where
    /// agents run as their own user.
    proxy: Option<u32>,
}

/// How long a management call may take, connecting included.
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

impl Management {
    pub fn new(port: u16, key: Zeroizing<String>, proxy: Option<u32>) -> anyhow::Result<Management> {
        Ok(Management { port, key, proxy })
    }

    /// Makes `call`, and reads its answer (at most [`MAX_ANSWER`] bytes) as `T`. An error says the
    /// call and the status, never what the proxy answered.
    pub async fn call<T: serde::de::DeserializeOwned>(&self, call: Call<'_>) -> anyhow::Result<T> {
        let (method, path, query, body) = call.request();
        let (status, bytes) = tokio::time::timeout(CALL_TIMEOUT, self.send(&method, path, &query, body))
            .await
            .map_err(|_| anyhow::anyhow!("the pool's proxy doesn't answer ({method} {path})"))??;
        if !status.is_success() {
            bail!("the pool's proxy refused {method} {path} ({})", status.as_u16());
        }
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return serde_json::from_value(serde_json::Value::Null).map_err(|_| anyhow::anyhow!("the pool's proxy answered nothing ({method} {path})"));
        }
        serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("the pool's proxy answered something roll doesn't read ({method} {path})"))
    }

    async fn send(&self, method: &reqwest::Method, path: &str, query: &[(&str, &str)], body: Option<serde_json::Value>) -> anyhow::Result<(hyper::StatusCode, Vec<u8>)> {
        use http_body_util::BodyExt;
        let mut url = reqwest::Url::parse(&format!("http://127.0.0.1:{}/v8/management{path}", self.port))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter());
        }
        let target = match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => url.path().to_string(),
        };
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", self.port)).await.map_err(|_| anyhow::anyhow!("the pool's proxy doesn't answer ({method} {path})"))?;
        check_listener(&stream, self.proxy).await?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await.map_err(|_| anyhow::anyhow!("the pool's proxy doesn't answer ({method} {path})"))?;
        let conn = tokio::spawn(conn);
        let mut req = hyper::Request::builder()
            .method(method.clone())
            .uri(target)
            .header(hyper::header::HOST, format!("127.0.0.1:{}", self.port))
            .header(hyper::header::AUTHORIZATION, format!("Bearer {}", self.key.as_str()));
        let body = match body {
            Some(b) => {
                req = req.header(hyper::header::CONTENT_TYPE, "application/json");
                serde_json::to_vec(&b)?
            }
            None => Vec::new(),
        };
        let resp = sender.send_request(req.body(http_body_util::Full::new(hyper::body::Bytes::from(body)))?).await;
        let resp = resp.map_err(|_| anyhow::anyhow!("the pool's proxy doesn't answer ({method} {path})"))?;
        let status = resp.status();
        let mut body = resp.into_body();
        let mut bytes = Vec::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|_| anyhow::anyhow!("the pool's proxy stopped answering ({method} {path})"))?;
            if let Some(chunk) = frame.data_ref() {
                if bytes.len() + chunk.len() > MAX_ANSWER {
                    bail!("the pool's proxy answered too much ({method} {path})");
                }
                bytes.extend_from_slice(chunk);
            }
        }
        conn.abort();
        Ok((status, bytes))
    }
}

/// Where agents run as a user of their own: the socket that accepted `stream` on the proxy's side
/// is the daemon's user's, or nothing is sent over it (the module's "Who gets the key").
async fn check_listener(stream: &tokio::net::TcpStream, proxy: Option<u32>) -> anyhow::Result<()> {
    if crate::user::agent().is_none() {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        let (ours, theirs) = (stream.local_addr()?, stream.peer_addr()?);
        let refused = || anyhow::anyhow!("something other than the pool's proxy listens on its port {}: roll didn't send it the management key", theirs.port());
        let proxy = proxy.ok_or_else(refused)?;
        // SAFETY: a plain getter.
        let me = unsafe { libc::geteuid() };
        // The proxy's side may still be finishing the handshake: it shows up within moments.
        let mut accepted = false;
        for _ in 0..50 {
            match sockets::owner(ours, theirs) {
                Some(uid) => {
                    accepted = uid == me;
                    break;
                }
                None => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
            }
        }
        // Every listener that could have taken the connection is the proxy's own.
        let listening = sockets::listening(theirs);
        let held = sockets::of_process(proxy);
        if !accepted || listening.is_empty() || !listening.iter().all(|i| held.contains(i)) {
            return Err(refused());
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (stream, proxy);
        bail!("the pool's proxy can't be told apart from another listener here")
    }
}

/// The kernel's table of TCP sockets (`/proc/net/tcp`, `tcp6`).
#[cfg(target_os = "linux")]
pub(crate) mod sockets {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    /// The user that owns the server's side of the connection `client` → `server` (the socket
    /// that accepted it), if the kernel lists it.
    pub(crate) fn owner(client: SocketAddr, server: SocketAddr) -> Option<u32> {
        ["/proc/net/tcp", "/proc/net/tcp6"].into_iter().find_map(|f| std::fs::read_to_string(f).ok().and_then(|t| find(&t, server, client)))
    }

    /// The inodes of the sockets listening where `server` is: on its address or every address,
    /// its port.
    pub(crate) fn listening(server: SocketAddr) -> Vec<u64> {
        ["/proc/net/tcp", "/proc/net/tcp6"].into_iter().filter_map(|f| std::fs::read_to_string(f).ok()).flat_map(|t| listeners(&t, server)).collect()
    }

    /// In one table's text: the inodes of the listening rows (`0A`) [`listening`] means.
    pub(crate) fn listeners(table: &str, server: SocketAddr) -> Vec<u64> {
        table
            .lines()
            .skip(1)
            .filter_map(|line| {
                let cols: Vec<&str> = line.split_whitespace().collect();
                let local = parse(cols.get(1)?)?;
                let on = local.port() == server.port() && (local.ip().is_unspecified() || same(local, server));
                (on && *cols.get(3)? == "0A").then(|| cols.get(9)?.parse().ok()).flatten()
            })
            .collect()
    }

    /// The inodes of the sockets process `pid` holds open (`/proc/<pid>/fd`, `socket:[N]`).
    pub(crate) fn of_process(pid: u32) -> std::collections::HashSet<u64> {
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { return Default::default() };
        fds.flatten()
            .filter_map(|e| std::fs::read_link(e.path()).ok())
            .filter_map(|l| l.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok())
            .collect()
    }

    /// In one table's text: the uid of the row for `local` ↔ `remote`.
    pub(crate) fn find(table: &str, local: SocketAddr, remote: SocketAddr) -> Option<u32> {
        table.lines().skip(1).find_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let (l, r, uid) = (parse(cols.get(1)?)?, parse(cols.get(2)?)?, cols.get(7)?.parse().ok()?);
            (same(l, local) && same(r, remote)).then_some(uid)
        })
    }

    fn same(a: SocketAddr, b: SocketAddr) -> bool {
        let plain = |ip: IpAddr| match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            v4 => v4,
        };
        a.port() == b.port() && plain(a.ip()) == plain(b.ip())
    }

    /// `0100007F:1F90`: the address as the kernel's words in this machine's byte order, the port
    /// as a number.
    pub(crate) fn parse(s: &str) -> Option<SocketAddr> {
        let (ip, port) = s.split_once(':')?;
        let port = u16::from_str_radix(port, 16).ok()?;
        let word = |w: &str| u32::from_str_radix(w, 16).ok().map(u32::to_ne_bytes);
        let ip = match ip.len() {
            8 => IpAddr::V4(Ipv4Addr::from(word(ip)?)),
            32 => {
                let mut b = [0u8; 16];
                for i in 0..4 {
                    b[i * 4..i * 4 + 4].copy_from_slice(&word(&ip[i * 8..i * 8 + 8])?);
                }
                IpAddr::V6(Ipv6Addr::from(b))
            }
            _ => return None,
        };
        Some(SocketAddr::new(ip, port))
    }
}

/// `GET /credentials`'s answer: only the listed fields are read.
#[derive(Debug, Default, Deserialize)]
pub struct Credentials {
    #[serde(default)]
    pub files: Vec<Credential>,
}

/// One account's summary, as far as roll reads it.
#[derive(Debug, Default, Deserialize)]
pub struct Credential {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub unavailable: bool,
    #[serde(default)]
    pub requires_sign_in: bool,
    #[serde(default)]
    pub recovery_stage: Option<String>,
    #[serde(default)]
    pub quota: Option<Quota>,
    #[serde(default)]
    pub success: Option<u64>,
    #[serde(default)]
    pub failed: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
pub struct Quota {
    /// The rate-limit headers the proxy saw in the provider's own answers.
    #[serde(default)]
    pub signals: BTreeMap<String, String>,
}

impl Credential {
    pub fn provider(&self) -> String {
        self.provider.clone().or_else(|| self.kind.clone()).unwrap_or_else(|| "unknown".into())
    }

    /// The usage windows its provider reported, those whose reset has passed left out (they count
    /// for nothing).
    pub fn windows(&self, now: i64) -> Vec<PoolWindow> {
        let Some(q) = &self.quota else { return Vec::new() };
        let signals: BTreeMap<String, &str> = q.signals.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.trim())).collect();
        let num = |k: &str| signals.get(k).and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite());
        let mut out = Vec::new();
        for key in signals.keys() {
            // Claude: `Anthropic-Ratelimit-Unified-<w>-Utilization` (a fraction), `…-Reset` (unix s).
            if let Some(w) = key.strip_prefix("anthropic-ratelimit-unified-").and_then(|r| r.strip_suffix("-utilization")) {
                let Some(u) = num(key) else { continue };
                let resets_at = num(&format!("anthropic-ratelimit-unified-{w}-reset")).map(|r| r as i64);
                out.push(PoolWindow { id: w.to_string(), used_percent: (u * 100.0).round().clamp(0.0, 100.0) as u8, resets_at });
            }
            // Codex: `X-Codex-<w>-Used-Percent`, `…-Reset-At` (unix s) or `…-Reset-After-Seconds`.
            if let Some(w) = key.strip_prefix("x-codex-").and_then(|r| r.strip_suffix("-used-percent")) {
                let Some(u) = num(key) else { continue };
                let resets_at = num(&format!("x-codex-{w}-reset-at")).map(|r| r as i64).or_else(|| num(&format!("x-codex-{w}-reset-after-seconds")).map(|s| now + s as i64));
                out.push(PoolWindow { id: w.to_string(), used_percent: u.round().clamp(0.0, 100.0) as u8, resets_at });
            }
        }
        out.retain(|w| w.resets_at.is_none_or(|r| r > now));
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Whether `hold`'s cap holds it off now, and until when.
    pub fn over_cap(&self, hold: &Hold, now: i64) -> Option<Option<i64>> {
        let over: Vec<PoolWindow> = self.windows(now).into_iter().filter(|w| w.used_percent >= hold.cap_percent).collect();
        if over.is_empty() { None } else { Some(over.iter().filter_map(|w| w.resets_at).max()) }
    }

    /// Its health, with `hold` (its member's switch and cap) applied.
    pub fn health(&self, hold: &Hold, now: i64) -> PoolHealth {
        let windows = self.windows(now);
        let state = if !hold.enabled {
            PoolAccountState::Off
        } else if hold.capped {
            PoolAccountState::Capped
        } else if self.requires_sign_in {
            PoolAccountState::SignedOut
        } else if self.unavailable || self.recovery_stage.as_deref() == Some("quota_blocked") || windows.iter().any(|w| w.used_percent >= 100) {
            PoolAccountState::Limited
        } else if self.disabled {
            PoolAccountState::Off
        } else if windows.is_empty() {
            PoolAccountState::Unknown
        } else {
            PoolAccountState::Ready
        };
        PoolHealth { state, windows, recovery_stage: self.recovery_stage.clone().filter(|s| s.len() <= 64), checked_at: Some(now) }
    }
}

/// `GET /oauth/auth-url`'s answer.
#[derive(Debug, Deserialize)]
pub struct AuthUrl {
    pub url: String,
    pub state: String,
}

/// `GET /oauth/status`'s answer.
#[derive(Debug, Deserialize)]
pub struct AuthStatus {
    pub status: String,
    #[serde(default)]
    pub auth_id: Option<String>,
}

/// Whatever an answer was, read as nothing.
pub use serde::de::IgnoredAny as Ignored;

/// Whether the binary at `path` has the SHA-256 `want` (hex).
pub fn digest_matches(path: &Path, want: &str) -> anyhow::Result<bool> {
    use roll_crypto::sha2::Digest;
    let mut file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hash = roll_crypto::sha2::Sha256::new();
    std::io::copy(&mut file, &mut hash)?;
    Ok(hex::encode(hash.finalize()) == want)
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use super::*;

    /// A row of `/proc/net/tcp` and `tcp6` as the kernel writes it (a little-endian machine's): the
    /// server's side of a connection, not the client's own.
    #[cfg(all(target_os = "linux", target_endian = "little"))]
    #[test]
    fn the_kernels_socket_table_is_read_by_both_ends() {
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1F90 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1001        0 4242 1 0 20 4 30 10 -1
   1: 0100007F:D431 0100007F:1F90 01 00000000:00000000 00:00000000 00000000  1000        0 4243 1 0 20 4 30 10 -1
";
        let (client, server) = ("127.0.0.1:54321".parse().unwrap(), "127.0.0.1:8080".parse().unwrap());
        assert_eq!(sockets::find(tcp, server, client), Some(1001));
        assert_eq!(sockets::find(tcp, client, server), Some(1000));
        let tcp6 = "  sl  local_address                         remote_address                        st
   0: 0000000000000000FFFF00000100007F:1F90 0000000000000000FFFF00000100007F:D431 01 00000000:00000000 00:00000000 00000000  1001 0 7
";
        assert_eq!(sockets::find(tcp6, server, client), Some(1001), "a dual-stack listener's IPv4 connection");
        assert_eq!(sockets::find(tcp6, server, "127.0.0.1:1".parse().unwrap()), None);
        // Listening where the server is: its address or every address, its port; not another
        // address's listener on the same port.
        let listen = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 11 1 0 20 4 30 10 -1
   1: 00000000:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 12 1 0 20 4 30 10 -1
   2: 0500000A:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 13 1 0 20 4 30 10 -1
   3: 0100007F:1F91 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 14 1 0 20 4 30 10 -1
   4: 0100007F:1F90 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1001        0 15 1 0 20 4 30 10 -1
";
        assert_eq!(sockets::listeners(listen, server), [11, 12]);
    }
}
