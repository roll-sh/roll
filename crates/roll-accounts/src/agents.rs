//! Signing up from an AI agent (docs/accounts.md, "Signing up from an agent"): someone tells their
//! agent their address, roll mails them a code, they read it to the agent, and their account is
//! made with the agent connected. The agent's side is a device request (RFC 8628) that roll-access
//! keeps; what's added here is a second way to allow it than the browser.
//!
//! The code only ever makes an account. One that exists, or an invite waiting for the address (it
//! may claim an owner with things in it), is connected in the browser, by its person signed in:
//! the mail says so and carries no code. It carries no link either, or anyone could have roll mail
//! a stranger a link that lets them in.

use crate::domains::DomainPolicy;
use crate::{Accounts, CODE_TTL_MS, Error, MINUTE, Mail, Result, SENDS_PER_HOUR, mail, normalize_email, six_digits, twofactor};
use code_sql::{OptionalExtension, params};
use std::net::IpAddr;
use std::sync::Arc;

/// Where a device request is allowed (rolld: roll-access).
#[async_trait::async_trait]
pub trait Devices: Send + Sync {
    /// `person`, whose account was just made, lets in the device waiting on `user_code`, with all
    /// they may do. `Err` is why not, in words for them.
    async fn allow(&self, user_code: &str, person: roll_auth::SignedIn, ip: Option<IpAddr>) -> std::result::Result<(), String>;
}

/// The answer to a code that can't finish it: the person allows the agent in their browser.
pub(crate) fn in_the_browser(why: &str) -> Error {
    Error::ConflictCode(format!("{why}: open the link and allow it there"), "approve_in_browser")
}

/// How a user code looks (`BCDF-GHJK`): kept with the mail's code, and read by roll-access.
pub(crate) fn user_code(typed: &str) -> Result<String> {
    let code = typed.trim();
    if code.is_empty() || code.len() > 20 || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(Error::BadRequest("user_code is the code of a device request".into(), None));
    }
    Ok(code.to_string())
}

impl Accounts {
    /// Where agents that signed someone up are let in.
    pub fn set_devices(&self, devices: Arc<dyn Devices>) {
        *self.devices.write().unwrap_or_else(|e| e.into_inner()) = Some(devices);
    }

    pub(crate) fn devices(&self) -> Option<Arc<dyn Devices>> {
        self.devices.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The mail for `challenge`: a code for someone new, or, to someone with an account or an
    /// invite, that their agent's link is the way. `None` when nothing goes out. The caller has
    /// answered already, so nobody learns which it was.
    pub(crate) fn agent_start(&self, challenge: &str, email: &str, device: &str, ip: Option<IpAddr>) -> Result<Option<Mail>> {
        let email = normalize_email(email)?;
        let policy: DomainPolicy = self.domain_policy()?;
        if !policy.allows(&email) {
            return Ok(None);
        }
        let disabled = self.db.read(|c| c.query_row("SELECT disabled FROM users WHERE email = ?", [email.as_str()], |r| r.get::<_, bool>(0)).optional())?;
        if disabled == Some(true) {
            return Ok(None);
        }
        let known = disabled.is_some() || self.invite_for(&email)?.is_some();
        let asking = if known {
            false
        } else {
            match self.newcomer(&email, &policy, ip)? {
                Some(asking) => asking,
                None => return Ok(None),
            }
        };
        if !self.attempt(&format!("send:{email}"), SENDS_PER_HOUR, 60 * MINUTE)? {
            return Ok(None);
        }
        if known {
            return Ok(Some(self.mail_use_the_link(email)));
        }
        let code = zeroize::Zeroizing::new(six_digits());
        let hash = twofactor::hash_code(&code)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            c.execute("DELETE FROM email_codes WHERE expires_at <= ?", [now])?;
            c.execute(
                "INSERT INTO email_codes (id, email, user_id, invite_id, code_hash, attempts, created_at, expires_at, device) VALUES (?, ?, NULL, NULL, ?, 0, ?, ?, ?)",
                params![challenge, email, hash, now, now + CODE_TTL_MS, device],
            )
        })?;
        let (heading, does, subject) = if asking {
            ("Join the roll beta", "It confirms your address and puts you on the list.", format!("{} is your code to join the roll beta", *code))
        } else {
            ("Set up roll", "It makes your roll account and lets the agent work in it.", format!("{} is your code to set up roll", *code))
        };
        let lead = format!("Read this code to the AI agent you asked to set up roll as {email}. {does}");
        let foot = "It works once, for the next 10 minutes. Give it only to an agent you asked yourself: it works in your account from then on. If you didn't ask for this, ignore the mail: nothing is made without the code.";
        let html = mail::page(&mail::Page { web: &self.config.web_url, heading, lead: &lead, button: None, code: Some((code.as_str(), "Your code:")), foot });
        Ok(Some(Mail { to: email, subject, text: format!("{lead}\n\nYour code: {}\n\n{foot}\n", *code), html: Some(html) }))
    }

    fn mail_use_the_link(&self, to: String) -> Mail {
        let lead = "An AI agent asked to connect to roll for you. You have a place at roll already, so there's no code: open the link the agent gave you and press Allow.";
        let foot = "If you didn't ask an agent for this, ignore the mail, and open no link that came with the request: nothing is connected until you allow it.";
        let html = mail::page(&mail::Page { web: &self.config.web_url, heading: "Connect your agent", lead, button: None, code: None, foot });
        Mail { to, subject: "Connect your agent to roll".into(), text: format!("{lead}\n\n{foot}\n"), html: Some(html) }
    }

    /// The code came back: the account it made, how, and the device request to allow. Someone who
    /// got an account or an invite since the mail went out allows the agent in their browser.
    pub(crate) fn agent_verify(&self, challenge: &str, code: &str) -> Result<(String, &'static str, String)> {
        let proved = self.spend_code(challenge, code, true)?;
        let device = proved.device.ok_or_else(Error::bad_code)?;
        let exists = self.db.read(|c| c.query_row("SELECT 1 FROM users WHERE email = ?", [proved.email.as_str()], |_| Ok(())).optional())?.is_some();
        if exists || self.invite_for(&proved.email)?.is_some() {
            return Err(in_the_browser("you have a place at roll already"));
        }
        let (user, made) = self.proved_address(&proved.email, None, None)?;
        self.provision_owner(&user);
        Ok((user, made.unwrap_or("joined"), device))
    }

    /// Someone who just made their account, as a signed-in person: the code they read out is as
    /// recent a proof as a sign-in's. Not where the policy asks for more than a mail (a second
    /// factor, a passkey): they set that up in the browser first.
    pub(crate) fn agent_person(&self, user: &str) -> Result<roll_auth::SignedIn> {
        if self.acting_lacks(user)?.is_some() {
            return Err(in_the_browser("your account is made, and needs a second factor first"));
        }
        let person = self.person(user)?.ok_or_else(|| in_the_browser("your account is made"))?;
        Ok(roll_auth::SignedIn { fresh_until: self.db.now_ms()? + MINUTE, ..person })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_code_is_letters_and_a_dash() {
        assert_eq!(user_code(" BCDF-GHJK ").unwrap(), "BCDF-GHJK");
        for bad in ["", "BCDF GHJK", "BCDF-GHJK-BCDF-GHJK-BCDF", "<b>"] {
            assert!(user_code(bad).is_err(), "{bad}");
        }
    }
}
