//! The daemon's data directory and config file.
//!
//! The data directory is `$ROLL_AGENT_HOME`, else `~/.local/share/roll/agent`. It holds
//! `agent.db` (the entity store), `worktrees/<project>/<thread>` and `config.toml`:
//!
//! ```toml
//! [providers.claude]
//! binary = "/opt/claude/bin/claude"     # optional; found on PATH otherwise
//! env = { ANTHROPIC_BASE_URL = "https://…" }
//!
//! [providers.codex]
//! args = []
//!
//! [providers.opencode]                   # OpenCode 2 (`opencode serve`); 1.x runs as `acp:opencode`
//! binary = "/opt/opencode/bin/opencode"
//!
//! [providers.pi]                         # Pi (`pi --mode rpc`); args are Pi's launch arguments
//! args = ["--provider", "openrouter", "--model", "deepseek/deepseek-v4-flash"]
//!
//! [providers.muse]                       # Muse Code (`muse serve`); signs in with `muse login`
//! binary = "/opt/muse/bin/muse"
//!
//! [[acp]]                                # an ACP agent, provider id `acp:gemini`
//! name = "gemini"
//! binary = "gemini"
//! args = ["--experimental-acp"]
//! env = { GEMINI_API_KEY = "…" }
//!
//! [delegation]                           # roll's orchestrator MCP (docs/code/agents.md)
//! max_depth = 3                          # subagents of subagents, at most this deep
//! max_children = 6                       # unfinished delegated tasks per thread
//!
//! [code]                                 # roll code repos cloned as projects
//! clone_dir = "~/src"                    # where they go (default ~/roll)
//!
//! [projects]                             # auto-pull (docs/code/agents.md, "Project settings")
//! pull_every = 60                        # seconds between fetches; 0 never
//!
//! [seal]                                 # the key roll seals endpoint keys to (docs/code/agents.md, "Endpoints")
//! p256 = true                            # a P-256 key (roll-seal-v2-p256), which a FIPS build of rolld needs; X25519 otherwise
//!
//! [pool]                                 # host an org's pool (docs/code/bots.md §6.3); roll's sandbox
//! proxy = "/opt/cpa/cli-proxy-api"       # image names its own in $ROLL_AGENT_POOL's file instead
//! sha256 = "…"                           # the binary's, checked before every start
//!
//! [registry]                             # the ACP registry (docs/code/agents.md, "The ACP registry")
//! url = "https://…/registry.json"        # another copy of it; the official one when unset
//! ```

use crate::provider::ProviderConfig;
use agent_proto::ProviderId;
use anyhow::Context;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct Config {
    /// The data directory.
    pub home: PathBuf,
    /// `[providers.<id>]`, keyed by provider id (`codex`, `claude`, `opencode`, `muse`).
    pub providers: BTreeMap<String, ProviderConfig>,
    /// `[[acp]]`: ACP agents, in file order.
    pub acp: Vec<AcpAgent>,
    pub delegation: Delegation,
    /// `[code] clone_dir`: where roll code repos are cloned as projects (`None`: `~/roll`).
    pub clone_dir: Option<PathBuf>,
    /// From the machine login. Git may be served on a different host.
    pub code_api: Option<String>,
    /// From the machine login too: this machine's id, when its disk started as a copy of another
    /// machine's ([`crate::copied`]).
    pub copy: Option<String>,
    /// `[projects] pull_every`; read it through [`Config::pull_every`].
    pub pull_every: Option<std::time::Duration>,
    /// `[registry] url`: where the ACP registry's index is fetched from (`None`: the official
    /// one, [`crate::registry::DEFAULT_URL`]).
    pub registry_url: Option<String>,
    /// `[pool]`: this machine can host an org's pool (docs/code/bots.md §6.3). Unset: it can't.
    pub pool: Option<PoolHost>,
    /// `[seal] p256`: the daemon's seal key is P-256 (`roll-seal-v2-p256`), so a FIPS build of
    /// rolld (which never seals to X25519) can seal to it. Unset: X25519.
    pub seal_p256: bool,
}

/// `[pool]`: the CLIProxyAPI release this machine runs for an org's pool. roll never downloads
/// or builds it: the machine's image (or its operator) puts the binary here, and `sha256`
/// pins it (checked before every start).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolHost {
    /// The proxy's binary.
    pub proxy: PathBuf,
    /// Its SHA-256, hex; unset: not checked.
    pub sha256: Option<String>,
    /// The release, as the pool's page shows it.
    pub version: String,
    /// The port it listens on.
    pub port: u16,
    /// The address it listens on besides loopback (`0.0.0.0`, the org's private network's);
    /// unset: loopback only.
    pub listen: Option<String>,
    /// How the org's other machines reach it (`http://10.0.0.5:8317`); unset: only this one.
    pub url: Option<String>,
}

/// `[delegation]`: limits on what agents may delegate through roll's orchestrator MCP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delegation {
    /// How deep subagents may nest: a thread the user started is depth 0, its subagents 1, …
    pub max_depth: u32,
    /// How many unfinished delegated tasks one thread may have at once.
    pub max_children: u32,
}

impl Default for Delegation {
    fn default() -> Self {
        Delegation { max_depth: 3, max_children: 6 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpAgent {
    pub name: String,
    pub config: ProviderConfig,
}

impl AcpAgent {
    pub fn provider_id(&self) -> ProviderId {
        ProviderId(format!("acp:{}", self.name))
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    providers: BTreeMap<String, RawProvider>,
    #[serde(default)]
    acp: Vec<RawAcp>,
    #[serde(default)]
    delegation: RawDelegation,
    #[serde(default)]
    code: RawCode,
    #[serde(default)]
    projects: RawProjects,
    #[serde(default)]
    registry: RawRegistry,
    pool: Option<RawPool>,
    #[serde(default)]
    seal: RawSeal,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawSeal {
    #[serde(default)]
    p256: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPool {
    proxy: String,
    sha256: Option<String>,
    version: Option<String>,
    port: Option<u16>,
    listen: Option<String>,
    url: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawRegistry {
    url: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawProjects {
    pull_every: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawCode {
    clone_dir: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawDelegation {
    max_depth: Option<u32>,
    max_children: Option<u32>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawProvider {
    binary: Option<PathBuf>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAcp {
    name: String,
    binary: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

impl From<RawProvider> for ProviderConfig {
    fn from(raw: RawProvider) -> Self {
        ProviderConfig { binary: raw.binary, args: raw.args, env: raw.env.into_iter().collect(), ..Default::default() }
    }
}

/// `$ROLL_AGENT_HOME`, else `~/.local/share/roll/agent`.
pub fn default_home() -> anyhow::Result<PathBuf> {
    if let Some(home) = std::env::var_os("ROLL_AGENT_HOME").filter(|h| !h.is_empty()) {
        return Ok(PathBuf::from(home));
    }
    // The daemon's own home, never the agent user's ([`crate::user`]).
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from).context("no home directory (set ROLL_AGENT_HOME)")?;
    Ok(home.join(".local/share/roll/agent"))
}

/// The home agents see: the agent user's on roll's sandboxes ([`crate::user`]), else `$HOME`.
pub fn user_home() -> Option<PathBuf> {
    crate::user::home()
}

impl Config {
    /// The config in the default data directory, with the image's `[pool]` when it names none
    /// ([`Config::with_image_pool`], `$ROLL_AGENT_POOL`).
    pub fn load() -> anyhow::Result<Config> {
        let config = Config::load_from(default_home()?)?;
        Ok(match std::env::var_os("ROLL_AGENT_POOL").filter(|p| !p.is_empty()) {
            Some(path) => config.with_image_pool(Path::new(&path)),
            None => config,
        })
    }

    /// `[pool]` from `path` (a TOML file of its own) when `config.toml` has none: roll's sandbox
    /// image carries a pinned CLIProxyAPI and names it there (`/etc/roll/pool.toml`, which
    /// `deploy/agent/Dockerfile` writes), since the
    /// data directory is on the sandbox's disk, where the image can't write. `config.toml`'s own
    /// `[pool]` wins. A file that can't be read or parsed leaves the machine without a pool, said
    /// in the log: the daemon still starts.
    pub fn with_image_pool(mut self, path: &Path) -> Config {
        if self.pool.is_some() {
            return self;
        }
        match std::fs::read_to_string(path).map_err(anyhow::Error::from).and_then(|text| Config::parse(&text)) {
            Ok(image) => self.pool = image.pool,
            Err(e) => tracing::warn!("{}: no pool from it: {e:#}", path.display()),
        }
        self
    }

    /// The config in `home` (an absent `config.toml` is the defaults).
    pub fn load_from(home: PathBuf) -> anyhow::Result<Config> {
        let path = home.join("config.toml");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let mut config = Config::parse(&text).with_context(|| format!("in {}", path.display()))?;
        config.home = home;
        Ok(config)
    }

    /// Parses a `config.toml` (`home` is left empty).
    pub fn parse(text: &str) -> anyhow::Result<Config> {
        let file: File = toml::from_str(text)?;
        let mut acp = Vec::new();
        for raw in file.acp {
            if raw.name.is_empty() || !raw.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                anyhow::bail!("acp agent name {:?} must be letters, digits, '-' or '_'", raw.name);
            }
            if acp.iter().any(|a: &AcpAgent| a.name == raw.name) {
                anyhow::bail!("acp agent {:?} is listed twice", raw.name);
            }
            acp.push(AcpAgent {
                name: raw.name,
                config: ProviderConfig {
                    binary: Some(raw.binary),
                    args: raw.args,
                    env: raw.env.into_iter().collect(),
                    ..Default::default()
                },
            });
        }
        let registry_url = file.registry.url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
        if let Some(u) = &registry_url
            && !reqwest::Url::parse(u).is_ok_and(|u| matches!(u.scheme(), "https" | "http"))
        {
            anyhow::bail!("[registry] url {u:?} must be an http(s) URL");
        }
        let pool = match file.pool {
            None => None,
            Some(p) => {
                let proxy = p.proxy.trim();
                if proxy.is_empty() {
                    anyhow::bail!("[pool] proxy must name the proxy's binary");
                }
                let sha256 = p.sha256.map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty());
                if let Some(h) = &sha256
                    && (h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()))
                {
                    anyhow::bail!("[pool] sha256 must be 64 hex digits");
                }
                let url = p.url.map(|u| u.trim().trim_end_matches('/').to_string()).filter(|u| !u.is_empty());
                if let Some(u) = &url
                    && !reqwest::Url::parse(u).is_ok_and(|u| matches!(u.scheme(), "https" | "http") && u.path() == "/" && u.query().is_none())
                {
                    anyhow::bail!("[pool] url {u:?} must be an http(s) URL with no path");
                }
                let listen = p.listen.map(|l| l.trim().to_string()).filter(|l| !l.is_empty());
                if let Some(l) = &listen
                    && l.parse::<std::net::IpAddr>().is_err()
                {
                    anyhow::bail!("[pool] listen {l:?} must be an IP address");
                }
                Some(PoolHost {
                    proxy: expand_tilde(proxy),
                    sha256,
                    version: p.version.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).unwrap_or_else(|| "unknown".into()),
                    port: p.port.filter(|p| *p != 0).unwrap_or(8317),
                    listen,
                    url,
                })
            }
        };
        Ok(Config {
            home: PathBuf::new(),
            providers: file.providers.into_iter().map(|(k, v)| (k, v.into())).collect(),
            acp,
            delegation: Delegation {
                max_depth: file.delegation.max_depth.unwrap_or(Delegation::default().max_depth),
                max_children: file.delegation.max_children.unwrap_or(Delegation::default().max_children),
            },
            code_api: None,
            copy: None,
            clone_dir: file.code.clone_dir.filter(|d| !d.trim().is_empty()).map(|d| expand_tilde(d.trim())),
            pull_every: file.projects.pull_every.map(std::time::Duration::from_secs),
            registry_url,
            pool,
            seal_p256: file.seal.p256,
        })
    }

    /// Where roll code repos are cloned: `[code] clone_dir`, else `~/roll`.
    pub fn clone_dir(&self) -> Option<PathBuf> {
        self.clone_dir.clone().or_else(|| user_home().map(|h| h.join("roll")))
    }

    /// The config for a provider id (`acp:<name>` looks in `[[acp]]`); defaults when unlisted.
    pub fn provider(&self, id: &ProviderId) -> ProviderConfig {
        if let Some(name) = id.as_str().strip_prefix("acp:") {
            return self.acp.iter().find(|a| a.name == name).map(|a| a.config.clone()).unwrap_or_default();
        }
        self.providers.get(id.as_str()).cloned().unwrap_or_default()
    }

    pub fn db_path(&self) -> PathBuf {
        self.home.join("agent.db")
    }

    /// Where the daemon keeps what agents work in and write (worktrees, the leads' folders): the
    /// data directory, or, when agents run as their own user ([`crate::user`]), the
    /// same place under that user's home, theirs to write, while the data directory stays the
    /// daemon's alone.
    pub fn work_dir(&self) -> PathBuf {
        match crate::user::agent() {
            Some(a) => a.home.join(".local/share/roll/agent"),
            None => self.home.clone(),
        }
    }

    /// What the daemon installs for agents to run (registry agents, Pi's extension): the data
    /// directory, or, when agents run as their own user, `agent-tools` beside it, the daemon's,
    /// which agents can read and run but not change.
    pub fn tools_dir(&self) -> PathBuf {
        match (crate::user::agent(), self.home.parent()) {
            (Some(_), Some(parent)) => parent.join("agent-tools"),
            _ => self.home.clone(),
        }
    }

    /// Where ACP agents from the registry are installed.
    pub fn acp_dir(&self) -> PathBuf {
        self.tools_dir().join("acp")
    }

    pub fn worktrees(&self) -> PathBuf {
        self.work_dir().join("worktrees")
    }

    pub fn worktree_path(&self, project: &str, thread: &str) -> PathBuf {
        self.worktrees().join(project).join(thread)
    }

    /// How often projects with auto-pull fetch their remote (`[projects] pull_every`, seconds;
    /// 60 by default, 0 never). roll code projects don't poll: the relay asks when they move.
    pub fn pull_every(&self) -> Option<std::time::Duration> {
        match self.pull_every {
            None => Some(std::time::Duration::from_secs(60)),
            Some(d) if d.is_zero() => None,
            Some(d) => Some(d),
        }
    }
}

/// `~` and `~/…` expanded against the user's home.
pub fn expand_tilde(path: &str) -> PathBuf {
    match (path.strip_prefix('~'), user_home()) {
        (Some(""), Some(home)) => home,
        (Some(rest), Some(home)) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => Path::new(path).to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_providers_and_acp_agents() {
        let config = Config::parse(
            r#"
            [providers.claude]
            binary = "/opt/claude"
            env = { ANTHROPIC_BASE_URL = "https://example.test" }

            [[acp]]
            name = "gemini"
            binary = "gemini"
            args = ["--experimental-acp"]
            "#,
        )
        .unwrap();
        let claude = config.provider(&ProviderId::claude());
        assert_eq!(claude.binary, Some(PathBuf::from("/opt/claude")));
        assert_eq!(claude.env, vec![("ANTHROPIC_BASE_URL".to_string(), "https://example.test".to_string())]);
        assert_eq!(config.provider(&ProviderId::codex()), ProviderConfig::default());
        let gemini = config.provider(&ProviderId("acp:gemini".into()));
        assert_eq!(gemini.args, vec!["--experimental-acp"]);
        assert_eq!(config.acp[0].provider_id().as_str(), "acp:gemini");
    }

    #[test]
    fn refuses_bad_acp_names_and_unknown_keys() {
        assert!(Config::parse("[[acp]]\nname = \"a b\"\nbinary = \"x\"").is_err());
        assert!(Config::parse("[[acp]]\nname = \"a\"\nbinary = \"x\"\n[[acp]]\nname = \"a\"\nbinary = \"y\"").is_err());
        assert!(Config::parse("colour = 1").is_err());
        assert!(Config::parse("").unwrap().providers.is_empty());
        assert!(Config::parse("[code]\ndir = \"x\"").is_err());
        assert_eq!(Config::parse("[code]\nclone_dir = \"/srv/src\"").unwrap().clone_dir, Some(PathBuf::from("/srv/src")));
        // Auto-pull looks every minute unless told otherwise; 0 turns it off.
        assert_eq!(Config::parse("").unwrap().pull_every(), Some(std::time::Duration::from_secs(60)));
        assert_eq!(Config::parse("[projects]\npull_every = 0").unwrap().pull_every(), None);
    }

    /// The sandbox image's `[pool]` file applies only when `config.toml` names no proxy itself.
    #[test]
    fn the_images_pool_applies_when_config_toml_has_none() {
        let dir = std::env::temp_dir().join(format!("roll-image-pool-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pool.toml");
        std::fs::write(&file, format!("[pool]\nproxy = '/usr/local/lib/cliproxyapi/cli-proxy-api'\nsha256 = '{}'\nversion = 'v8.1.4'\n", "a".repeat(64))).unwrap();
        let pool = Config::parse("").unwrap().with_image_pool(&file).pool.unwrap();
        assert_eq!((pool.proxy.to_str(), pool.version.as_str(), pool.port, pool.url.as_deref()), (Some("/usr/local/lib/cliproxyapi/cli-proxy-api"), "v8.1.4", 8317, None));
        let own = Config::parse("[pool]\nproxy = '/opt/cpa'\n").unwrap().with_image_pool(&file).pool.unwrap();
        assert_eq!(own.proxy, PathBuf::from("/opt/cpa"), "config.toml's own wins");
        assert!(Config::parse("").unwrap().with_image_pool(&dir.join("absent.toml")).pool.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
