//! Moving the gateway to another machine (docs/code/gateway.md, "Moving it"): the subscription
//! accounts as the old machine's daemon reads them for the box it seals to the new machine
//! ([`Gateway::export_accounts`]), and taken in there ([`Gateway::import_accounts`]). A
//! [`MovingAccount`] holds a sign-in's tokens: it's only ever serialized into that box, and its
//! `Debug` shows none of them.

use crate::Gateway;
use crate::subscription::providers::{Signed, Tokens, Who};
use agent_proto::{MoveLeft, SubscriptionProvider as P};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// An account as it moves: who it is, and its sign-in as the store keeps it (JSON).
#[derive(Serialize, Deserialize)]
pub struct MovingAccount {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The provider's own id for it (signing the same account in again replaces it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub tokens: Zeroizing<String>,
    /// Who connected it (a roll user id), and whether it's paused: it stays theirs, as it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_by: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
}

impl std::fmt::Debug for MovingAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MovingAccount").field("provider", &self.provider).field("email", &self.email).finish_non_exhaustive()
    }
}

/// "Claude (ada@example.com)": an account as a move names what it couldn't carry.
fn named(provider: &str, who: Option<&str>) -> String {
    let name = P::parse(provider).map_or(provider, |p| p.label());
    match who {
        Some(w) => format!("{name} ({w})"),
        None => name.to_string(),
    }
}

impl Gateway {
    /// The accounts that move, and the ones that don't with why: a signed-out account's sign-in
    /// is spent (its provider refused to renew it), so it's signed in again where the gateway goes.
    pub fn export_accounts(&self) -> anyhow::Result<(Vec<MovingAccount>, Vec<MoveLeft>)> {
        let mut moving = Vec::new();
        let mut left = Vec::new();
        for a in self.inner.store.accounts()? {
            if a.signed_out.is_some() {
                left.push(MoveLeft { what: named(&a.provider, a.email.as_deref().or(a.label.as_deref())), why: "it was signed out: sign in again".into() });
                continue;
            }
            moving.push(MovingAccount { provider: a.provider, label: a.label, email: a.email, key: a.key, tokens: a.tokens, added_by: a.added_by, paused: a.paused });
        }
        Ok((moving, left))
    }

    /// Takes moved accounts in beside any here (the same account again replaces its sign-in, as
    /// signing it in again would). How many it took, and what it couldn't with why.
    pub async fn import_accounts(&self, accounts: Vec<MovingAccount>) -> (u32, Vec<MoveLeft>) {
        let mut took = 0;
        let mut left = Vec::new();
        for a in accounts {
            let what = named(&a.provider, a.email.as_deref().or(a.label.as_deref()));
            let Some(provider) = P::parse(&a.provider) else {
                left.push(MoveLeft { what, why: "this machine's roll doesn't know its provider: update roll there and sign in again".into() });
                continue;
            };
            let Ok(tokens) = serde_json::from_str::<Tokens>(&a.tokens) else {
                left.push(MoveLeft { what, why: "its sign-in didn't read: sign in again".into() });
                continue;
            };
            let signed = Signed { tokens, who: Who { label: a.label, email: a.email, key: a.key } };
            match self.inner.accounts.add(provider, signed, crate::now_ms(), a.added_by) {
                Ok(id) => {
                    took += 1;
                    if a.paused && let Err(e) = self.inner.accounts.pause(&id, true).await {
                        tracing::warn!(account = %id, "gateway: a moved account wasn't paused again: {e:#}");
                    }
                }
                Err(e) => left.push(MoveLeft { what, why: format!("{e:#}") }),
            }
        }
        (took, left)
    }
}
