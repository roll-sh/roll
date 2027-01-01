//! A bot's turn on its owner's model gateway (docs/code/bots.md §6.1, mode `gateway`;
//! docs/code/gateway.md, "Bots on it"): the turn's provider goes through the gateway with a key of
//! the bot's own, so the gateway's accounts pay for it and its usage is the bot's ("who used what").
//!
//! - **Which gateway.** The bot's owner's: a person's bot runs on that person's, an org's on the
//!   org's, or on a person's who runs the org and shared theirs with it
//!   (`agents::gateway_share`: reached at its address, its keys rows of that person's). [`running`] is whether it has one now (`auto` means it, §3.1), read fresh every turn.
//! - **Its address, from the home.** The host's loopback on the host itself; the URL a member
//!   already reaches it by; one of the plan's URLs; otherwise a port roll's relay forwards to the
//!   host (`forward.listen`, target `gateway`, no endpoint), which `tunnel.rs` lets through for a
//!   home holding a bot's key ([`holds_key`]).
//! - **Its keys.** One client per bot, home and whose limits it runs under
//!   (`bot_gateway_clients.person`): the bot's own (`''`) for its owner's and admins' turns and
//!   work no one waits for, and one per member who asks it, under the members' limits and counted
//!   in that member's day with their own keys ([`limited_asker`], [`wanted_limits`]). Each is
//!   named after the bot and made by it (`created_by` is the bot's id), minted by the host for no
//!   machine and sealed by it straight to the home (`roll-endpoint:roll-gateway`). The relay
//!   passes the box on once and never keeps it; the home keeps it, and later turns name the client
//!   alone. The relay keeps the client's id, the seal key it went to, and the key's hash beside the
//!   gateway's others (`agent_gateway_keys`).
//! - **Ending them.** A key that stops being used is revoked durably ([`revoke_on`]): marked in
//!   `agent_gateway_keys` (`revoke_pending`) in the same write that forgets it, sent to the host
//!   now and, when it's away, as it next connects. That's a deleted bot, a credential, home or
//!   e-stop change, a pause, a member who left, a home that lost it (`key_gone`), a home whose
//!   seal key changed, and one the home dropped to make room ([`dropped`]).
//! - **Limits in step.** Members' limits and the bot's budget change its keys' limits on the host
//!   ([`sync_limits`], with the members' keys), and a turn that reuses a key sets them first.
//! - **No account for the bot's provider:** the turn holds (`gateway_no_account`) until one is
//!   connected to the gateway; the dashboard draws the blocker that opens its Accounts.

use super::BotRow;
use crate::agents::gateway_share::{Serving, on_host};
use crate::agents::store::{self as machines, MachineRow};
use crate::db::now;
use crate::model::OwnerKind;
use crate::{Code, Result};
use agent_proto::{
    AccountState, BotGateway, Command, ErrorCode, GatewayInfo, GatewayPlan, GatewayRole, GatewayRun, KeyLimits, KeyState, MachineId, Reply, SubscriptionProvider, TunnelTarget, UpstreamKind, UsageBucket, UsageBy,
    gateway_limits, tunnel_limits,
};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

pub const SCHEMA: &str = r#"
-- A bot's client keys on its owner's model gateway: one per home it runs on and per person whose
-- limits it runs there under (`person`: '' for the bot's own, a member's id for the turns they ask
-- it). Only the client's id (the home keeps the key, sealed to it; the gateway keeps its hash), and
-- the seal key it was sealed to. A row with no client yet holds the place a forward opens for.
CREATE TABLE IF NOT EXISTS bot_gateway_clients (
    bot_id TEXT NOT NULL,
    machine_id TEXT NOT NULL,
    person TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    client_id TEXT NOT NULL,
    seal_key TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    -- Whose gateway it is, where it isn't the bot's owner's (one shared with an org).
    gateway_id TEXT,
    PRIMARY KEY (bot_id, machine_id, person)
);
CREATE INDEX IF NOT EXISTS bot_gateway_clients_owner ON bot_gateway_clients (owner_id, machine_id);
"#;

/// The reason a turn holds when the gateway has nothing to serve the bot's provider.
pub(crate) const NO_ACCOUNT: &str = "gateway_no_account";

/// How long a key just issued may be missing from the host's last `hello` (it says so a moment
/// after it answers) before it's taken as gone there.
const LISTED_WITHIN_S: i64 = 120;

/// The tokens a dollar of a bot's monthly budget allows its own key a day: about the cheapest any
/// token is listed at (a cache read at $0.10 a million). A ceiling the gateway holds to whatever
/// roll's own accounting says: no day within the budget uses more tokens than the whole month's
/// budget buys at that price.
pub(crate) const TOKENS_PER_USD: f64 = 10_000_000.0;

/// The owner's gateway, when it has one now: its host, and what the host last said of it.
pub(crate) struct Running {
    /// Whose gateway it is: the owner's, or the person's who shared theirs with it.
    pub owner_id: String,
    pub plan: GatewayPlan,
    pub shared: bool,
    pub host: MachineRow,
    pub info: Option<GatewayInfo>,
}

/// Whether `owner_id` has a running model gateway now: a plan whose host is still the owner's,
/// and that host's gateway on (as it last said; a host that hasn't said is taken at its plan).
pub(crate) fn running(code: &Code, owner_id: &str) -> Option<Running> {
    let Serving { owner_id, plan, shared } = crate::agents::gateway_share::serving(code, owner_id).ok()??;
    let host = machines::machine(code.db.sql(), &plan.host.0).ok()??;
    if host.revoked || host.owner_id != owner_id {
        return None;
    }
    let info = host.info.as_ref().and_then(|i| i.settings.as_ref()).and_then(|s| s.gateway.as_deref()).cloned();
    if info.as_ref().is_some_and(|g| !g.settings.enabled) {
        return None;
    }
    Some(Running { owner_id, plan, shared, host, info })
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
    /// Try again shortly, saying nothing: another turn issued the same key at the same moment.
    Again(Duration),
}

fn hold(reason: &'static str, text: String, after: Duration) -> Result<OnGateway> {
    Ok(OnGateway::Hold { reason, text, after })
}

/// A home that holds a bot's key on its owner's gateway: its streams to the host are let through.
pub(crate) fn holds_key(db: &code_sql::Db, owner_id: &str, machine: &str) -> code_sql::Result<bool> {
    Ok(db.query_row("SELECT 1 FROM bot_gateway_clients WHERE owner_id = ? AND machine_id = ? LIMIT 1", params![owner_id, machine], |_| Ok(())).optional()?.is_some())
}

/// Whose limits a gateway turn runs under (§6.1): a person who asked it and doesn't manage its
/// owner (an org's member, or someone from outside it) runs it under the members' limits, in their
/// own day; the owner, its admins and work no one waits for run under the bot's own key.
pub(crate) fn limited_asker(code: &Code, bot: &BotRow, t: &super::turn::TurnRow) -> Result<Option<String>> {
    let Some(asker) = t.asked_by.as_deref().filter(|a| t.paid_as_attended() && !a.starts_with("bot_") && *a != super::OPERATOR && *a != bot.owner_id) else { return Ok(None) };
    // On a person's gateway only they run without: it's theirs to spend.
    if let Some(s) = crate::agents::gateway_share::serving(code, &bot.owner_id)?.filter(|s| s.shared) {
        return Ok((s.owner_id != asker).then(|| asker.to_string()));
    }
    Ok(match crate::agents::gateway_people::role_now(code, &bot.owner_id, asker)? {
        Some(GatewayRole::Owner | GatewayRole::Admin) => None,
        _ => Some(asker.to_string()),
    })
}

/// The bot's own key's daily tokens: from its monthly budget when one is set ([`TOKENS_PER_USD`]).
fn daily_tokens(bot: &BotRow) -> Option<u64> {
    let usd = super::parse_json(&bot.budget, json!({}))["monthly_usd"].as_f64().filter(|u| *u > 0.0)?;
    Some(((usd * TOKENS_PER_USD).ceil() as u64).max(1))
}

/// The limits a bot's key for `person` (`""`: its own) has: a member's are the members' limits,
/// their daily budget counted in their day with their own keys; the bot's own takes the members'
/// models on an org's gateway, and a daily budget from its monthly one, counted across every key
/// it made.
pub(crate) fn wanted_limits(code: &Code, bot: &BotRow, plan: &GatewayPlan, person: &str) -> KeyLimits {
    if !person.is_empty() {
        let l = plan.member_limits.for_member();
        let person = l.per_person.then(|| person.to_string());
        return KeyLimits { person, ..l };
    }
    // (An owner that can't be read has an org's limits.)
    let org = !matches!(code.db.owner_by_id(&bot.owner_id), Ok(o) if o.as_ref().is_none_or(|o| o.kind != OwnerKind::Org));
    let daily_tokens = daily_tokens(bot);
    KeyLimits { models: if org { plan.member_limits.models.clone() } else { Vec::new() }, daily_tokens, per_person: daily_tokens.is_some(), ..KeyLimits::default() }
}

/// What can't run for a member who asked (§6.1, 12c): a model outside the members' limits, or a
/// day whose tokens they've used, with their own keys and the bots' keys for their turns, as the
/// host counts them. `(reason, words)`. The gateway holds to both on every request too.
pub(crate) async fn over_member_limits(code: &Code, bot: &BotRow, person: &str) -> Result<Option<(&'static str, String)>> {
    let Some(Serving { owner_id: gateway, plan, shared }) = crate::agents::gateway_share::serving(code, &bot.owner_id)? else { return Ok(None) };
    let limits = &plan.member_limits;
    let fixer = if shared { code.fixer(&gateway, true) } else { code.fixer(&bot.owner_id, true) };
    let who = code.owner_name_of(person);
    if let Some(m) = bot.model.as_deref()
        && !limits.allows(m)
    {
        let text = format!("{m} isn't one of the models {}'s members use on its model gateway, so @{} can't run it for @{who}. {fixer} can change @{}'s model, or the members' limits.", code.owner_name_of(&gateway), bot.handle, bot.handle);
        return Ok(Some(("gateway_model", text)));
    }
    let Some(budget) = limits.daily_tokens else { return Ok(None) };
    let Some(Running { host, .. }) = running(code, &bot.owner_id) else { return Ok(None) };
    let db = code.db.sql();
    let mut clients: Vec<String> = db.query("SELECT client_id FROM agent_gateway_keys WHERE owner_id = ? AND created_by = ? ORDER BY created_at DESC", params![gateway, person], |r| r.get(0))?;
    clients.extend(db.query::<String>("SELECT client_id FROM bot_gateway_clients WHERE coalesce(gateway_id, owner_id) = ? AND person = ? AND client_id != ''", params![gateway, person], |r| r.get(0))?);
    clients.dedup();
    clients.truncate(gateway_limits::USAGE_CLIENTS);
    if clients.is_empty() {
        return Ok(None);
    }
    let (day, ..) = super::limits::today_and_month();
    let cmd = Command::GatewayUsage { from: (day * 1000) as u64, to: code_sql::now_ms().max(0) as u64, by: UsageBy::Client, bucket: UsageBucket::Day, clients };
    let Reply::GatewayUsage(r) = on_host(code, &host, format!("bot-gw-day-{}", crate::agents::api::random_hex(8)), cmd, true).await else { return Ok(None) };
    let used: u64 = r.rows.iter().map(|r| r.input_tokens + r.output_tokens + r.cache_read_tokens + r.cache_write_tokens).sum();
    Ok((used >= budget).then(|| ("gateway_limit", format!("@{who} has used their {budget} tokens for today on {}'s model gateway, so @{} can't run this for them until tomorrow (UTC).", code.owner_name_of(&gateway), bot.handle))))
}

/// What the bot's keys cost on the gateway this month, as its host counts them (every key the bot
/// made, revoked ones too): `None` when the host doesn't say.
pub(crate) async fn month_usd(code: &Code, bot: &BotRow) -> Option<f64> {
    let Running { owner_id: gateway, host, .. } = running(code, &bot.owner_id)?;
    let mut clients: Vec<String> = code.db.sql().query("SELECT client_id FROM agent_gateway_keys WHERE owner_id = ? AND created_by = ? ORDER BY created_at DESC", params![gateway, bot.id], |r| r.get(0)).ok()?;
    clients.dedup();
    clients.truncate(gateway_limits::USAGE_CLIENTS);
    if clients.is_empty() {
        return Some(0.0);
    }
    let (_, month, ..) = super::limits::today_and_month();
    let cmd = Command::GatewayUsage { from: (month * 1000) as u64, to: code_sql::now_ms().max(0) as u64, by: UsageBy::Client, bucket: UsageBucket::Day, clients };
    match on_host(code, &host, format!("bot-gw-month-{}", crate::agents::api::random_hex(8)), cmd, true).await {
        Reply::GatewayUsage(r) => Some(r.rows.iter().map(|r| r.cost_micros).sum::<u64>() as f64 / 1e6),
        _ => None,
    }
}

/// Which of the bots' keys [`revoke_on`] ends.
pub(crate) enum Keys<'a> {
    /// Every key of one bot.
    Bot(&'a str),
    /// Every key of every bot of an owner.
    Owner(&'a str),
    /// The keys of an owner's bots for the turns one person asks.
    Person { owner: &'a str, person: &'a str },
    /// These clients of an owner's bots on one home.
    Clients { owner: &'a str, machine: &'a str, clients: &'a [String] },
}

/// Inside a write: the keys are forgotten here and revoked durably, marked for the gateway's host
/// (`revoke_pending`) in the same write; [`Code::send_gateway_revokes`] sends them now, and the
/// host's next `hello` does when it's away. Whether any was.
pub(crate) fn revoke_on(c: &Conn<'_>, keys: Keys<'_>) -> code_sql::Result<bool> {
    let (filter, args): (&str, Vec<String>) = match keys {
        Keys::Bot(bot) => ("bot_id = ?", vec![bot.into()]),
        Keys::Owner(owner) => ("owner_id = ?", vec![owner.into()]),
        Keys::Person { owner, person } => ("owner_id = ? AND person = ?", vec![owner.into(), person.into()]),
        Keys::Clients { owner, machine, clients } => {
            let mut any = false;
            for client in clients {
                any |= revoke_rows(c, "owner_id = ? AND machine_id = ? AND client_id = ?", vec![owner.into(), machine.into(), client.clone()])?;
            }
            return Ok(any);
        }
    };
    revoke_rows(c, filter, args)
}

fn revoke_rows(c: &Conn<'_>, filter: &str, args: Vec<String>) -> code_sql::Result<bool> {
    let rows: Vec<(String, String)> = c.query(&format!("SELECT coalesce(gateway_id, owner_id), client_id FROM bot_gateway_clients WHERE {filter}"), args.clone(), |r| Ok((r.get(0)?, r.get(1)?)))?;
    let at = code_sql::now_ms();
    for (owner, client) in rows.iter().filter(|(_, c)| !c.is_empty()) {
        c.execute("UPDATE agent_gateway_keys SET revoked_at = coalesce(revoked_at, ?), revoke_pending = 1 WHERE owner_id = ? AND client_id = ?", params![at, owner, client])?;
    }
    c.execute(&format!("DELETE FROM bot_gateway_clients WHERE {filter}"), args)?;
    Ok(rows.iter().any(|(_, c)| !c.is_empty()))
}

impl Code {
    /// The gateway's keys revoked here and not yet on its host, sent to it now when it's there
    /// (best effort: the rest go as it next connects).
    pub(crate) fn send_gateway_revokes(self: &Arc<Self>, owner_id: &str) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let (code, owner_id) = (self.clone(), owner_id.to_string());
        rt.spawn(async move {
            let Some(Running { owner_id: gateway, host, shared, .. }) = running(&code, &owner_id) else { return };
            // (A shared one's link may be another node's: that node says whether it's there.)
            if host.sandbox.is_none() && !shared && code.cluster().is_none() && !code.agents.online(&host.id) {
                return;
            }
            let pending = crate::agents::gateway::pending_revocations(code.db.sql(), &gateway).unwrap_or_default();
            for client in pending {
                crate::agents::gateway::send_revoke(&code, &gateway, &host, &client, super::OPERATOR).await;
            }
        });
    }
}

/// The bot's key on `home` is gone there (the home said `key_gone`): forgotten and revoked, so the
/// next try issues another. Only that client: one issued since stays.
pub(crate) fn forget_key(code: &Arc<Code>, bot: &BotRow, home: &str, client: &str) -> code_sql::Result<()> {
    let clients = [client.to_string()];
    let revoked = code.db.sql().write(|c| revoke_on(c, Keys::Clients { owner: &bot.owner_id, machine: home, clients: &clients }))?;
    if revoked {
        code.send_gateway_revokes(&bot.owner_id);
    }
    Ok(())
}

/// The bots' keys `home` stopped keeping to make room (`bot.start`'s `dropped`): revoked.
pub(crate) fn dropped(code: &Arc<Code>, owner_id: &str, home: &str, clients: &[String]) {
    if clients.is_empty() {
        return;
    }
    match code.db.sql().write(|c| revoke_on(c, Keys::Clients { owner: owner_id, machine: home, clients })) {
        Ok(true) => code.send_gateway_revokes(owner_id),
        Ok(false) => {}
        Err(e) => tracing::warn!(machine = home, error = %e, "bots: revoking the gateway keys a home dropped"),
    }
}

/// Every bot's key on `owner_id`'s gateway takes the limits it should have now (members'
/// limits, the bot's budget), as the host last reported them: those that differ are changed there.
/// Best effort; the rest are as the host next connects, or as a turn next uses the key.
pub(crate) async fn sync_limits(code: &Code, owner_id: &str, host: &MachineRow) {
    let db = code.db.sql();
    let Ok(Some(plan)) = crate::agents::gateway::plan(db, owner_id) else { return };
    if plan.host.0 != host.id {
        return;
    }
    let clients = host.info.as_ref().and_then(|i| i.settings.as_ref()).and_then(|s| s.gateway.as_deref()).map(|g| g.clients.clone()).unwrap_or_default();
    let rows: Vec<(String, String, String)> = match db.query("SELECT bot_id, person, client_id FROM bot_gateway_clients WHERE coalesce(gateway_id, owner_id) = ? AND client_id != ''", [owner_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))) {
        Ok(r) => r,
        Err(e) => return tracing::warn!(owner = owner_id, error = %e, "bots: reading the bots' gateway keys"),
    };
    for (bot_id, person, client) in rows {
        let Ok(Some(bot)) = super::bot_by_id(db, &bot_id) else { continue };
        let wanted = wanted_limits(code, &bot, &plan, &person);
        if clients.iter().find(|c| c.id == client).is_none_or(|c| c.limits == wanted) {
            continue;
        }
        let set = Command::GatewayClientLimits { client: client.clone(), name: None, limits: wanted };
        match on_host(code, host, format!("bot-gw-limits-{client}-{}", crate::agents::api::random_hex(6)), set, false).await {
            Reply::Ok => {}
            other => tracing::info!(client, reply = ?other, "bots: a bot's gateway key takes its limits as the gateway's machine next connects"),
        }
    }
}

/// A gateway turn on `home`, under `person`'s limits (`""`: the bot's own, [`limited_asker`]): the
/// gateway now, an account for the bot's provider, its address from the home, and the bot's key
/// there with the limits it should have (issued and sealed to the home when it has none that the
/// host still lists and the home can still open).
pub(crate) async fn dispatch(code: &Code, bot: &BotRow, turn: &str, home: &MachineRow, person: &str) -> Result<OnGateway> {
    let retry = Duration::from_secs(30);
    let fixer = code.fixer(&bot.owner_id, true);
    let Some(Running { owner_id: gateway, plan, shared, host, info }) = running(code, &bot.owner_id) else {
        return hold("no_gateway", format!("{} has no model gateway running. {fixer} can start it, or choose another way to pay in Settings → Bots.", code.owner_name_of(&bot.owner_id)), retry);
    };
    if let Some(info) = &info {
        if let GatewayRun::Failed { error, .. } = &info.run {
            return hold("gateway_unreachable", format!("The model gateway isn't running on {}: {error}", host.name), retry);
        }
        if let Some(name) = missing_account(info, &bot.provider) {
            let text = match shared {
                true => format!("@{} runs on @{}'s model access, which has no {name} account: they can connect one in their own space.", bot.handle, code.owner_name_of(&gateway)),
                false => format!("Connect {name} to the model gateway: @{} runs on it, and it has no {name} account.", bot.handle),
            };
            return hold(NO_ACCOUNT, text, Duration::from_secs(60));
        }
    }
    if host.sandbox.is_none() && !shared && !code.agents.online(&host.id) {
        return hold("gateway_unreachable", format!("The model gateway's computer, {}, is offline. The turn starts when it's back.", host.name), retry);
    }
    let Some(seal_key) = home.info.as_ref().and_then(|i| i.seal_key.clone()) else {
        return hold("gateway_unreachable", format!("{} hasn't connected with a roll that seals keys yet.", home.name), retry);
    };
    let db = code.db.sql();
    let member = plan.member(&MachineId(home.id.clone())).filter(|m| m.client.is_some() && !m.url.is_empty()).cloned();
    let base_url = if shared {
        // A person's, from an org's home: at its address, whichever nodes the two are linked to.
        match crate::agents::gateway_share::address(code, &plan) {
            Some(url) => url,
            None => return hold("gateway_unreachable", format!("@{}'s model access has no address this roll serves.", code.owner_name_of(&gateway)), retry),
        }
    } else if home.id == host.id {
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
        record_home(code, bot, home, person)?;
        let cmd = Command::ForwardListen { forward: tunnel_limits::GATEWAY_FORWARD.into(), target: TunnelTarget::Gateway, endpoint: None };
        match code.machine_command(home, format!("bot-gw-fwd-{turn}"), super::OPERATOR.into(), cmd, None).await {
            Reply::Forward(f) => f.url(),
            Reply::Error(e) if e.code == ErrorCode::Invalid => return hold("gateway_unreachable", format!("{} can't reach the model gateway through roll yet: {} (update roll there)", home.name, e.message), retry),
            Reply::Error(e) => return hold("gateway_unreachable", format!("{} couldn't forward a port to the model gateway: {}", home.name, e.message), retry),
            _ => return hold("gateway_unreachable", format!("{} didn't say which port it forwards to the model gateway.", home.name), retry),
        }
    };
    let wanted = wanted_limits(code, bot, &plan, person);
    // The key this home keeps for the bot and person, while the host still lists it and the home
    // can open it (the seal key it went to is the home's now).
    let kept: Option<(String, String, i64, String)> = db
        .query_row(
            "SELECT client_id, seal_key, created_at, coalesce(gateway_id, owner_id) FROM bot_gateway_clients WHERE bot_id = ? AND machine_id = ? AND person = ? AND client_id != ''",
            params![bot.id, home.id, person],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    if let Some((client, sealed_to, issued_at, of)) = &kept {
        let listed = info.as_ref().map(|i| i.clients.iter().find(|x| &x.id == client));
        let gone = listed.is_some_and(|c| c.is_none()) && now() - issued_at > LISTED_WITHIN_S;
        if !gone && *sealed_to == seal_key && *of == gateway {
            if let Some(Some(c)) = listed
                && c.limits != wanted
            {
                let set = Command::GatewayClientLimits { client: client.clone(), name: None, limits: wanted.clone() };
                if !matches!(on_host(code, &host, format!("bot-gw-limits-{turn}"), set, false).await, Reply::Ok) {
                    return hold("gateway_unreachable", format!("The model gateway didn't take @{}'s key's limits.", bot.handle), retry);
                }
            }
            return Ok(OnGateway::Run(BotGateway { base_url, client: client.clone(), sealed: None }));
        }
        // Gone from the host, sealed to a key the home no longer has, or another gateway's: ended,
        // and another issued.
        let stale = [client.clone()];
        code.db.sql().write(|c| revoke_on(c, Keys::Clients { owner: &bot.owner_id, machine: &home.id, clients: &stale }))?;
        if *of == gateway {
            crate::agents::gateway::send_revoke(code, &gateway, &host, client, super::OPERATOR).await;
        }
        record_home(code, bot, home, person)?;
    }
    let name = match person {
        "" => format!("@{}", bot.handle),
        p => format!("@{} for @{}", bot.handle, code.owner_name_of(p)),
    };
    let issue = Command::GatewayClientIssue {
        name: name.chars().take(gateway_limits::NAME).collect(),
        machine: None,
        seal_key: seal_key.clone(),
        public: false,
        limits: wanted,
        by: Some(bot.id.clone()),
    };
    let issued = match on_host(code, &host, format!("bot-gw-issue-{turn}"), issue, false).await {
        Reply::GatewayClient(i) => i,
        Reply::Error(e) => return hold("gateway_unreachable", format!("The model gateway didn't give @{} a key: {}", bot.handle, e.message), retry),
        _ => return hold("gateway_unreachable", format!("The model gateway didn't give @{} a key.", bot.handle), retry),
    };
    // Its hash is what lets roll revoke it later: a host that keeps none can't run bots.
    let remembered = match shared {
        true => crate::agents::gateway_share::remember(code, &gateway, &bot.owner_id, &issued, &bot.id)?,
        false => crate::agents::gateway::remember_key(code, &gateway, &issued, false, Some(&bot.id), None)?,
    };
    if !remembered {
        crate::agents::gateway::send_revoke(code, &gateway, &host, &issued.client.id, super::OPERATOR).await;
        return hold("gateway_unreachable", format!("{} runs a roll from before bots used the model gateway: update roll there.", host.name), retry);
    }
    let client = issued.client.id.clone();
    // Another turn's key got here first: this one goes, and the turn tries again with that one.
    let ours = db.write(|c| -> code_sql::Result<bool> {
        let other: Option<String> = c
            .query_row("SELECT client_id FROM bot_gateway_clients WHERE bot_id = ? AND machine_id = ? AND person = ? AND client_id != ''", params![bot.id, home.id, person], |r| r.get(0))
            .optional()?;
        if other.is_some() {
            c.execute("UPDATE agent_gateway_keys SET revoked_at = coalesce(revoked_at, ?), revoke_pending = 1 WHERE owner_id = ? AND client_id = ?", params![code_sql::now_ms(), gateway, client])?;
            return Ok(false);
        }
        c.execute(
            "INSERT INTO bot_gateway_clients (bot_id, machine_id, person, owner_id, client_id, seal_key, created_at, gateway_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (bot_id, machine_id, person) DO UPDATE SET client_id = excluded.client_id, seal_key = excluded.seal_key, owner_id = excluded.owner_id, created_at = excluded.created_at, gateway_id = excluded.gateway_id",
            params![bot.id, home.id, person, bot.owner_id, client, seal_key, now(), shared.then_some(gateway.as_str())],
        )?;
        Ok(true)
    })?;
    if !ours {
        crate::agents::gateway::send_revoke(code, &gateway, &host, &client, super::OPERATOR).await;
        return Ok(OnGateway::Again(Duration::from_secs(2)));
    }
    Ok(OnGateway::Run(BotGateway { base_url, client, sealed: Some(issued.sealed) }))
}

/// The bot's place on `home`, before its key exists: a forward's streams are let through from
/// the row on.
fn record_home(code: &Code, bot: &BotRow, home: &MachineRow, person: &str) -> Result<()> {
    code.db.sql().execute(
        "INSERT INTO bot_gateway_clients (bot_id, machine_id, person, owner_id, client_id, seal_key, created_at) VALUES (?, ?, ?, ?, '', '', ?) \
         ON CONFLICT (bot_id, machine_id, person) DO NOTHING",
        params![bot.id, home.id, person, bot.owner_id, now()],
    )?;
    Ok(())
}
