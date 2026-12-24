//! Sudo mode (GitHub's, docs/accounts.md "Sudo mode"): what adds or removes a way into an account,
//! or changes who is an admin or how a company signs in, needs the person to have proved who they
//! are in the last two hours: a sign-in, or a confirmation with their authenticator app, a
//! passkey or an email code. A stolen session cookie alone can't add its own passkey, unlink the
//! owner's GitHub, or make someone an admin. The operator's token has no session: it's exempt.

use crate::{Accounts, Error, Result};
use code_sql::{OptionalExtension, params};

/// How long a proof lasts.
pub(crate) const SUDO_MS: i64 = 2 * 60 * 60 * 1000;

impl Accounts {
    /// A shorter window (tests).
    pub fn set_sudo_window(&self, ms: i64) {
        self.sudo_ms.store(ms, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn sudo_ms(&self) -> i64 {
        self.sudo_ms.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Until when session `session`'s proof lasts (its sign-in, or its last confirmation).
    pub(crate) fn fresh_until(&self, session: &str) -> Result<i64> {
        let at = self.db.read(|c| c.query_row("SELECT COALESCE(verified_at, created_at) FROM sessions WHERE id = ?", [session], |r| r.get::<_, i64>(0)).optional())?;
        Ok(at.map(|t| t + self.sudo_ms()).unwrap_or(0))
    }

    /// Whether `user`'s session `session` proved who it is recently (for other products: a token
    /// made from a session).
    pub(crate) fn fresh_for(&self, user: &str, session: &str) -> Result<bool> {
        let owner = self.db.read(|c| c.query_row("SELECT user_id FROM sessions WHERE id = ?", [session], |r| r.get::<_, String>(0)).optional())?;
        Ok(owner.as_deref() == Some(user) && self.fresh_until(session)? > self.db.now_ms()?)
    }

    /// Refused unless session `session` proved who it is recently.
    pub(crate) fn fresh(&self, session: &str) -> Result<()> {
        if self.fresh_until(session)? > self.db.now_ms()? {
            return Ok(());
        }
        Err(Error::Forbidden("confirm it's you first (GET /v1/accounts/me/reauth says how): this changes how your account is reached".into(), "reauth_required"))
    }

    /// The person proved who they are again: their session is fresh for another two hours.
    pub(crate) fn mark_verified(&self, user: &str, session: &str) -> Result<i64> {
        let now = self.db.now_ms()?;
        if self.db.write(|c| c.execute("UPDATE sessions SET verified_at = ? WHERE id = ? AND user_id = ? AND level = 'full'", params![now, session, user]))? == 0 {
            return Err(Error::signed_out());
        }
        Ok(now + self.sudo_ms())
    }

    /// How `user` can confirm it's them: their authenticator app (or a recovery code), a
    /// passkey, an email code, or a provider they sign in with (`github`, `google`, `sso`: its
    /// start with `intent: confirm`), so whoever could sign in can confirm.
    pub(crate) fn reauth_methods(&self, user: &str) -> Result<Vec<&'static str>> {
        let totp = self.db.read(|c| c.query_row("SELECT 1 FROM totp WHERE user_id = ? AND enabled = 1", [user], |_| Ok(())).optional())?.is_some();
        let passkey = self.webauthn_site().is_ok() && !self.passkeys(user)?.is_empty();
        let mut m = Vec::new();
        if totp {
            m.push("totp");
        }
        if passkey {
            m.push("passkey");
        }
        if self.mail_on() {
            m.push("email");
        }
        let u = self.user(user)?;
        for p in [crate::oauth::Provider::Github, crate::oauth::Provider::Google] {
            if self.config.provider(p).is_some() && u.identities.iter().any(|i| i.provider == p.as_str()) {
                m.push(p.as_str());
            }
        }
        if let Some(c) = self.sso_for(&u.email)?
            && u.identities.iter().any(|i| i.provider == format!("sso:{}", c.id))
        {
            m.push("sso");
        }
        Ok(m)
    }
}

// ── a fresh second factor for one approval (docs/permissions.md, "A fresh second factor") ──

impl Accounts {
    /// Whether `user` has a passkey roll can check.
    fn has_passkey(&self, user: &str) -> Result<bool> {
        Ok(self.webauthn_site().is_ok() && !self.passkeys(user)?.is_empty())
    }

    /// How `user` proves a fresh factor bound to `binding`: their passkey when they have one (it
    /// can't be phished), a challenge derived from the binding; else their authenticator app;
    /// else nothing, and they add one first.
    pub fn fresh_factor(&self, user: &str, binding: &str) -> Result<roll_auth::FreshFactor> {
        if self.has_passkey(user)? {
            return Ok(roll_auth::FreshFactor::Passkey(self.passkey_bound_options(user, binding)?));
        }
        let totp = self.db.read(|c| c.query_row("SELECT 1 FROM totp WHERE user_id = ? AND enabled = 1", [user], |_| Ok(())).optional())?.is_some();
        Ok(if totp { roll_auth::FreshFactor::Totp } else { roll_auth::FreshFactor::None })
    }

    /// Check `user`'s fresh proof for `binding`: the factor, or why not (said to them). A passkey's
    /// challenge must be one made for this same binding (used once, within its minutes); a TOTP
    /// code counts only for someone without a passkey, once (its step is used up), with the
    /// usual count of wrong codes. A recovery code never counts: it's for getting back in.
    pub fn check_fresh_factor(&self, user: &str, binding: &str, proof: &roll_auth::FactorProof) -> Result<std::result::Result<roll_auth::Factor, String>> {
        let passkey = self.has_passkey(user)?;
        let said = |e: Error| match e {
            Error::BadRequest(m, _) | Error::Forbidden(m, _) | Error::NotFound(m) | Error::Conflict(m) | Error::ConflictCode(m, _) | Error::Unavailable(m, _) => Ok(Err(m)),
            other => Err(other),
        };
        match proof {
            roll_auth::FactorProof::Passkey { id, credential } => {
                if !passkey {
                    return Ok(Err("you have no passkey on roll: use your authenticator app".into()));
                }
                match self.passkey_check_for(&crate::passkeys::bound_purpose(binding), id, credential, Some(user)) {
                    Ok(_) => Ok(Ok(roll_auth::Factor::Passkey)),
                    Err(e) => said(e),
                }
            }
            roll_auth::FactorProof::Totp(code) => {
                if passkey {
                    return Ok(Err("you have a passkey: approve with it (a code can be phished, a passkey can't)".into()));
                }
                if roll_auth::totp::parse_code(code).is_none() {
                    return Ok(Err("a 6-digit code from your authenticator app (a recovery code doesn't approve)".into()));
                }
                match self.check_totp(user, code, true) {
                    Ok(true) => Ok(Ok(roll_auth::Factor::Totp)),
                    Ok(false) => Ok(Err("that code is wrong or was used already (or too many were tried): wait for the next one".into())),
                    Err(e) => said(e),
                }
            }
        }
    }
}
