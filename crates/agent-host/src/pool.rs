//! An org's pool on this machine (docs/code/bots.md §6.3, Appendix B): CLIProxyAPI run from the
//! binary `[pool] proxy` names, with the config roll writes, managed through [`Management`].
//!
//! - **The config** ([`config_yaml`]) is fixed: management on loopback only with a key this daemon
//!   made, no control panel, no request log, cloaking off (the clients are the real CLIs), session
//!   affinity on. Only the routing strategy, the client keys and accounts' order and switches
//!   change after setup, through the management API.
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
    base: String,
    key: Zeroizing<String>,
    http: reqwest::Client,
}

impl Management {
    pub fn new(port: u16, key: Zeroizing<String>) -> anyhow::Result<Management> {
        let http = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_secs(15)).build()?;
        Ok(Management { base: format!("http://127.0.0.1:{port}/v8/management"), key, http })
    }

    /// Makes `call`, and reads its answer (at most [`MAX_ANSWER`] bytes) as `T`. An error says the
    /// call and the status, never what the proxy answered.
    pub async fn call<T: serde::de::DeserializeOwned>(&self, call: Call<'_>) -> anyhow::Result<T> {
        let (method, path, query, body) = call.request();
        let mut url = reqwest::Url::parse(&format!("{}{path}", self.base))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter());
        }
        let mut req = self.http.request(method.clone(), url).bearer_auth(self.key.as_str());
        if let Some(b) = body {
            req = req.json(&b);
        }
        let mut resp = req.send().await.map_err(|_| anyhow::anyhow!("the pool's proxy doesn't answer ({method} {path})"))?;
        let status = resp.status();
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|_| anyhow::anyhow!("the pool's proxy stopped answering ({method} {path})"))? {
            if bytes.len() + chunk.len() > MAX_ANSWER {
                bail!("the pool's proxy answered too much ({method} {path})");
            }
            bytes.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            bail!("the pool's proxy refused {method} {path} ({})", status.as_u16());
        }
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return serde_json::from_value(serde_json::Value::Null).map_err(|_| anyhow::anyhow!("the pool's proxy answered nothing ({method} {path})"));
        }
        serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("the pool's proxy answered something roll doesn't read ({method} {path})"))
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
