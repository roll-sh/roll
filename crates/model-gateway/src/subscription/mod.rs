//! Subscription upstreams (docs/code/gateway.md, "Subscriptions"): the owner's own plan
//! sign-ins (Claude, ChatGPT through Codex, GitHub Copilot, Kimi, xAI, Meta, Gemini through a
//! Google account's Code Assist, Antigravity and Devin), held by the gateway on its host and used
//! one per request. Antigravity and Devin go out as their own clients, at the owner's request
//! ([`disguise`]); every other provider sees roll.
//!
//! - **Sign-ins** ([`signin`]): `gateway.signin.start` asks the provider for a device code (the
//!   gateway then polls until the person says yes) or makes a browser sign-in's address (the
//!   person pastes back where their browser was sent, sealed to the host). Each provider's steps
//!   are [`providers`].
//! - **Accounts** ([`Accounts`]): kept in `gateway.db` (mode 0600) on the host, and nowhere else:
//!   never in a reply, `hello`, a log line or an error. `Debug` shows no token. Several per
//!   provider; signing the same account in again replaces its tokens.
//! - **Renewal**: a token is renewed before it's used within [`REFRESH_LEAD`] of expiring (one
//!   renewal at a time per account), and a background sweep every [`SWEEP`] renews those
//!   expiring within [`SWEEP_LEAD`], so an idle account's refresh token stays fresh. A refresh the
//!   provider refuses signs the account out (`signed_out`, kept across restarts) until the person
//!   signs in again.
//! - **Choosing an account**: a session goes back to the account it started on (prompt caches),
//!   else the accounts take turns (round robin). One that answered 429 cools down for its
//!   `retry-after` or Google's `RetryInfo` ([`COOL_DEFAULT`] without one, at most
//!   [`COOL_MAX`]) and the request moves to the next account: the owner chose to pool their
//!   sign-ins. One that answered 401/403 is
//!   renewed before its next use; [`FAIL_AFTER`] other failures in a row rest it [`FAIL_FOR`].
//!   Only when every account is cooling does the upstream itself cool down, and then (as for a
//!   key) no other upstream of its provider takes over.

pub mod disguise;
pub mod oauth;
pub mod providers;
mod signin;

pub use signin::SigninError;
pub(crate) use signin::Signins;

use crate::Gateway;
use crate::net::Net;
use crate::store::{Store, StoredAccount};
use agent_proto::{AccountState, GatewayAccount, SubscriptionProvider as P};
use oauth::Hosts;
use providers::{RefreshError, Signed, Tokens};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use zeroize::Zeroizing;

/// A token is renewed before a request when it expires within this.
pub const REFRESH_LEAD: Duration = Duration::from_secs(300);
/// The background sweep runs this often, renewing tokens that expire within [`SWEEP_LEAD`].
pub const SWEEP: Duration = Duration::from_secs(300);
pub const SWEEP_LEAD: Duration = Duration::from_secs(900);
/// A 429 without `retry-after`.
pub const COOL_DEFAULT: Duration = Duration::from_secs(60);
/// A plan's limit can reset hours later.
pub const COOL_MAX: Duration = Duration::from_secs(6 * 3600);
pub const FAIL_AFTER: u32 = 3;
pub const FAIL_FOR: Duration = Duration::from_secs(60);
/// This many 401s and 403s in a row, over at least this long, with nothing served in between: the
/// provider refuses the account itself (its plan ended), not one request or a token just renewed.
const REFUSED_AFTER: u32 = 3;
const REFUSED_FOR: Duration = Duration::from_secs(5 * 60);
/// Accounts of one provider asked for their models at once, and how long each may take.
const LISTED_ACCOUNTS: usize = 8;
const LIST_ACCOUNT_TIMEOUT: Duration = Duration::from_secs(8);
/// Accounts on one gateway.
pub const MAX_ACCOUNTS: usize = 64;
const SESSIONS_MAX: usize = 10_000;
const SESSION_TTL: u64 = 3_600_000;

fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

/// Whose limit a 429 is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Limit {
    /// The account's: it takes no request until it resets.
    Account,
    /// One model's: the account still serves the others.
    Model,
    /// Neither: the provider turned this request away without naming a limit, so the account
    /// stays in its turn (one client's request never rests it for everyone's).
    Request,
}

/// Models one account remembers a limit of.
const MODEL_LIMITS: usize = 64;

#[derive(Default)]
struct Health {
    cooling_until: Option<u64>,
    /// Models at a limit of their own, until when.
    models: HashMap<String, u64>,
    failures: u32,
    failed_until: Option<u64>,
    last_error: Option<String>,
    /// Why the provider no longer takes the sign-in.
    signed_out: Option<String>,
    refreshing: bool,
    /// A 401/403: renew before the next use.
    stale: bool,
    /// 401s and 403s in a row, and since when: nothing served in between.
    refused: u32,
    refused_since: Option<u64>,
    /// Paused by whoever connected it (or someone who manages the gateway): never picked.
    paused: bool,
}

impl Health {
    /// Until when it takes nothing for `model` (`None`: for any).
    fn resting(&self, model: Option<&str>, now: u64) -> Option<u64> {
        let limited = model.and_then(|m| self.models.get(m).copied());
        [self.cooling_until, self.failed_until, limited].into_iter().flatten().filter(|t| now < *t).max()
    }

    fn refuse(&mut self, now: u64) {
        self.refused = self.refused.saturating_add(1);
        self.refused_since.get_or_insert(now);
    }

    /// Since when the provider refuses the account, once that's sure.
    fn refused_for_good(&self, now: u64) -> Option<u64> {
        self.refused_since.filter(|t| self.signed_out.is_none() && self.refused >= REFUSED_AFTER && now.saturating_sub(*t) >= ms(REFUSED_FOR))
    }
}

/// One signed-in account.
pub(crate) struct Account {
    pub id: String,
    pub provider: P,
    pub label: Option<String>,
    pub email: Option<String>,
    key: Option<String>,
    pub created_at: u64,
    /// Who connected it (a roll user id).
    pub added_by: Option<String>,
    tokens: tokio::sync::Mutex<Tokens>,
    health: Mutex<Health>,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account").field("id", &self.id).field("provider", &self.provider).finish_non_exhaustive()
    }
}

impl Account {
    /// Whether it can take a request for `model` now (`None`: for any).
    fn available(&self, model: Option<&str>, now: u64) -> bool {
        let h = self.health.lock().unwrap();
        !h.paused && h.signed_out.is_none() && h.resting(model, now).is_none()
    }

    fn info(&self, now: u64) -> GatewayAccount {
        let h = self.health.lock().unwrap();
        let cooling = h.cooling_until.filter(|t| now < *t);
        let state = if h.signed_out.is_some() {
            AccountState::SignedOut
        } else if h.paused {
            AccountState::Paused
        } else if h.refreshing {
            AccountState::Refreshing
        } else if cooling.is_some() {
            AccountState::Cooling
        } else if h.failed_until.is_some_and(|t| now < t) {
            AccountState::Failed
        } else {
            AccountState::Ready
        };
        let error = h.signed_out.clone().or_else(|| if matches!(state, AccountState::Ready | AccountState::Paused) { None } else { h.last_error.clone() });
        GatewayAccount {
            id: self.id.clone(),
            provider: self.provider,
            label: self.label.clone(),
            email: self.email.clone(),
            state,
            error,
            cooling_until: cooling,
            refused_since: h.refused_for_good(now),
            created_at: self.created_at,
            added_by: self.added_by.clone(),
        }
    }
}

/// Every account, their turns and sessions.
pub(crate) struct Accounts {
    store: Arc<Store>,
    list: RwLock<Vec<Arc<Account>>>,
    turn: Mutex<HashMap<P, usize>>,
    sessions: Mutex<HashMap<String, (String, u64)>>,
    changed: tokio::sync::watch::Sender<u64>,
}

fn stored(a: &Account, tokens: &Tokens, signed_out: Option<&str>) -> anyhow::Result<StoredAccount> {
    let paused = a.health.lock().unwrap().paused;
    Ok(StoredAccount {
        id: a.id.clone(),
        provider: a.provider.id().to_string(),
        label: a.label.clone(),
        email: a.email.clone(),
        key: a.key.clone(),
        created_at: a.created_at,
        signed_out: signed_out.map(str::to_string),
        tokens: Zeroizing::new(serde_json::to_string(tokens)?),
        added_by: a.added_by.clone(),
        paused,
    })
}

impl Accounts {
    pub fn load(store: Arc<Store>) -> anyhow::Result<Accounts> {
        let mut list = Vec::new();
        for s in store.accounts()? {
            let Some(provider) = P::parse(&s.provider) else {
                tracing::warn!(account = %s.id, "gateway: an account of a provider this roll doesn't know is left alone");
                continue;
            };
            let tokens: Tokens = match serde_json::from_str(&s.tokens) {
                Ok(t) => t,
                Err(_) => {
                    tracing::warn!(account = %s.id, "gateway: an account's stored sign-in doesn't read; it's left out");
                    continue;
                }
            };
            list.push(Arc::new(Account {
                id: s.id,
                provider,
                label: s.label,
                email: s.email,
                key: s.key,
                created_at: s.created_at,
                added_by: s.added_by,
                tokens: tokio::sync::Mutex::new(tokens),
                health: Mutex::new(Health { signed_out: s.signed_out, paused: s.paused, ..Default::default() }),
            }));
        }
        Ok(Accounts { store, list: RwLock::new(list), turn: Mutex::new(HashMap::new()), sessions: Mutex::new(HashMap::new()), changed: tokio::sync::watch::channel(0).0 })
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    pub fn watch(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub fn infos(&self, now: u64) -> Vec<GatewayAccount> {
        self.list.read().unwrap().iter().map(|a| a.info(now)).collect()
    }

    /// Whether `p` has an account that isn't signed out or paused.
    pub fn signed_in(&self, p: P) -> bool {
        self.list.read().unwrap().iter().any(|a| a.provider == p && {
            let h = a.health.lock().unwrap();
            h.signed_out.is_none() && !h.paused
        })
    }

    /// `p`'s accounts a request for `model` may try now, in order: the session's own first, then
    /// by turns.
    pub fn pick(&self, p: P, model: &str, session: Option<&str>, now: u64) -> Vec<Arc<Account>> {
        let all: Vec<Arc<Account>> = self.list.read().unwrap().iter().filter(|a| a.provider == p).cloned().collect();
        if all.is_empty() {
            return all;
        }
        let start = {
            let mut turn = self.turn.lock().unwrap();
            let t = turn.entry(p).or_default();
            let s = *t % all.len();
            *t = t.wrapping_add(1);
            s
        };
        let mut out: Vec<Arc<Account>> = all.iter().cycle().skip(start).take(all.len()).filter(|a| a.available(Some(model), now)).cloned().collect();
        let bound = session.and_then(|s| self.sessions.lock().unwrap().get(s).filter(|(_, at)| now.saturating_sub(*at) < SESSION_TTL).map(|(id, _)| id.clone()));
        if let Some(id) = bound
            && let Some(i) = out.iter().position(|a| a.id == id)
        {
            let a = out.remove(i);
            out.insert(0, a);
        }
        out
    }

    /// Until when every one of `p`'s accounts rests (for `model`; `None`: for any). `None`: one
    /// can take a request now, or none ever will by waiting.
    pub fn cooling(&self, p: P, model: Option<&str>, now: u64) -> Option<u64> {
        let list = self.list.read().unwrap();
        let mine = || list.iter().filter(|a| a.provider == p);
        if mine().any(|a| a.available(model, now)) {
            return None;
        }
        mine()
            .filter_map(|a| {
                let h = a.health.lock().unwrap();
                if h.signed_out.is_some() || h.paused { None } else { h.resting(model, now) }
            })
            .min()
    }

    /// The models `p`'s signed-in accounts may use, asked of the provider now (each account's
    /// plan may differ: all of them together). `None`: it wouldn't say.
    pub async fn list_models(&self, p: P, net: &Net, hosts: &Hosts) -> Option<Vec<String>> {
        let mine: Vec<Arc<Account>> = self.list.read().unwrap().iter().filter(|a| a.provider == p).cloned().collect();
        let usable = mine.iter().filter(|a| {
            let h = a.health.lock().unwrap();
            h.signed_out.is_none() && !h.paused
        });
        let asked = usable.take(LISTED_ACCOUNTS).map(|a| async move {
            let tokens = self.tokens(a, net, hosts, REFRESH_LEAD).await?;
            tokio::time::timeout(LIST_ACCOUNT_TIMEOUT, providers::list(net, hosts, p, &tokens)).await.map_err(|_| "no answer".to_string())?
        });
        let mut out: Vec<String> = Vec::new();
        for answer in futures_util::future::join_all(asked).await {
            match answer {
                Ok(models) => {
                    for m in models.into_iter().flatten() {
                        if !out.contains(&m) {
                            out.push(m);
                        }
                    }
                }
                Err(e) => tracing::info!(provider = p.id(), "gateway: listing its models: {e}"),
            }
        }
        (!out.is_empty()).then_some(out)
    }

    pub fn bind(&self, session: &str, account: &str, now: u64) {
        let mut map = self.sessions.lock().unwrap();
        if map.len() >= SESSIONS_MAX && !map.contains_key(session) {
            map.retain(|_, (_, at)| now.saturating_sub(*at) < SESSION_TTL);
            if map.len() >= SESSIONS_MAX {
                map.clear();
            }
        }
        map.insert(session.to_string(), (account.to_string(), now));
    }

    /// A finished sign-in: a new account, or an account signed in again (same provider and the
    /// provider's own id for it: it stays whoever's it was, paused or not). Its id. `added_by`:
    /// who it's for (a roll user id).
    pub fn add(&self, p: P, signed: Signed, now: u64, added_by: Option<String>) -> anyhow::Result<String> {
        let Signed { tokens, who } = signed;
        let existing = who.key.as_ref().and_then(|k| self.list.read().unwrap().iter().find(|a| a.provider == p && a.key.as_ref() == Some(k)).cloned());
        let account = match existing {
            Some(old) => Account {
                id: old.id.clone(),
                provider: p,
                label: who.label.or_else(|| old.label.clone()),
                email: who.email.or_else(|| old.email.clone()),
                key: old.key.clone(),
                created_at: old.created_at,
                added_by: old.added_by.clone().or(added_by),
                tokens: tokio::sync::Mutex::new(tokens),
                health: Mutex::new(Health { paused: old.health.lock().unwrap().paused, ..Health::default() }),
            },
            None => {
                if self.list.read().unwrap().len() >= MAX_ACCOUNTS {
                    anyhow::bail!("the gateway holds {MAX_ACCOUNTS} accounts already: remove one first");
                }
                Account {
                    id: oauth::random_id("gwa_"),
                    provider: p,
                    label: who.label,
                    email: who.email,
                    key: who.key,
                    created_at: now,
                    added_by,
                    tokens: tokio::sync::Mutex::new(tokens),
                    health: Mutex::new(Health::default()),
                }
            }
        };
        {
            let tokens = account.tokens.try_lock().expect("a new account's tokens aren't shared yet");
            self.store.account_put(&stored(&account, &tokens, None)?)?;
        }
        let account = Arc::new(account);
        let id = account.id.clone();
        {
            let mut list = self.list.write().unwrap();
            match list.iter().position(|a| a.id == id) {
                Some(i) => list[i] = account,
                None => list.push(account),
            }
        }
        self.bump();
        Ok(id)
    }

    /// Pauses an account (no request is sent to it; it stays signed in) or resumes it, kept across
    /// restarts. `false`: no such account.
    pub async fn pause(&self, id: &str, paused: bool) -> anyhow::Result<bool> {
        let Some(a) = self.list.read().unwrap().iter().find(|a| a.id == id).cloned() else { return Ok(false) };
        let tokens = a.tokens.lock().await;
        let signed_out = {
            let mut h = a.health.lock().unwrap();
            h.paused = paused;
            h.signed_out.clone()
        };
        self.store.account_put(&stored(&a, &tokens, signed_out.as_deref())?)?;
        drop(tokens);
        if paused {
            self.sessions.lock().unwrap().retain(|_, (acc, _)| acc != id);
        }
        self.bump();
        Ok(true)
    }

    pub fn remove(&self, id: &str) -> anyhow::Result<bool> {
        let removed = self.store.account_delete(id)?;
        self.list.write().unwrap().retain(|a| a.id != id);
        self.sessions.lock().unwrap().retain(|_, (a, _)| a != id);
        if removed {
            self.bump();
        }
        Ok(removed)
    }

    /// The account's tokens for a request now, renewed first when they're about to expire (or
    /// were refused). An error: it can't be used now.
    pub async fn tokens(&self, a: &Account, net: &Net, hosts: &Hosts, lead: Duration) -> Result<Tokens, String> {
        let mut tokens = a.tokens.lock().await;
        let now = crate::now_ms();
        let stale = std::mem::take(&mut a.health.lock().unwrap().stale);
        let due = tokens.expires_at.is_some_and(|t| t <= now + ms(lead));
        if (due || stale) && providers::refreshes(a.provider) {
            a.health.lock().unwrap().refreshing = true;
            self.bump();
            let mut next = tokens.clone();
            let result = providers::refresh(net, hosts, a.provider, &mut next).await;
            a.health.lock().unwrap().refreshing = false;
            match result {
                Ok(()) => {
                    if let Err(e) = self.store.account_put(&stored(a, &next, None).map_err(|e| e.to_string())?) {
                        tracing::warn!(account = %a.id, "gateway: storing a renewed sign-in: {e:#}");
                    }
                    *tokens = next;
                    let mut h = a.health.lock().unwrap();
                    h.last_error = None;
                    drop(h);
                    self.bump();
                }
                Err(RefreshError::Refused(why)) => {
                    let why = format!("sign in again: {}", oauth::clip(&why, 200));
                    if let Err(e) = self.store.account_put(&stored(a, &tokens, Some(&why)).map_err(|e| e.to_string())?) {
                        tracing::warn!(account = %a.id, "gateway: storing a signed-out account: {e:#}");
                    }
                    a.health.lock().unwrap().signed_out = Some(why.clone());
                    self.bump();
                    return Err(why);
                }
                Err(RefreshError::Failed(why)) => {
                    let why = oauth::clip(&why, 200);
                    a.health.lock().unwrap().last_error = Some(format!("renewing its sign-in: {why}"));
                    self.bump();
                    // A token that hasn't expired yet still works.
                    if tokens.expires_at.is_some_and(|t| t <= now) || stale {
                        return Err(format!("its sign-in couldn't be renewed: {why}"));
                    }
                }
            }
        }
        if a.health.lock().unwrap().signed_out.is_some() {
            return Err("it's signed out: sign in again".into());
        }
        Ok(tokens.clone())
    }

    pub fn ok(&self, a: &Account) {
        let mut h = a.health.lock().unwrap();
        let changed = h.failures > 0 || h.failed_until.is_some() || h.last_error.is_some() || h.refused > 0;
        h.failures = 0;
        h.refused = 0;
        h.refused_since = None;
        h.failed_until = None;
        h.last_error = None;
        drop(h);
        if changed {
            self.bump();
        }
    }

    pub fn rate_limited(&self, a: &Account, model: &str, limit: Limit, retry_after: Option<Duration>, now: u64) {
        let until = now + ms(retry_after.unwrap_or(COOL_DEFAULT).min(COOL_MAX));
        let mut h = a.health.lock().unwrap();
        match limit {
            Limit::Request => return,
            Limit::Account => h.cooling_until = Some(until),
            Limit::Model => {
                h.models.retain(|_, t| now < *t);
                if h.models.len() < MODEL_LIMITS || h.models.contains_key(model) {
                    h.models.insert(model.to_string(), until);
                }
            }
        }
        h.last_error = Some("429: rate limited".into());
        drop(h);
        self.bump();
    }

    /// A 401/403: renewed before its next use, and the request moves on.
    pub fn unauthorized(&self, a: &Account, why: &str, now: u64) {
        let mut h = a.health.lock().unwrap();
        h.stale = true;
        h.refuse(now);
        h.last_error = Some(oauth::clip(why, 300));
        drop(h);
        self.bump();
    }

    pub fn failed(&self, a: &Account, why: &str, now: u64) {
        let mut h = a.health.lock().unwrap();
        h.failures = h.failures.saturating_add(1);
        h.last_error = Some(oauth::clip(why, 300));
        if h.failures >= FAIL_AFTER {
            h.failed_until = Some(now + ms(FAIL_FOR));
            h.failures = 0;
        }
        drop(h);
        self.bump();
    }

    /// Renews every account whose token expires within `lead` (the background sweep).
    pub async fn sweep(&self, net: &Net, hosts: &Hosts, lead: Duration) {
        let now = crate::now_ms();
        let due: Vec<Arc<Account>> = self.list.read().unwrap().iter().filter(|a| providers::refreshes(a.provider)).cloned().collect();
        for a in due {
            if a.health.lock().unwrap().signed_out.is_some() {
                continue;
            }
            let expiring = a.tokens.lock().await.expires_at.is_some_and(|t| t <= now + ms(lead));
            if expiring && let Err(e) = self.tokens(&a, net, hosts, lead).await {
                tracing::info!(account = %a.id, provider = a.provider.id(), "gateway: an account's sign-in wasn't renewed: {e}");
            }
        }
    }
}

impl Gateway {
    /// The providers this gateway can sign into.
    pub fn signin_providers(&self) -> Vec<P> {
        P::ALL.to_vec()
    }

    /// The subscription accounts and their health (never a token).
    pub fn accounts(&self) -> Vec<GatewayAccount> {
        self.inner.accounts.infos(crate::now_ms())
    }

    /// Signs an account out: its tokens are deleted. `false`: no such account.
    pub fn remove_account(&self, id: &str) -> anyhow::Result<bool> {
        self.inner.accounts.remove(id)
    }

    /// Pauses an account or resumes it. `false`: no such account.
    pub async fn pause_account(&self, id: &str, paused: bool) -> anyhow::Result<bool> {
        self.inner.accounts.pause(id, paused).await
    }

    /// Whether `p` has an account that isn't signed out.
    pub fn signed_in(&self, p: P) -> bool {
        self.inner.accounts.signed_in(p)
    }

    /// Changes whenever an account is added, removed, renewed or changes health.
    pub fn watch_accounts(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.accounts.watch()
    }

    /// `gateway.test` for a subscription upstream: nothing is asked of the provider (a check
    /// would spend the plan's limits); it's ready when one of its accounts is. Its model count.
    pub(crate) fn check_subscription(&self, p: P) -> Result<u32, String> {
        let mine: Vec<GatewayAccount> = self.accounts().into_iter().filter(|a| a.provider == p).collect();
        if mine.is_empty() {
            return Err(format!("no {} account is signed in", p.label()));
        }
        if mine.iter().any(|a| matches!(a.state, AccountState::Ready | AccountState::Refreshing)) {
            let live = self.live();
            let models = self.inner.models.lock().unwrap();
            let listed = live.settings.upstreams.iter().filter(|u| u.provider == Some(p)).find_map(|u| models.get(&u.id)?.models.as_ref());
            return Ok(listed.map_or(providers::known_models(p).len(), Vec::len) as u32);
        }
        Err(mine.iter().find_map(|a| a.error.clone()).unwrap_or_else(|| format!("no {} account can take a request now", p.label())))
    }

    pub(crate) fn hosts(&self) -> Hosts {
        self.inner.hosts.lock().unwrap().clone()
    }

    /// Tests only: every provider's URLs go to `base` (a mock) instead of their own hosts.
    #[doc(hidden)]
    pub fn set_provider_base_for_tests(&self, base: Option<String>) {
        *self.inner.hosts.lock().unwrap() = Hosts::testing(base);
    }

    /// Tests only: the background sweep, now.
    #[doc(hidden)]
    pub async fn sweep_accounts_for_tests(&self, lead: Duration) {
        self.inner.accounts.sweep(&self.inner.net, &self.hosts(), lead).await;
    }
}

/// The background sweep, for as long as the gateway is there.
pub(crate) fn spawn_sweep(inner: std::sync::Weak<crate::Inner>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(SWEEP).await;
            let Some(inner) = inner.upgrade() else { return };
            let hosts = inner.hosts.lock().unwrap().clone();
            inner.accounts.sweep(&inner.net, &hosts, SWEEP_LEAD).await;
            // The providers' newest models, there before anyone asks.
            let gw = Gateway { inner };
            let live = gw.live();
            if live.settings.enabled {
                gw.ensure_lists(&live, crate::server::Lists::Subscriptions).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A burst of 401s (a token just expired) isn't a plan that ended; the same for minutes is.
    #[test]
    fn a_provider_refuses_an_account_only_after_a_while() {
        let mut h = Health::default();
        (0..5).for_each(|_| h.refuse(1_000));
        assert_eq!(h.refused_for_good(2_000), None);
        assert_eq!(h.refused_for_good(1_000 + ms(REFUSED_FOR)), Some(1_000));
        let mut once = Health::default();
        once.refuse(1_000);
        assert_eq!(once.refused_for_good(1_000 + ms(REFUSED_FOR)), None, "one refusal, however long ago");
    }
}
