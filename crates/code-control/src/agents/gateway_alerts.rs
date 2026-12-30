//! What's wrong with an owner's gateway accounts, as its notifications hear it
//! (docs/notifications.md; docs/code/gateway.md, "When an account stops working"): an account
//! whose sign-in ended, one its provider keeps refusing, and a provider with no account left.
//!
//! Decided here from what the gateway's machine says of its accounts each time that changes, and
//! handed over whole ([`roll_notify::Notify::sync`]): what's fixed, removed, paused or moved away
//! is over by not being in it. A cooling account, one that failed for a moment and one somebody
//! paused are nobody's problem.

use super::{gateway::plan, store};
use crate::Code;
use agent_proto::{AccountState, GatewayAccount, GatewayInfo, SubscriptionProvider, UpstreamKind};
use roll_notify::{GATEWAY_NO_ACCOUNT, GATEWAY_REFUSED, GATEWAY_SIGNED_OUT, Notice};
use std::sync::Arc;

/// Every key here starts with it, then the owner: an account may have several owners' gateways.
const SOURCE: &str = "gateway:";
/// A provider without an account for a moment (one signs in again right away) is told to nobody.
const NONE_LEFT_WAIT_MS: i64 = 60_000;

impl Code {
    /// Where notifications go (rolld's). Without it nobody is told.
    pub fn set_notify(&self, n: Arc<roll_notify::Notify>) {
        let _ = self.notify.set(n);
    }

    /// Look at the owner's gateway as its machine last described it, and tell what changed.
    pub(crate) fn gateway_looked_at(&self, owner_id: &str) {
        let Some(notify) = self.notify.get() else { return };
        let told = || -> anyhow::Result<()> {
            let account = self.sandbox_account(owner_id, None).map_err(anyhow::Error::msg)?;
            // The operator's own has nobody to tell.
            if !account.starts_with("org_") && !account.starts_with("usr_") {
                return Ok(());
            }
            let db = self.db.sql();
            let host = plan(db, owner_id)?.map(|p| store::machine(db, &p.host.0)).transpose()?.flatten();
            let info = host.as_ref().filter(|h| !h.revoked && h.owner_id == owner_id).and_then(|h| h.info.as_ref()?.settings.as_ref()?.gateway.as_deref());
            let source = format!("{SOURCE}{owner_id}:");
            // "Your model access", where whoever connected an account signs it in again.
            let page = format!("/dashboard?model-access={}", self.db.owner_by_id(owner_id)?.map(|o| o.name).unwrap_or_default());
            let person = |id: &str| -> Option<String> {
                if id.starts_with("usr_") { Some(id.into()) } else { self.sandbox_account(id, None).ok().filter(|a| a.starts_with("usr_")) }
            };
            Ok(notify.sync(&account, &source, &info.map(|i| wrong(i, &source, &page, person)).unwrap_or_default())?)
        };
        if let Err(e) = told() {
            tracing::warn!(owner = %owner_id, error = %format!("{e:#}"), "telling what's wrong with a gateway's accounts");
        }
    }
}

/// The provider's own API key is on the gateway too, so its models still answer.
fn has_key(info: &GatewayInfo, p: SubscriptionProvider) -> bool {
    let kind = match p {
        SubscriptionProvider::Claude => UpstreamKind::Anthropic,
        SubscriptionProvider::Codex => UpstreamKind::Openai,
        _ => return false,
    };
    info.settings.upstreams.iter().any(|u| u.kind == kind && !u.disabled)
}

fn wrong(info: &GatewayInfo, source: &str, page: &str, person: impl Fn(&str) -> Option<String>) -> Vec<Notice> {
    let ended = |a: &GatewayAccount| a.state == AccountState::SignedOut;
    let refused = |a: &GatewayAccount| a.refused_since.is_some() && a.state != AccountState::Paused;
    let called = |a: &GatewayAccount| a.email.clone().or_else(|| a.label.clone()).map(|n| format!("The account: {n}"));
    let mut out = Vec::new();
    for p in SubscriptionProvider::ALL {
        let all: Vec<&GatewayAccount> = info.accounts.iter().filter(|a| a.provider == p).collect();
        let bad: Vec<&GatewayAccount> = all.iter().copied().filter(|a| ended(a) || refused(a)).collect();
        let name = p.label();
        let none = !bad.is_empty() && all.iter().all(|a| ended(a) || refused(a) || a.state == AccountState::Paused) && !has_key(info, p);
        if none {
            let fix = if bad.iter().all(|a| ended(a)) { "Sign in again" } else { "Check its plan with the provider, or sign in again" };
            out.push(Notice {
                topic: &GATEWAY_NO_ACCOUNT,
                key: format!("{source}none:{}", p.id()),
                title: format!("No {name} account works on your model gateway"),
                text: format!("Requests for its models fail until one does. {fix}, or connect another account."),
                detail: bad.first().filter(|_| bad.len() == 1).and_then(|a| called(a)),
                path: page.into(),
                people: bad.iter().filter_map(|a| person(a.added_by.as_deref()?)).collect(),
                admins: true,
                wait_ms: NONE_LEFT_WAIT_MS,
            });
            // The only one there is: that says it already.
            if all.len() == 1 {
                continue;
            }
        }
        for a in bad {
            let (topic, title, text) = if ended(a) {
                (&GATEWAY_SIGNED_OUT, format!("A {name} account needs a new sign-in"), "Its sign-in ended, so your model gateway stopped using it.")
            } else {
                (&GATEWAY_REFUSED, format!("A {name} account keeps being refused"), "The provider turns down every request your model gateway sends with it. Its plan may have ended.")
            };
            let others = if none { "" } else { " Requests go to what else is connected meanwhile." };
            out.push(Notice {
                topic,
                key: format!("{source}{}:{}", topic.id, a.id),
                title,
                text: format!("{text}{others}"),
                detail: called(a),
                path: page.into(),
                people: a.added_by.as_deref().and_then(&person).into_iter().collect(),
                admins: false,
                wait_ms: 0,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_proto::GatewaySettings;

    fn account(id: &str, state: AccountState, refused_since: Option<u64>) -> GatewayAccount {
        GatewayAccount {
            id: id.into(),
            provider: SubscriptionProvider::Claude,
            label: None,
            email: Some(format!("{id}@example.com")),
            state,
            error: None,
            cooling_until: None,
            refused_since,
            created_at: 1,
            added_by: Some("own_ada".into()),
        }
    }

    fn told(accounts: Vec<GatewayAccount>) -> Vec<(&'static str, String)> {
        let info = GatewayInfo { settings: GatewaySettings::default(), keys: vec![], clients: vec![], run: Default::default(), signins: vec![], accounts };
        let all = wrong(&info, "gateway:own_acme:", "/dashboard?model-access=acme", |_| Some("usr_ada".into()));
        assert!(all.iter().all(|n| !format!("{} {}", n.title, n.text).contains('@') && n.key.starts_with("gateway:own_acme:")), "{all:?}");
        all.into_iter().map(|n| (n.topic.id, n.people.join(","))).collect()
    }

    /// Only what somebody has to do something about, each once.
    #[test]
    fn only_what_needs_somebody_is_wrong() {
        use AccountState::*;
        let ada = || "usr_ada".to_string();
        assert!(told(vec![account("a", Ready, None), account("b", Cooling, None), account("c", Failed, None), account("d", Paused, Some(1))]).is_empty());
        assert_eq!(told(vec![account("a", Ready, None), account("b", SignedOut, None), account("c", Ready, Some(1))]), [("gateway.signed_out", ada()), ("gateway.refused", ada())]);
        // Its only account: one message, not two.
        assert_eq!(told(vec![account("a", SignedOut, None)]), [("gateway.no_account", ada())]);
        assert_eq!(told(vec![account("a", SignedOut, None), account("b", Paused, None)]).len(), 2);
    }
}
