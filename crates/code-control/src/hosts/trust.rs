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

/// Answers the host gave: `(repo id, account)` → (can push, when asked). The account is what the
/// host was asked about, its name in lower case (`name:…`: every host's `can_push` is asked by
/// name), with the host's stable id for it where the delivery names one (`id:…/name:…`): an answer
/// is reused only for the same account under the same name, so one about a name that changed
/// hands is never someone else's.
pub(crate) type Vouched = parking_lot::Mutex<std::collections::HashMap<(String, String), (bool, Instant)>>;

/// Whether `author` (with the host's id for them, `author_id`, where it says) speaks for the repo,
/// as its host vouches: `outside` is the draft's word. roll's own account is never inside (it's
/// roll, not a person).
pub(crate) async fn inside(code: &Code, side: &HostSide, repo_id: &str, author: Option<&str>, author_id: Option<&str>, outside: bool) -> bool {
    let Some(author) = author.map(str::trim).filter(|a| !a.is_empty()) else { return false };
    if is_ours(side, author, author_id) {
        return false;
    }
    if !outside {
        return true;
    }
    let key = (repo_id.to_string(), asked_about(author, author_id));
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

/// What an answer about `author` is kept under ([`Vouched`]): the name the host is asked about,
/// with the account's id where the delivery names one.
fn asked_about(author: &str, author_id: Option<&str>) -> String {
    match author_id.map(str::trim).filter(|i| !i.is_empty()) {
        Some(id) => format!("id:{id}/name:{}", author.to_lowercase()),
        None => format!("name:{}", author.to_lowercase()),
    }
}

/// Something about who may do what on the repository changed (a rename, a move, visibility):
/// ask the host again.
pub(crate) fn forget(code: &Code, repo_id: &str) {
    code.hosts.vouched.lock().retain(|(repo, _), _| repo != repo_id);
}

/// `who` (with the host's id for them, `who_id`, where it says) is the account roll acts as on this
/// repo's host: by id where both are known (a renamed account keeps its id, and its old name can be
/// someone else's), else by name.
pub(crate) fn is_ours(side: &HostSide, who: &str, who_id: Option<&str>) -> bool {
    match (side.account_id.as_deref(), who_id.map(str::trim).filter(|i| !i.is_empty())) {
        (Some(mine), Some(theirs)) => mine == theirs,
        _ => side.account.as_deref().is_some_and(|me| me.eq_ignore_ascii_case(who.trim())),
    }
}

/// Whether this is the first time a command in comment `comment` of the repo is taken up: marked
/// before it runs, so a redelivery, an edit or a second webhook never runs it again.
pub(crate) fn first_command(code: &Code, repo_id: &str, comment: &str) -> Result<bool> {
    let n = code.db.write(|c| {
        c.execute(
            "INSERT INTO github_marks (key, value, at) VALUES (?, '1', ?) ON CONFLICT (key) DO NOTHING",
            code_sql::params![format!("host-command:{repo_id}:{comment}"), crate::db::now()],
        )
    })?;
    Ok(n > 0)
}

/// What a connection's host said about the account its token acts as.
pub(crate) enum Account {
    Known(code_forge::Me),
    /// The host didn't answer now (down, rate limited): ask again.
    Later(String),
    /// The host can't say (it has no such call, or refuses it for this token): roll can't tell its
    /// own words there from a person's, so nothing there is read as anyone's command or verdict.
    Never(String),
}

/// The account the repo's connection acts as on the host, learned from the host the first time
/// it's needed (connections made before roll asked) and kept on the connection; a host that can't
/// say is noted there too. A plain git remote has no connection and nothing to read: `Never`.
///
/// A connection that knows its account's name but not the host's id for it (Azure DevOps'
/// connections from before roll kept it) asks again until it learns the id, which replacing its
/// token compares from then on; until then the name it has stands, whatever the host answers.
pub(crate) async fn account(code: &Code, side: &HostSide) -> Result<Account> {
    match (&side.learned, &side.account) {
        (Some(Ok(())), Some(a)) => {
            let known = code_forge::Me { name: a.clone(), id: side.account_id.clone(), product: None, bot: false };
            let Some(conn) = side.remote.connection.as_deref().filter(|_| known.id.is_none()) else { return Ok(Account::Known(known)) };
            let asked = crate::db::now();
            return Ok(Account::Known(match side.forge.whoami().await {
                Ok(me) if me.id.is_some() => {
                    super::connections::set_account(code, conn, asked, Ok(&me))?;
                    me
                }
                _ => known,
            }));
        }
        (Some(Err(note)), _) => return Ok(Account::Never(note.clone())),
        _ => {}
    }
    let Some(conn) = side.remote.connection.as_deref() else { return Ok(Account::Never("a plain git remote has no account".into())) };
    let asked = crate::db::now();
    match side.forge.whoami().await {
        Ok(me) => {
            super::connections::set_account(code, conn, asked, Ok(&me))?;
            Ok(Account::Known(me))
        }
        Err(e @ (code_forge::ForgeError::Transient(_) | code_forge::ForgeError::RateLimited { .. })) => Ok(Account::Later(e.to_string())),
        Err(e) => {
            let why = super::connections::never_note(&e);
            super::connections::set_account(code, conn, asked, Err(&why))?;
            Ok(Account::Never(why))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `can_push` is asked by name: an answer about a name is never reused for the same account
    /// under another name, nor for another account under that name.
    #[test]
    fn an_answer_is_kept_for_the_name_it_was_asked_about() {
        assert_eq!(asked_about("Ada", Some("7")), asked_about("ada", Some("7")));
        assert_ne!(asked_about("ada", Some("7")), asked_about("grace", Some("7")), "renamed: asked again");
        assert_ne!(asked_about("ada", Some("7")), asked_about("ada", Some("8")), "the name changed hands: asked again");
        assert_eq!(asked_about("ada", Some(" ")), asked_about("ada", None));
    }
}
