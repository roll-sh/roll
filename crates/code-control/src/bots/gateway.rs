//! A bot's turn on its owner's model gateway (docs/code/bots.md §6.1, mode `gateway`;
//! docs/code/gateway.md): the turn's provider goes through the gateway with the bot's own client
//! key, so the gateway's accounts pay for it and its usage is the bot's ("who used what").
//!
//! - **Which gateway.** The bot's owner's: a person's bot runs on that person's, an org's on the
//!   org's. [`running`] is whether it has one now (`auto` means it, §3.1), read fresh every turn.
//! - **Its address, from the home.** The host's loopback on the host itself; the URL a member
//!   already reaches it by; one of the plan's URLs; otherwise a port roll's relay forwards to the
//!   host (`forward.listen`, target `gateway`, no endpoint), which `tunnel.rs` lets through for a
//!   home holding a bot's key ([`holds_key`]).
//! - **Its key.** One client per bot and home (`bot_gateway_keys`), named after the bot and made
//!   by it (`created_by` is the bot's id), minted by the host and sealed by it straight to the home
//!   (`roll-endpoint:roll-gateway`). The relay passes the box on once and never keeps it; the home
//!   keeps it, and later turns name the client alone. A home that no longer has it answers
//!   `NotFound`, and the next try issues another ([`forget_key`]). The relay keeps only the
//!   client's id, and the key's hash beside the gateway's others (`agent_gateway_keys`).
//! - **No account for the bot's provider:** the turn holds (`gateway_no_account`) until one is
//!   connected to the gateway; the dashboard draws the blocker that opens its Accounts.

use super::BotRow;
use crate::agents::store::{self as machines, MachineRow};
use crate::db::now;
use crate::{Code, Result};
use agent_proto::{
    AccountState, BotGateway, Command, ErrorCode, GatewayInfo, GatewayRun, KeyState, MachineId, Reply, SubscriptionProvider, TunnelTarget, UpstreamKind, tunnel_limits,
};
use code_sql::{OptionalExtension, params};
use std::time::Duration;

pub const SCHEMA: &str = r#"
-- A bot's client key on its owner's model gateway, one per home it runs on: only the client's id
-- (the home keeps the key, sealed to it; the gateway keeps its hash).
CREATE TABLE IF NOT EXISTS bot_gateway_keys (
    bot_id TEXT NOT NULL,
    machine_id TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    client_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (bot_id, machine_id)
);
"#;

/// The reason a turn holds when the gateway has nothing to serve the bot's provider.
pub(crate) const NO_ACCOUNT: &str = "gateway_no_account";

/// The owner's gateway, when it has one now: its host, and what the host last said of it.
pub(crate) struct Running {
    pub host: MachineRow,
    pub info: Option<GatewayInfo>,
}

/// Whether `owner_id` has a running model gateway now: a plan whose host is still the owner's,
/// and that host's gateway on (as it last said; a host that hasn't said is taken at its plan).
pub(crate) fn running(code: &Code, owner_id: &str) -> Option<Running> {
    let db = code.db.sql();
    let plan = crate::agents::gateway::plan(db, owner_id).ok()??;
    let host = machines::machine(db, &plan.host.0).ok()??;
    if host.revoked || host.owner_id != owner_id {
        return None;
    }
    let info = host.info.as_ref().and_then(|i| i.settings.as_ref()).and_then(|s| s.gateway.as_deref()).cloned();
    if info.as_ref().is_some_and(|g| !g.settings.enabled) {
        return None;
    }
    Some(Running { host, info })
}

/// The gateway's word for a bot's provider, and the upstream kinds that serve it with a key;
/// `None` for a provider the gateway's routes alone decide (nothing to tell here).
fn needs(provider: &str) -> Option<(SubscriptionProvider, &'static [UpstreamKind], &'static str)> {
    match provider {
        "claude" => Some((SubscriptionProvider::Claude, &[UpstreamKind::Anthropic, UpstreamKind::Bedrock, UpstreamKind::Vertex, UpstreamKind::AnthropicCompatible], "Claude")),
        "codex" => Some((SubscriptionProvider::Codex, &[UpstreamKind::Openai, UpstreamKind::AzureOpenai, UpstreamKind::OpenaiCompatible], "ChatGPT")),
        _ => None,
    }
}

/// The provider's name when the gateway has nothing to serve it: no account that isn't signed
/// out or paused, and no upstream of its kind with a key (or a compatible one, which may take
/// none). As the dashboard's `accountsNeeded` reads it.
pub(crate) fn missing_account(info: &GatewayInfo, provider: &str) -> Option<&'static str> {
    let (sub, kinds, name) = needs(provider)?;
    let account = info.accounts.iter().any(|a| a.provider == sub && !matches!(a.state, AccountState::SignedOut | AccountState::Paused));
    let keyed = |id: &str| info.keys.iter().any(|k| k.upstream == id && k.key != KeyState::None);
    let compatible = |k: UpstreamKind| matches!(k, UpstreamKind::AnthropicCompatible | UpstreamKind::OpenaiCompatible);
    let upstream = info.settings.upstreams.iter().any(|u| !u.disabled && kinds.contains(&u.kind) && (keyed(&u.id) || compatible(u.kind)));
    (!account && !upstream).then_some(name)
}

/// What a gateway turn does once its home is known.
pub(crate) enum OnGateway {
    Run(BotGateway),
    Hold { reason: &'static str, text: String, after: Duration },
}

fn hold(reason: &'static str, text: String, after: Duration) -> Result<OnGateway> {
    Ok(OnGateway::Hold { reason, text, after })
}

/// A home that holds a bot's key on its owner's gateway: its streams to the host are let through.
pub(crate) fn holds_key(db: &code_sql::Db, owner_id: &str, machine: &str) -> code_sql::Result<bool> {
    Ok(db.query_row("SELECT 1 FROM bot_gateway_keys WHERE owner_id = ? AND machine_id = ?", params![owner_id, machine], |_| Ok(())).optional()?.is_some())
}

/// The bot's key on `home` is gone there: the next try issues another.
pub(crate) fn forget_key(code: &Code, bot: &BotRow, home: &str) -> code_sql::Result<()> {
    code.db.sql().execute("DELETE FROM bot_gateway_keys WHERE bot_id = ? AND machine_id = ?", params![bot.id, home])?;
    Ok(())
}

/// A deleted bot's keys: revoked on the gateway's host (best effort: it may be away; an unused key
/// opens nothing but the gateway) and forgotten.
pub(crate) async fn revoke_keys(code: &Code, bot_id: &str, owner_id: &str) {
    let clients: Vec<String> = match code.db.sql().query("SELECT client_id FROM bot_gateway_keys WHERE bot_id = ? AND client_id != ''", [bot_id], |r| r.get(0)) {
        Ok(c) => c,
        Err(e) => return tracing::warn!(bot = bot_id, error = %e, "bots: reading a deleted bot's gateway keys"),
    };
    if let Some(r) = running(code, owner_id) {
        for client in &clients {
            let cmd = Command::GatewayClientRevoke { client: client.clone() };
            if !matches!(code.machine_command(&r.host, format!("bot-gw-revoke-{client}"), super::OPERATOR.into(), cmd, None).await, Reply::Ok) {
                tracing::info!(bot = bot_id, client, "bots: the gateway's host didn't revoke a deleted bot's key");
            }
        }
    }
    if let Err(e) = code.db.sql().execute("DELETE FROM bot_gateway_keys WHERE bot_id = ?", [bot_id]) {
        tracing::warn!(bot = bot_id, error = %e, "bots: forgetting a deleted bot's gateway keys");
    }
}

/// A gateway turn on `home`: the gateway now, an account for the bot's provider, its address from
/// the home, and the bot's key there (issued and sealed to the home when it has none).
pub(crate) async fn dispatch(code: &Code, bot: &BotRow, turn: &str, home: &MachineRow) -> Result<OnGateway> {
    let retry = Duration::from_secs(30);
    let fixer = code.fixer(&bot.owner_id, true);
    let Some(Running { host, info }) = running(code, &bot.owner_id) else {
        return hold("no_gateway", format!("{} has no model gateway running. {fixer} can start it, or choose another way to pay in Settings → Bots.", code.owner_name_of(&bot.owner_id)), retry);
    };
    if let Some(info) = &info {
        if let GatewayRun::Failed { error, .. } = &info.run {
            return hold("gateway_unreachable", format!("The model gateway isn't running on {}: {error}", host.name), retry);
        }
        if let Some(name) = missing_account(info, &bot.provider) {
            return hold(NO_ACCOUNT, format!("Connect {name} to the model gateway: @{} runs on it, and it has no {name} account.", bot.handle), Duration::from_secs(60));
        }
    }
    if host.sandbox.is_none() && !code.agents.online(&host.id) {
        return hold("gateway_unreachable", format!("The model gateway's computer, {}, is offline. The turn starts when it's back.", host.name), retry);
    }
    let db = code.db.sql();
    let plan = crate::agents::gateway::plan(db, &bot.owner_id)?.ok_or_else(crate::agents::gateway::no_plan)?;
    let member = plan.member(&MachineId(home.id.clone())).filter(|m| m.client.is_some() && !m.url.is_empty()).cloned();
    let base_url = if home.id == host.id {
        crate::agents::gateway::loopback_url(&host)
    } else if let Some(m) = member {
        // The way it already reaches the gateway: a URL of the owner's network, or its forward.
        m.url
    } else if !crate::agents::gateway::must_relay(home, &host)
        && let Some(u) = plan.urls.first()
    {
        u.url.clone()
    } else {
        // Through roll: a port the home forwards to the host (let through for the key kept below).
        record_home(code, bot, home, None)?;
        let cmd = Command::ForwardListen { forward: tunnel_limits::GATEWAY_FORWARD.into(), target: TunnelTarget::Gateway, endpoint: None };
        match code.machine_command(home, format!("bot-gw-fwd-{turn}"), super::OPERATOR.into(), cmd, None).await {
            Reply::Forward(f) => f.url(),
            Reply::Error(e) if e.code == ErrorCode::Invalid => return hold("gateway_unreachable", format!("{} can't reach the model gateway through roll yet: {} (update roll there)", home.name, e.message), retry),
            Reply::Error(e) => return hold("gateway_unreachable", format!("{} couldn't forward a port to the model gateway: {}", home.name, e.message), retry),
            _ => return hold("gateway_unreachable", format!("{} didn't say which port it forwards to the model gateway.", home.name), retry),
        }
    };
    // The bot's key on this home: the one it has while the host still lists it, else a new one.
    let kept: Option<String> = db.query_row("SELECT client_id FROM bot_gateway_keys WHERE bot_id = ? AND machine_id = ? AND client_id != ''", params![bot.id, home.id], |r| r.get(0)).optional()?;
    let live = |c: &str| info.as_ref().is_none_or(|i| i.clients.iter().any(|x| x.id == c));
    if let Some(client) = kept.filter(|c| live(c)) {
        return Ok(OnGateway::Run(BotGateway { base_url, client, sealed: None }));
    }
    let Some(seal_key) = home.info.as_ref().and_then(|i| i.seal_key.clone()) else {
        return hold("gateway_unreachable", format!("{} hasn't connected with a roll that seals keys yet.", home.name), retry);
    };
    let issue = Command::GatewayClientIssue {
        name: format!("@{}", bot.handle),
        machine: Some(MachineId(home.id.clone())),
        seal_key,
        public: false,
        limits: Default::default(),
        by: Some(bot.id.clone()),
    };
    let issued = match code.machine_command(&host, format!("bot-gw-issue-{turn}"), super::OPERATOR.into(), issue, None).await {
        Reply::GatewayClient(i) => i,
        Reply::Error(e) => return hold("gateway_unreachable", format!("The model gateway didn't give @{} a key: {}", bot.handle, e.message), retry),
        _ => return hold("gateway_unreachable", format!("The model gateway didn't give @{} a key.", bot.handle), retry),
    };
    if let Err(e) = crate::agents::gateway::remember_key(code, &bot.owner_id, &issued, false, Some(&bot.id), None) {
        tracing::warn!(bot = %bot.id, error = %e, "bots: keeping a gateway key's hash");
    }
    record_home(code, bot, home, Some(&issued.client.id))?;
    Ok(OnGateway::Run(BotGateway { base_url, client: issued.client.id, sealed: Some(issued.sealed) }))
}

/// The bot's row for `home`: its client once issued (a forward's streams are let through from the
/// row on, before the key exists).
fn record_home(code: &Code, bot: &BotRow, home: &MachineRow, client: Option<&str>) -> Result<()> {
    code.db.sql().execute(
        "INSERT INTO bot_gateway_keys (bot_id, machine_id, owner_id, client_id, created_at) VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT (bot_id, machine_id) DO UPDATE SET client_id = CASE WHEN excluded.client_id = '' THEN bot_gateway_keys.client_id ELSE excluded.client_id END, owner_id = excluded.owner_id",
        params![bot.id, home.id, bot.owner_id, client.unwrap_or_default(), now()],
    )?;
    Ok(())
}
