//! Allowed domains (docs/accounts.md, "Who can sign in"): while roll is tested inside one
//! company, only addresses at its domains have accounts that work.
//!
//! - With domains listed, an address anywhere else is never added, never gets a sign-in mail and
//!   never gets a session; an account that has one stops, sessions and tokens alike, until the
//!   list takes its domain again. The gate asks on every request ([`Accounts::resolve`],
//!   [`Accounts::person`]), so a change holds at once.
//! - `open` lets anyone at a listed domain join at their first sign-in, by a link or code mailed
//!   to them or by Google when its Workspace vouches for the domain. Off, only people an admin
//!   added do.
//! - `beta` lets anyone else ask to join (`beta.rs`): an admin lets each of them in, whatever their
//!   domain, so the list no longer stops anyone. It only says whose people `open` lets straight in.
//! - The operator's token is never held to it.

use crate::{Accounts, Error, Result};
use code_sql::OptionalExtension;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DomainPolicy {
    /// The only domains whose addresses sign in (none listed: any address).
    #[serde(default)]
    pub domains: Vec<String>,
    /// Anyone at a listed domain gets an account at their first sign-in.
    #[serde(default)]
    pub open: bool,
    /// Anyone can ask to join, and an admin lets them in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub beta: bool,
}

/// How many domains a policy lists at most.
const MAX_DOMAINS: usize = 50;

impl DomainPolicy {
    /// Whether `email` (as roll keeps addresses: lower case) may have an account that works: any
    /// address in the beta, else one at a listed domain.
    pub fn allows(&self, email: &str) -> bool {
        self.beta || self.at_listed(email)
    }

    fn at_listed(&self, email: &str) -> bool {
        self.domains.is_empty() || email.rsplit_once('@').is_some_and(|(_, d)| self.domains.iter().any(|a| a == d))
    }

    /// Whether someone at `email` with no account and no invite may join now.
    pub(crate) fn joins(&self, email: &str) -> bool {
        self.open && !self.domains.is_empty() && self.at_listed(email)
    }

    /// The refusal someone signing in from outside the list gets: that the address can't, and that's
    /// all a stranger is told (which domains are let in is the admins' to know).
    pub(crate) fn refusal(&self) -> Error {
        Error::Forbidden("that address can't sign in to this roll: ask one of its admins".into(), "domain_not_allowed")
    }

    /// The same refusal for an admin adding someone, or a member moving their address: it names
    /// the domains.
    pub(crate) fn refusal_naming(&self) -> Error {
        let list: Vec<String> = self.domains.iter().map(|d| format!("@{d}")).collect();
        Error::Forbidden(format!("only {} addresses can sign in for now (Who can sign in, on Testers)", list.join(", ")), "domain_not_allowed")
    }

    fn checked(mut self) -> Result<Self> {
        let bad = |why: String| Error::BadRequest(why, Some("domains"));
        let mut out: Vec<String> = Vec::new();
        for d in &self.domains {
            let d = d.trim().trim_start_matches('@').to_ascii_lowercase();
            let label = |l: &str| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && !l.starts_with('-') && !l.ends_with('-');
            if d.len() > 253 || d.split('.').count() < 2 || !d.split('.').all(label) {
                return Err(bad(format!("{d:?} isn't an email domain (roll.sh)")));
            }
            if !out.contains(&d) {
                out.push(d);
            }
        }
        if out.len() > MAX_DOMAINS {
            return Err(bad(format!("at most {MAX_DOMAINS} domains")));
        }
        if self.open {
            if out.is_empty() {
                return Err(bad("list the domains whose people can join: without one, anyone on the internet could".into()));
            }
            if let Some(d) = out.iter().find(|d| crate::sso::PUBLIC_MAIL.contains(&d.as_str())) {
                return Err(bad(format!("{d} is a public mail domain: anyone can have an address there, so its people join only when added")));
            }
        }
        self.domains = out;
        Ok(self)
    }
}

impl Accounts {
    pub fn domain_policy(&self) -> Result<DomainPolicy> {
        let raw = self.db.read(|c| c.query_row("SELECT policy FROM domain_policy WHERE id = 1", (), |r| r.get::<_, String>(0)).optional())?;
        Ok(raw.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
    }

    /// The policy as admin `by` sets it (`None`: the operator's token, which it never holds). An
    /// admin's own address must stay on the list, or saving it would end their session.
    pub fn set_domain_policy(&self, p: DomainPolicy, by: Option<&str>) -> Result<DomainPolicy> {
        let p = p.checked()?;
        if let Some(admin) = by
            && !p.allows(&self.user(admin)?.email)
        {
            return Err(Error::BadRequest("that list leaves out your own address: add its domain, or you'd be signed out by saving it".into(), Some("lockout")));
        }
        let s = serde_json::to_string(&p).map_err(|e| Error::Internal(e.to_string()))?;
        self.db.write(|c| c.execute("INSERT INTO domain_policy (id, policy) VALUES (1, ?) ON CONFLICT (id) DO UPDATE SET policy = excluded.policy", [s.as_str()]))?;
        Ok(p)
    }

    /// Refused when `email` is outside the allowed domains.
    pub(crate) fn domain_ok(&self, email: &str) -> Result<()> {
        let p = self.domain_policy()?;
        if p.allows(email) { Ok(()) } else { Err(p.refusal()) }
    }

    /// [`Self::domain_ok`] for someone who may know the list (an admin, a member): it's named.
    pub(crate) fn domain_ok_naming(&self, email: &str) -> Result<()> {
        let p = self.domain_policy()?;
        if p.allows(email) { Ok(()) } else { Err(p.refusal_naming()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_policy_lists_whole_domains() {
        let p = DomainPolicy { domains: vec![" @Roll.SH ".into(), "roll.sh".into()], open: true, beta: false }.checked().unwrap();
        assert_eq!(p.domains, ["roll.sh"]);
        assert!(p.allows("ada@roll.sh") && p.joins("ada@roll.sh"));
        // A domain is the whole of what follows the `@`: no subdomain and no look-alike passes.
        for other in ["ada@mail.roll.sh", "ada@notroll.sh", "ada@roll.sh.evil.example", "roll.sh@example.com"] {
            assert!(!p.allows(other), "{other}");
        }
        assert!(DomainPolicy::default().allows("anyone@example.com") && !DomainPolicy::default().joins("anyone@example.com"));
        for (domains, open) in [(vec![], true), (vec!["gmail.com".to_string()], true), (vec!["roll".to_string()], false)] {
            assert!(DomainPolicy { domains, open, beta: false }.checked().is_err());
        }
    }
}
