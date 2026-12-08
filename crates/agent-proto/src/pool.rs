//! An org's pool (docs/code/bots.md §6.3): one CLIProxyAPI instance on the org's own host, holding
//! its members' sign-ins and answering the org's bots' requests.
//!
//! - The host's daemon runs it and manages it through the fixed `pool.*` commands, each mapped onto
//!   one of the proxy's management endpoints. Nothing else of the proxy is reachable through roll.
//! - Sign-ins stay inside the proxy on that host. No command carries one out: the pasted sign-in
//!   address arrives sealed to the host daemon ([`signin_context`]) and is opened only there.
//! - A bot home reaches the pool with a client key the host's daemon mints, sealed straight to that
//!   home ([`client_context`]); the relay only passes the box on, per turn (`bot.start`'s `pool`).
//! - What the daemon reports ([`PoolStatus`]) is only what it lists in its own types: the proxy's
//!   other fields are dropped as they're read.

use crate::SealedSecret;
use serde::{Deserialize, Serialize};

/// The limits the `pool.*` commands are held to.
pub mod pool_limits {
    /// Accounts in one pool.
    pub const ACCOUNTS: usize = 64;
    /// Client keys (one per bot home).
    pub const CLIENTS: usize = 256;
    /// An account's or client's id, a sign-in's state.
    pub const ID: usize = 256;
    /// A sign-in lives this long (seconds), as the proxy's own OAuth sessions do.
    pub const SIGNIN_TTL_S: i64 = 300;
    /// The providers a member can add an account of.
    pub const PROVIDERS: &[&str] = &["claude", "codex", "antigravity"];
    /// A member's cap, by default (percent of each window).
    pub const CAP_PERCENT: u8 = 50;
}

/// The associated data the pasted sign-in address is sealed with (in the browser, to the pool
/// host's `seal_key`), so the box opens only on that host and only as that sign-in.
pub fn signin_context(signin: &str) -> String {
    format!("roll-pool-signin:{signin}")
}

/// The associated data a pool client key is sealed with (by the pool's host, to the bot home that
/// uses it), so it opens only on that home and never as an endpoint's key.
pub fn client_context(client: &str) -> String {
    format!("roll-pool-client:{client}")
}

/// How the proxy picks an account per request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolStrategy {
    #[default]
    RoundRobin,
    FillFirst,
    Weighted,
}

impl PoolStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            PoolStrategy::RoundRobin => "round_robin",
            PoolStrategy::FillFirst => "fill_first",
            PoolStrategy::Weighted => "weighted",
        }
    }

    pub fn parse(s: &str) -> Option<PoolStrategy> {
        match s {
            "round_robin" => Some(PoolStrategy::RoundRobin),
            "fill_first" => Some(PoolStrategy::FillFirst),
            "weighted" => Some(PoolStrategy::Weighted),
            _ => None,
        }
    }
}

/// What `pool.setup` and `pool.settings` set: the only part of the proxy's config roll changes
/// after setup.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolSettings {
    #[serde(default)]
    pub strategy: PoolStrategy,
}

/// One account's settings, as the relay keeps them (`pool.account.set`): the member's switch and
/// cap, the admin's order. The daemon keeps the switch and the cap to hold the cap itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolAccountSettings {
    pub enabled: bool,
    pub priority: i32,
    pub weight: u32,
    /// 1 to 100.
    pub cap_percent: u8,
}

impl PoolAccountSettings {
    pub fn check(&self) -> Result<(), String> {
        if !(1..=100).contains(&self.cap_percent) {
            return Err("a cap is 1 to 100 percent".into());
        }
        if !(1..=1000).contains(&self.weight) {
            return Err("a weight is 1 to 1000".into());
        }
        if !(-1000..=1000).contains(&self.priority) {
            return Err("a priority is -1000 to 1000".into());
        }
        Ok(())
    }
}

/// An account's health (§6.3 "Health").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolAccountState {
    Ready,
    /// The provider limited it (a cooldown, a quota error).
    Limited,
    /// At its member's cap until the window resets.
    Capped,
    SignedOut,
    /// Turned off by its member (or an admin).
    Off,
    /// The provider reports no usage, so roll can't tell.
    #[default]
    Unknown,
}

impl PoolAccountState {
    /// Serves requests: ready, or one whose usage roll can't read.
    pub fn serves(self) -> bool {
        matches!(self, PoolAccountState::Ready | PoolAccountState::Unknown)
    }
}

/// A usage window the provider reported in its responses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolWindow {
    /// `5h`, `7d`, `primary`, `secondary`.
    pub id: String,
    pub used_percent: u8,
    /// Unix seconds.
    #[serde(default)]
    pub resets_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolHealth {
    pub state: PoolAccountState,
    #[serde(default)]
    pub windows: Vec<PoolWindow>,
    #[serde(default)]
    pub recovery_stage: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub checked_at: Option<i64>,
}

/// One account in the proxy, as `pool.status` reports it: no sign-in, no email, no token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolAccountInfo {
    /// The proxy's credential name (`pool_accounts.proxy_name`).
    pub name: String,
    pub provider: String,
    pub health: PoolHealth,
    /// Requests the proxy counted for it, when reported.
    #[serde(default)]
    pub requests: Option<u64>,
}

/// `pool.status`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolStatus {
    /// The proxy answers.
    pub running: bool,
    /// The proxy release the host runs (its `[pool] version`).
    pub version: String,
    /// How the org's other machines reach the pool (the host's `[pool] url`); unset: only this
    /// machine (loopback).
    #[serde(default)]
    pub url: Option<String>,
    /// The loopback address on the host itself.
    pub local_url: String,
    pub accounts: Vec<PoolAccountInfo>,
    /// The client ids with a key.
    pub clients: Vec<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// `pool.signin.start`'s answer: the provider's sign-in link and the proxy's session state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolSigninStarted {
    pub url: String,
    pub state: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolSigninState {
    Wait,
    Ok,
    Error,
}

/// `pool.signin.status`'s answer: the account it made once it's `ok`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolSigninStatus {
    pub state: PoolSigninState,
    #[serde(default)]
    pub error: Option<String>,
    /// The proxy's credential name of the account it made or renewed.
    #[serde(default)]
    pub account: Option<String>,
}

/// `pool.client`'s answer: the client key sealed to the home that asked ([`client_context`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolClientKey {
    pub client: String,
    pub sealed: SealedSecret,
    /// The host's [`PoolStatus::url`] and [`PoolStatus::local_url`], so the relay picks the one
    /// the home can reach.
    #[serde(default)]
    pub url: Option<String>,
    pub local_url: String,
}

/// `bot.start`'s pool: the turn's provider goes through it, with the client key sealed to this
/// home. `Debug` never prints the box.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotPool {
    pub base_url: String,
    pub client: String,
    pub sealed: SealedSecret,
}

impl std::fmt::Debug for BotPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotPool").field("base_url", &self.base_url).field("client", &self.client).finish_non_exhaustive()
    }
}

/// An id the commands take (an account's, a client's, a sign-in's state): printable, no spaces.
pub fn check_id(what: &str, id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > pool_limits::ID || !id.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(format!("{what} isn't a valid id"));
    }
    Ok(())
}
