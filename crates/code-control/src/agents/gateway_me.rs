//! "Your model access" (docs/code/gateway.md, "Your model access"): every person who uses the
//! owner's gateway (the owner, its org's admins, its org's members) gets a page of their own, and
//! manages what they connected and made on it:
//!
//! - **The page** (`GET …/gateway/me`, [`GatewayMe`]): their accounts in full, their keys for the
//!   public address, their week of usage; of everyone else, totals, and each account's provider
//!   and state. Never another person's email, key or usage, whoever asks.
//! - **Their accounts** (`…/gateway/signins…`, `…/gateway/accounts/{account}`): a sign-in started
//!   here is theirs (`added_by`, set here to the person who asked, never from the body), and only
//!   they, or someone who manages the gateway, finish or cancel it, and pause or remove the account
//!   it makes. Each check reads the host's own answer (`gateway.signin.status`, `gateway.status`)
//!   on the request, never a copy.
//! - **Their keys**: `POST …/gateway/keys` and `DELETE …/gateway/keys/{client}` (`gateway.rs`) take
//!   them too, for their own keys (`agent_gateway_keys.created_by`).
//! - **After they leave**: someone out of the org still pauses, resumes or removes an account they
//!   connected (`…/gateway/accounts/{account}`), and only that ([`former`]); everything else of
//!   theirs stops (`gateway_people.rs`).
//!
//! The page never wakes a sleeping gateway machine, nor keeps one up: it asks the host only while
//! it's connected, quietly, and answers from its last `hello` otherwise (`live: false`).
//!
//! Agents' and bots' tokens get a 403: a person's page is a person's.

use super::gateway::{command_error, no_plan, plan};
use super::gateway_people::{self, Hold};
use super::store::{self, MachineRow};
use crate::api::Body;
use crate::model::Owner;
use crate::{Caller, Code, Error, Result};
use agent_proto::{
    AccountState, ClientSeen, Command, GatewayAccount, GatewayAccountSet, GatewayClient, GatewayInfo, GatewayMe, GatewayMeUsage, GatewayRole, GatewaySignin, GatewaySigninNew,
    GatewaySigninPaste, GatewaySigninStatus, GatewayStatus, Reply, SharedAccount, UsageBucket, UsageBy, UsageReport, UsageShare, gateway_limits,
};
use axum::extract::{Path, State};
use axum::Json;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

const DAY: u64 = 86_400_000;

/// Who's asking, on this owner's gateway.
pub(crate) struct Person {
    /// A roll user id (their roll code owner, `own_…`), or `admin`.
    pub id: String,
    pub name: String,
    pub role: GatewayRole,
    pub manages: bool,
}

impl Person {
    /// An account they connected (on a gateway of their own, every one).
    fn connected(&self, a: &GatewayAccount) -> bool {
        self.role == GatewayRole::Owner || a.added_by.as_deref() == Some(self.id.as_str())
    }

    /// A public key they made (on a gateway of their own, every one).
    fn made(&self, c: &GatewayClient) -> bool {
        c.public && (self.role == GatewayRole::Owner || c.created_by.as_deref() == Some(self.id.as_str()))
    }
}

/// The owner's people: the owner, its org's admins and its org's members, signed in (or an owner
/// token, which is the owner's). 401 without a token; 403 for agents' and bots' tokens and anyone
/// else.
pub(crate) fn person(code: &Code, caller: &Caller, owner: &str) -> Result<(Owner, Person)> {
    let o = code.owner_or_404(owner)?;
    let manages = Code::manages(caller, &o.id);
    let (id, name) = match caller {
        Caller::Anonymous => return Err(Error::Unauthorized),
        _ if caller.agent().is_some() || caller.bot().is_some() => return Err(Error::Forbidden(format!("agent tokens can't use {owner}'s gateway as a person"))),
        Caller::Admin => ("admin".to_string(), "admin".to_string()),
        Caller::Owner { id, name, .. } => (id.clone(), name.clone()),
        Caller::App { .. } => return Err(Error::Forbidden(format!("not one of {owner}'s people"))),
    };
    let role = if id == o.id {
        GatewayRole::Owner
    } else if manages {
        GatewayRole::Admin
    } else if caller.org(&o.id).is_some() {
        GatewayRole::Member
    } else {
        return Err(Error::Forbidden(format!("not one of {owner}'s people")));
    };
    let shown = match code.db.owner_by_id(&id)? {
        Some(me) if !me.display_name.trim().is_empty() => me.display_name,
        _ => name,
    };
    Ok((o, Person { id, name: shown, role, manages }))
}

/// Someone out of the owner's org now, signed in as themselves: on the account routes they act on
/// the accounts they connected, and nothing else (a member who left can still stop the org using
/// their subscription). The owner's people are [`person`]'s.
fn former(code: &Code, caller: &Caller, owner: &str) -> Result<(Owner, Person)> {
    match person(code, caller, owner) {
        Err(Error::Forbidden(why)) => match caller {
            Caller::Owner { id, name, .. } if caller.agent().is_none() && caller.bot().is_none() => {
                let o = code.owner_or_404(owner)?;
                Ok((o, Person { id: id.clone(), name: name.clone(), role: GatewayRole::Member, manages: false }))
            }
            _ => Err(Error::Forbidden(why)),
        },
        other => other,
    }
}

/// The gateway's machine, live (else a 409: its accounts and keys went with it).
fn host_of(code: &Code, o: &Owner) -> Result<(agent_proto::GatewayPlan, MachineRow)> {
    let p = plan(code.db.sql(), &o.id)?.ok_or_else(no_plan)?;
    match store::machine(code.db.sql(), &p.host.0)? {
        Some(h) if h.owner_id == o.id && !h.revoked => Ok((p, h)),
        _ => Err(Error::Conflict("the gateway's machine is gone: ask an admin to set model access up again".into())),
    }
}

/// What the host last said about its gateway (`hello`).
fn reported(host: &MachineRow) -> Option<&GatewayInfo> {
    host.info.as_ref().and_then(|i| i.settings.as_ref()).and_then(|s| s.gateway.as_deref())
}

async fn ask(code: &Code, host: &MachineRow, by: &str, command: Command) -> Reply {
    code.machine_command(host, format!("gw-me-{}", super::api::random_hex(8)), by.to_string(), command, None).await
}

/// How a read reaches the host: woken for it (an action), or only while it's connected and without
/// counting as its activity (the page, which polls).
#[derive(Clone, Copy)]
enum Reach {
    Wake,
    Quiet,
}

async fn read(code: &Code, host: &MachineRow, by: &str, command: Command, reach: Reach) -> Reply {
    match reach {
        Reach::Wake => ask(code, host, by, command).await,
        Reach::Quiet => code.agents.command_quiet(&host.id, format!("gw-me-{}", super::api::random_hex(8)), by.to_string(), command).await,
    }
}

async fn status(code: &Code, host: &MachineRow, by: &str, reach: Reach) -> Result<GatewayStatus> {
    match read(code, host, by, Command::GatewayStatus {}, reach).await {
        Reply::GatewayStatus(s) => Ok(s),
        other => Err(command_error(&host.name, other)),
    }
}

async fn usage(code: &Code, host: &MachineRow, by: &str, from: u64, to: u64, group: UsageBy, clients: Vec<String>) -> Option<UsageReport> {
    match read(code, host, by, Command::GatewayUsage { from, to, by: group, bucket: UsageBucket::Day, clients }, Reach::Quiet).await {
        Reply::GatewayUsage(r) => Some(r),
        _ => None,
    }
}

fn tokens(r: &agent_proto::UsageRow) -> u64 {
    r.input_tokens + r.output_tokens + r.cache_read_tokens + r.cache_write_tokens
}

/// Whose usage is theirs: every key's (a gateway of their own), or their own keys'.
enum Mine {
    All,
    Keys(Vec<String>),
}

impl Mine {
    fn has(&self, client: &str) -> bool {
        match self {
            Mine::All => true,
            Mine::Keys(k) => k.iter().any(|c| c == client),
        }
    }
}

/// `GET …/gateway/me` → [`GatewayMe`].
pub(super) async fn get_me(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>) -> Result<Json<GatewayMe>> {
    let (o, p) = person(&code, &caller, &owner)?;
    let (plan, host) = host_of(&code, &o)?;
    let by = super::api::sender(&caller);
    let info = reported(&host).cloned();
    // Asleep or away: what it last said, never woken for a page.
    let live = status(&code, &host, &by, Reach::Quiet).await.ok();
    let accounts = live.as_ref().map(|s| s.accounts.clone()).or_else(|| info.as_ref().map(|i| i.accounts.clone())).unwrap_or_default();
    let (mine, others): (Vec<GatewayAccount>, Vec<GatewayAccount>) = accounts.into_iter().partition(|a| p.connected(a));
    let others = others.into_iter().map(|a| SharedAccount { provider: a.provider, state: a.state }).collect();
    let keys: Vec<GatewayClient> = info.as_ref().map(|i| i.clients.iter().filter(|c| p.made(c)).cloned().collect()).unwrap_or_default();
    let ids: HashSet<&str> = keys.iter().map(|k| k.id.as_str()).collect();
    let keys_seen: Vec<ClientSeen> = live.as_ref().map(|s| s.clients_seen.iter().filter(|c| ids.contains(c.client.as_str())).cloned().collect()).unwrap_or_default();
    let usage = match &live {
        Some(_) => {
            let scope = match p.role {
                GatewayRole::Owner => Mine::All,
                _ => Mine::Keys(keys.iter().take(gateway_limits::USAGE_CLIENTS).map(|k| k.id.clone()).collect()),
            };
            week(&code, &host, &by, &scope, &mine).await
        }
        None => None,
    };
    let url = plan.public.as_ref().filter(|x| x.on).and_then(|x| code.gateway_url(&x.slug));
    Ok(Json(GatewayMe {
        owner: o.name.clone(),
        person: p.id.clone(),
        name: p.name.clone(),
        role: p.role,
        manages: p.manages,
        host: host.name.clone(),
        seal_key: host.info.as_ref().and_then(|i| i.seal_key.clone()),
        signins: info.as_ref().map(|i| i.signins.clone()).unwrap_or_default(),
        live: live.is_some(),
        url,
        accounts: mine,
        others,
        keys,
        keys_seen,
        usage,
    }))
}

/// The person's week, and the week before it: from the host's roll-ups by key (everyone's total,
/// theirs), by account (how much of the week each of their accounts carried), and narrowed to
/// their keys by model and by account (what they used, and how much of it API keys answered).
/// A person with no key of their own has no usage of their own: nothing is asked narrowed to none.
async fn week(code: &Code, host: &MachineRow, by: &str, mine: &Mine, accounts: &[GatewayAccount]) -> Option<GatewayMeUsage> {
    let to = (code_sql::now_ms().max(0) as u64).div_ceil(DAY) * DAY;
    let from = to - 7 * DAY;
    let narrowed = match mine {
        Mine::All => Some(Vec::new()),
        Mine::Keys(k) if k.is_empty() => None,
        Mine::Keys(k) => Some(k.clone()),
    };
    let (clients, by_account, models, paid) = tokio::join!(
        usage(code, host, by, from - 7 * DAY, to, UsageBy::Client, Vec::new()),
        usage(code, host, by, from, to, UsageBy::Account, Vec::new()),
        async {
            match &narrowed {
                Some(k) => usage(code, host, by, from, to, UsageBy::Model, k.clone()).await,
                None => None,
            }
        },
        async {
            match &narrowed {
                Some(k) => usage(code, host, by, from, to, UsageBy::Account, k.clone()).await,
                None => None,
            }
        },
    );
    let clients = clients?;
    let by_account = by_account?;
    let mut u = GatewayMeUsage { from, to, ..Default::default() };
    for r in &clients.rows {
        let this_week = r.at >= from;
        if this_week {
            u.everyone_tokens += tokens(r);
        }
        if !mine.has(&r.key) {
            continue;
        }
        if this_week {
            u.tokens += tokens(r);
            u.requests += r.requests;
            u.cost_micros += r.cost_micros;
        } else {
            u.last_week_requests += r.requests;
        }
    }
    let mut per_account: BTreeMap<&str, u64> = BTreeMap::new();
    for r in by_account.rows.iter().filter(|r| !r.key.is_empty()) {
        u.accounts_tokens += tokens(r);
        *per_account.entry(r.key.as_str()).or_default() += tokens(r);
    }
    u.accounts = accounts.iter().map(|a| UsageShare { key: a.id.clone(), tokens: per_account.get(a.id.as_str()).copied().unwrap_or(0) }).collect();
    if let Some(models) = models {
        let mut sums: BTreeMap<String, u64> = BTreeMap::new();
        for r in &models.rows {
            *sums.entry(r.key.clone()).or_default() += tokens(r);
        }
        let mut list: Vec<UsageShare> = sums.into_iter().filter(|(_, t)| *t > 0).map(|(key, tokens)| UsageShare { key, tokens }).collect();
        list.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.key.cmp(&b.key)));
        list.truncate(gateway_limits::ME_ROWS);
        u.models = list;
    }
    if let Some(paid) = paid {
        u.api_key_cost_micros = paid.rows.iter().filter(|r| r.key.is_empty()).map(|r| r.cost_micros).sum();
    }
    Some(u)
}

/// A sign-in's id as the host makes them (`gws_` and hex).
fn signin_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > gateway_limits::ID || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(Error::NotFound(format!("sign-in {id}")));
    }
    Ok(())
}

/// `POST …/gateway/signins GatewaySigninNew` → [`GatewaySignin`]: an account of theirs, signing in
/// on the gateway's machine. Someone who doesn't manage the gateway connects at most
/// [`gateway_limits::PERSON_ACCOUNTS`], a sign-in they started counting until it could no longer
/// make an account (`gateway_people::hold`).
pub(super) async fn signin_start(State(code): State<Arc<Code>>, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<GatewaySignin>> {
    let (o, p) = person(&code, &caller, &owner)?;
    let want: GatewaySigninNew = serde_json::from_value(b).map_err(|e| Error::Invalid(format!("invalid sign-in: {e}")))?;
    let (_, host) = host_of(&code, &o)?;
    let by = super::api::sender(&caller);
    let hold = if p.manages {
        None
    } else {
        let theirs = status(&code, &host, &by, Reach::Wake).await?.accounts.iter().filter(|a| p.connected(a)).count();
        let full = || Error::Conflict(format!("you've connected {} accounts already: remove one first", gateway_limits::PERSON_ACCOUNTS));
        Some(gateway_people::hold(&code, &o.id, &p.id, Hold::Signin, theirs, gateway_limits::PERSON_ACCOUNTS, full)?)
    };
    let start = Command::GatewaySigninStart { provider: want.provider, flow: want.flow, added_by: Some(p.id.clone()) };
    match ask(&code, &host, &by, start).await {
        Reply::GatewaySignin(s) => {
            if let Some(h) = &hold {
                gateway_people::hold_signin(&code, h, &s.id, s.expires_at);
            }
            Ok(Json(s))
        }
        other => {
            if let Some(h) = &hold {
                gateway_people::release(&code, h);
            }
            Err(command_error(&host.name, other))
        }
    }
}

/// The sign-in as the host has it, when it's the caller's to see (theirs, or they manage the
/// gateway): anyone else's is a 404.
async fn own_signin(code: &Code, host: &MachineRow, p: &Person, by: &str, id: &str) -> Result<GatewaySigninStatus> {
    signin_id(id)?;
    let st = match ask(code, host, by, Command::GatewaySigninStatus { id: id.to_string() }).await {
        Reply::GatewaySigninStatus(s) => s,
        other => return Err(command_error(&host.name, other)),
    };
    if !p.manages && st.added_by.as_deref() != Some(p.id.as_str()) {
        return Err(Error::NotFound(format!("sign-in {id}")));
    }
    Ok(st)
}

/// `GET …/gateway/signins/{id}` → [`GatewaySigninStatus`].
pub(super) async fn signin_status(State(code): State<Arc<Code>>, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<Json<GatewaySigninStatus>> {
    let (o, p) = person(&code, &caller, &owner)?;
    let (_, host) = host_of(&code, &o)?;
    Ok(Json(own_signin(&code, &host, &p, &super::api::sender(&caller), &id).await?))
}

/// `POST …/gateway/signins/{id}/finish GatewaySigninPaste` → [`GatewaySigninStatus`]: the pasted
/// address, sealed to the host in the browser, passed on unchanged.
pub(super) async fn signin_finish(State(code): State<Arc<Code>>, caller: Caller, Path((owner, id)): Path<(String, String)>, Body(b): Body) -> Result<Json<GatewaySigninStatus>> {
    let (o, p) = person(&code, &caller, &owner)?;
    let paste: GatewaySigninPaste = serde_json::from_value(b).map_err(|e| Error::Invalid(format!("invalid sign-in: {e}")))?;
    paste.sealed.check().map_err(Error::Invalid)?;
    let (_, host) = host_of(&code, &o)?;
    let by = super::api::sender(&caller);
    own_signin(&code, &host, &p, &by, &id).await?;
    match ask(&code, &host, &by, Command::GatewaySigninFinish { id, sealed: paste.sealed }).await {
        Reply::GatewaySigninStatus(s) => Ok(Json(s)),
        other => Err(command_error(&host.name, other)),
    }
}

/// `DELETE …/gateway/signins/{id}`: the host stops waiting for it.
pub(super) async fn signin_cancel(State(code): State<Arc<Code>>, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<axum::http::StatusCode> {
    let (o, p) = person(&code, &caller, &owner)?;
    let (_, host) = host_of(&code, &o)?;
    let by = super::api::sender(&caller);
    own_signin(&code, &host, &p, &by, &id).await?;
    match ask(&code, &host, &by, Command::GatewaySigninCancel { id: id.clone() }).await {
        Reply::Ok => {
            gateway_people::release_signin(&code, &o.id, &id);
            Ok(axum::http::StatusCode::NO_CONTENT)
        }
        other => Err(command_error(&host.name, other)),
    }
}

/// The account as the host has it now, when it's the caller's to change: they connected it, or
/// they manage the gateway. Anyone else's is a 403; to someone out of the org ([`former`]), any
/// account they didn't connect is a 404, told from the host's last `hello` before it's woken.
async fn own_account(code: &Code, host: &MachineRow, o: &Owner, p: &Person, by: &str, account: &str, gone: bool) -> Result<GatewayAccount> {
    if gone && !reported(host).is_some_and(|g| g.accounts.iter().any(|a| a.id == account && p.connected(a))) {
        return Err(Error::NotFound(format!("account {account}")));
    }
    let found = status(code, host, by, Reach::Wake).await?.accounts.into_iter().find(|a| a.id == account);
    let Some(a) = found else { return Err(Error::NotFound(format!("account {account}"))) };
    if gone && !p.connected(&a) {
        return Err(Error::NotFound(format!("account {account}")));
    }
    if !p.manages && !p.connected(&a) {
        return Err(Error::Forbidden(format!("only whoever connected it, or {}'s admins, change an account", o.name)));
    }
    Ok(a)
}

/// Whether `caller` is one of the owner's people, or someone who left it ([`former`]).
fn account_actor(code: &Code, caller: &Caller, owner: &str) -> Result<(Owner, Person, bool)> {
    match person(code, caller, owner) {
        Ok((o, p)) => Ok((o, p, false)),
        Err(_) => former(code, caller, owner).map(|(o, p)| (o, p, true)),
    }
}

/// `PATCH …/gateway/accounts/{account} GatewayAccountSet`: paused (no request goes to it; it stays
/// signed in) or resumed. Whoever connected it may, in the org or not.
pub(super) async fn account_set(State(code): State<Arc<Code>>, caller: Caller, Path((owner, account)): Path<(String, String)>, Body(b): Body) -> Result<Json<GatewayAccount>> {
    let (o, p, gone) = account_actor(&code, &caller, &owner)?;
    let want: GatewayAccountSet = serde_json::from_value(b).map_err(|e| Error::Invalid(format!("invalid account: {e}")))?;
    let (_, host) = host_of(&code, &o)?;
    let by = super::api::sender(&caller);
    let mut a = own_account(&code, &host, &o, &p, &by, &account, gone).await?;
    match ask(&code, &host, &by, Command::GatewayAccountPause { account, paused: want.paused }).await {
        Reply::Ok => {
            if want.paused && a.state != AccountState::SignedOut {
                a.state = AccountState::Paused;
            } else if a.state == AccountState::Paused {
                a.state = AccountState::Ready;
            }
            Ok(Json(a))
        }
        other => Err(command_error(&host.name, other)),
    }
}

/// `DELETE …/gateway/accounts/{account}`: signed out of the gateway, its tokens deleted on the host.
/// Whoever connected it may, in the org or not.
pub(super) async fn account_remove(State(code): State<Arc<Code>>, caller: Caller, Path((owner, account)): Path<(String, String)>) -> Result<axum::http::StatusCode> {
    let (o, p, gone) = account_actor(&code, &caller, &owner)?;
    let (_, host) = host_of(&code, &o)?;
    let by = super::api::sender(&caller);
    own_account(&code, &host, &o, &p, &by, &account, gone).await?;
    match ask(&code, &host, &by, Command::GatewayAccountRemove { account }).await {
        Reply::Ok => Ok(axum::http::StatusCode::NO_CONTENT),
        other => Err(command_error(&host.name, other)),
    }
}
