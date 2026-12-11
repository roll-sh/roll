//! Sign-ins in progress: at most [`MAX_WAITING`] at once, each waiting at most
//! [`providers::SIGNIN_MAX`]. A device sign-in is polled by a task of its own until the provider
//! answers; a browser one waits for the pasted address. Finished ones are remembered
//! [`KEEP_FINISHED`] for `gateway.signin.status`. What a sign-in holds (a PKCE verifier, a device
//! code) is memory only and wiped when it ends.

use super::providers::{self, Polled, Started};
use super::oauth;
use crate::{Gateway, Secret, now_ms};
use agent_proto::{GatewaySignin, GatewaySigninStatus, SigninFlow, SigninState, SubscriptionProvider as P};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use zeroize::Zeroizing;

/// Sign-ins waiting at once.
pub const MAX_WAITING: usize = 16;
/// A finished sign-in's answer is kept this long (ms).
const KEEP_FINISHED: u64 = 600_000;
/// A browser sign-in waits this long for its address (ms).
const BROWSER_WAIT: u64 = 900_000;

/// Why a sign-in step failed.
#[derive(Debug, thiserror::Error)]
pub enum SigninError {
    #[error("no such sign-in")]
    NotFound,
    #[error("{0}")]
    Invalid(String),
}

struct Session {
    provider: P,
    /// Who it's for (a roll user id): the account it makes is theirs.
    added_by: Option<String>,
    expires_at: u64,
    state: SigninState,
    account: Option<String>,
    error: Option<String>,
    /// A browser sign-in's PKCE verifier and state.
    browser: Option<(Zeroizing<String>, String)>,
    /// A device sign-in's poller.
    task: Option<tokio::task::AbortHandle>,
    finished_at: Option<u64>,
}

impl Session {
    fn status(&self, id: &str) -> GatewaySigninStatus {
        GatewaySigninStatus { id: id.to_string(), state: self.state, account: self.account.clone(), error: self.error.clone(), added_by: self.added_by.clone() }
    }

    fn end(&mut self, state: SigninState, account: Option<String>, error: Option<String>, now: u64) {
        self.state = state;
        self.account = account;
        self.error = error;
        self.browser = None;
        self.finished_at = Some(now);
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

#[derive(Default)]
pub(crate) struct Signins {
    map: Mutex<HashMap<String, Session>>,
}

impl Signins {
    /// Ends sign-ins that waited too long, and forgets finished ones after a while.
    fn tidy(map: &mut HashMap<String, Session>, now: u64) {
        for s in map.values_mut() {
            if s.state == SigninState::Waiting && now >= s.expires_at {
                s.end(SigninState::Expired, None, Some("the sign-in waited too long: start again".into()), now);
            }
        }
        map.retain(|_, s| s.finished_at.is_none_or(|t| now.saturating_sub(t) < KEEP_FINISHED));
    }

    /// Stops every sign-in (the gateway is going away).
    pub fn stop_all(&self) {
        let now = now_ms();
        for s in self.map.lock().unwrap().values_mut() {
            if s.state == SigninState::Waiting {
                s.end(SigninState::Failed, None, Some("the gateway stopped".into()), now);
            }
        }
    }
}

impl Gateway {
    /// Starts signing an account of `provider` in (`flow`: its default when unset), for `added_by`
    /// (a roll user id).
    pub async fn signin_start(&self, provider: P, flow: Option<SigninFlow>, added_by: Option<String>) -> Result<GatewaySignin, SigninError> {
        let flow = flow.unwrap_or(provider.flows()[0]);
        if !provider.flows().contains(&flow) {
            return Err(SigninError::Invalid(format!("{} signs in with a {}", provider.label(), if provider.flows()[0] == SigninFlow::Device { "device code" } else { "browser" })));
        }
        {
            let mut map = self.inner.signins.map.lock().unwrap();
            Signins::tidy(&mut map, now_ms());
            if map.values().filter(|s| s.state == SigninState::Waiting).count() >= MAX_WAITING {
                return Err(SigninError::Invalid(format!("{MAX_WAITING} sign-ins are waiting already: finish or cancel one")));
            }
        }
        let hosts = self.hosts();
        let started = providers::start(&self.inner.net, &hosts, provider, flow).await.map_err(SigninError::Invalid)?;
        let id = oauth::random_id("gws_");
        let now = now_ms();
        let (answer, session) = match started {
            Started::Browser { url, verifier, state } => {
                let expires_at = now + BROWSER_WAIT;
                let answer = GatewaySignin { id: id.clone(), provider, flow, url, code: None, expires_at };
                (answer, Session { provider, added_by, expires_at, state: SigninState::Waiting, account: None, error: None, browser: Some((verifier, state)), task: None, finished_at: None })
            }
            Started::Device { url, code, poll, expires_in, interval } => {
                let expires_at = now + expires_in * 1000;
                let answer = GatewaySignin { id: id.clone(), provider, flow, url, code: Some(code), expires_at };
                let task = spawn_poll(Arc::downgrade(&self.inner), id.clone(), provider, added_by.clone(), poll, interval, expires_at);
                (answer, Session { provider, added_by, expires_at, state: SigninState::Waiting, account: None, error: None, browser: None, task: Some(task), finished_at: None })
            }
        };
        self.inner.signins.map.lock().unwrap().insert(id, session);
        Ok(answer)
    }

    /// Finishes a browser sign-in with what the person pasted (opened from its sealed box by the
    /// daemon): exchanges the code and stores the account.
    pub async fn signin_finish(&self, id: &str, pasted: &Secret) -> Result<GatewaySigninStatus, SigninError> {
        let (provider, verifier, state, added_by) = {
            let mut map = self.inner.signins.map.lock().unwrap();
            Signins::tidy(&mut map, now_ms());
            let s = map.get_mut(id).ok_or(SigninError::NotFound)?;
            if s.state != SigninState::Waiting {
                return Ok(s.status(id));
            }
            let Some((verifier, state)) = s.browser.clone() else {
                return Err(SigninError::Invalid("a device sign-in finishes on its own: ask its status".into()));
            };
            (s.provider, verifier, state, s.added_by.clone())
        };
        let (code, pasted_state) = oauth::parse_pasted(pasted.expose()).map_err(SigninError::Invalid)?;
        if pasted_state.as_deref().is_some_and(|s| s != state) {
            return Err(SigninError::Invalid("that address is from another sign-in: paste the one from this one".into()));
        }
        let result = providers::finish_browser(&self.inner.net, &self.hosts(), provider, &code, &state, &verifier).await;
        let now = now_ms();
        let outcome = match result {
            Ok(signed) => self.inner.accounts.add(provider, signed, now, added_by).map_err(|e| format!("{e:#}")),
            Err(e) => Err(e),
        };
        let mut map = self.inner.signins.map.lock().unwrap();
        let s = map.get_mut(id).ok_or(SigninError::NotFound)?;
        match outcome {
            Ok(account) => s.end(SigninState::Done, Some(account), None, now),
            // A code that was refused can't be tried again: the person starts over.
            Err(e) => s.end(SigninState::Failed, None, Some(oauth::clip(&e, 300)), now),
        }
        Ok(s.status(id))
    }

    pub fn signin_status(&self, id: &str) -> Option<GatewaySigninStatus> {
        let mut map = self.inner.signins.map.lock().unwrap();
        Signins::tidy(&mut map, now_ms());
        map.get(id).map(|s| s.status(id))
    }

    /// Stops waiting for a sign-in. `false`: no such sign-in.
    pub fn signin_cancel(&self, id: &str) -> bool {
        let mut map = self.inner.signins.map.lock().unwrap();
        match map.get_mut(id) {
            Some(s) => {
                if s.state == SigninState::Waiting {
                    s.end(SigninState::Failed, None, Some("cancelled".into()), now_ms());
                }
                true
            }
            None => false,
        }
    }
}

fn spawn_poll(inner: Weak<crate::Inner>, id: String, provider: P, added_by: Option<String>, poll: providers::Poll, interval: u64, expires_at: u64) -> tokio::task::AbortHandle {
    tokio::spawn(async move {
        let mut wait = Duration::from_secs(interval.max(1));
        loop {
            tokio::time::sleep(wait).await;
            let Some(inner) = inner.upgrade() else { return };
            if now_ms() >= expires_at {
                finish(&inner.signins, &id, SigninState::Expired, None, Some("the code expired: start again".into()));
                return;
            }
            let hosts = inner.hosts.lock().unwrap().clone();
            match providers::poll(&inner.net, &hosts, provider, &poll).await {
                Polled::Pending => {}
                Polled::SlowDown => wait += Duration::from_secs(5),
                Polled::Done(signed) => {
                    let done = inner.accounts.add(provider, *signed, now_ms(), added_by).map_err(|e| format!("{e:#}"));
                    match done {
                        Ok(account) => finish(&inner.signins, &id, SigninState::Done, Some(account), None),
                        Err(e) => finish(&inner.signins, &id, SigninState::Failed, None, Some(e)),
                    }
                    return;
                }
                Polled::Failed(e) => {
                    finish(&inner.signins, &id, SigninState::Failed, None, Some(oauth::clip(&e, 300)));
                    return;
                }
            }
        }
    })
    .abort_handle()
}

fn finish(signins: &Signins, id: &str, state: SigninState, account: Option<String>, error: Option<String>) {
    let mut map = signins.map.lock().unwrap();
    if let Some(s) = map.get_mut(id)
        && s.state == SigninState::Waiting
    {
        // Not `end`: it would abort this very task before it returns.
        s.task = None;
        s.end(state, account, error, now_ms());
    }
}
