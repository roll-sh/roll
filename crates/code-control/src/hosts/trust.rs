//! Whose words count on a host (docs/code/hosts.md, "Who counts as inside"): every inbound path
//! that acts on a person's words (an `@roll` command, a review's verdict) asks here first.
//!
//! - A draft's `outside: false` may be believed: the host said so in the record.
//! - `outside: true` means "ask": [`code_forge::Forge::can_push`]. Any error, or a host that
//!   can't say (`Unsupported`: Azure DevOps), is outside.
//! - roll's own account on the host (the one its credentials act as, [`account`]) is never a
//!   person: its comments are roll's own coming back, and its approvals never count.
//!
//! An answer is kept for [`FOR`] per repo and account, so a busy thread doesn't ask the host for
//! every comment; anything that looks like a change in who may do what on the repository drops
//! the repo's answers ([`forget`]). Revocation bites within [`FOR`] at most. Errors aren't kept.

use super::sync::HostSide;
use crate::{Code, Result};
use std::time::{Duration, Instant};

/// How long the host's answer about one account is kept.
pub(crate) const FOR: Duration = Duration::from_secs(60);

/// Answers the host gave: `(repo id, account in lower case)` → (can push, when asked).
pub(crate) type Vouched = parking_lot::Mutex<std::collections::HashMap<(String, String), (bool, Instant)>>;

/// Whether `author` speaks for the repo, as its host vouches: `outside` is the draft's word.
/// roll's own account is never inside (it's roll, not a person).
pub(crate) async fn inside(code: &Code, side: &HostSide, repo_id: &str, author: Option<&str>, outside: bool) -> bool {
    let Some(author) = author.map(str::trim).filter(|a| !a.is_empty()) else { return false };
    if is_ours(side, author) {
        return false;
    }
    if !outside {
        return true;
    }
    let key = (repo_id.to_string(), author.to_lowercase());
    if let Some((yes, at)) = code.hosts.vouched.lock().get(&key).copied()
        && at.elapsed() < FOR
    {
        return yes;
    }
    match side.forge.can_push(&side.remote.repo_path(), author).await {
        Ok(yes) => {
            let mut kept = code.hosts.vouched.lock();
            // Bounded: stale answers go first, and a flood of accounts can't grow it for good.
            if kept.len() >= 10_000 {
                kept.retain(|_, (_, at)| at.elapsed() < FOR);
                if kept.len() >= 10_000 {
                    kept.clear();
                }
            }
            kept.insert(key, (yes, Instant::now()));
            yes
        }
        Err(e) => {
            tracing::debug!(repo = %repo_id, error = %e, "the host couldn't say whether an account can push; outside");
            false
        }
    }
}

/// Something about who may do what on the repository changed (a rename, a move, visibility):
/// ask the host again.
pub(crate) fn forget(code: &Code, repo_id: &str) {
    code.hosts.vouched.lock().retain(|(repo, _), _| repo != repo_id);
}

/// `who` is the account roll acts as on this repo's host.
pub(crate) fn is_ours(side: &HostSide, who: &str) -> bool {
    side.account.as_deref().is_some_and(|me| me.eq_ignore_ascii_case(who.trim()))
}

/// The account a connection's credentials act as, learned from the host the first time it's
/// needed (connections made before roll asked) and kept on the connection. `None` for a plain
/// git remote, and while the host can't say.
pub(crate) async fn account(code: &Code, side: &HostSide) -> Result<Option<String>> {
    if side.account.is_some() {
        return Ok(side.account.clone());
    }
    let Some(conn) = side.remote.connection.as_deref() else { return Ok(None) };
    match side.forge.whoami().await {
        Ok(me) => {
            super::connections::set_account(code, conn, &me)?;
            Ok(Some(me))
        }
        Err(e) => {
            tracing::debug!(connection = %conn, error = %e, "the host didn't say who roll's credentials are");
            Ok(None)
        }
    }
}
