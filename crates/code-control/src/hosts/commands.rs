//! `@roll` commands written on a host, GitHub's App or any other (docs/code/reviews.md,
//! "Commands"): in a merge request's conversation, or in an inline comment that became a roll
//! thread. One implementation for every host: the same commands, refusals and answers. They run
//! exactly like commands in native threads, but only for people the host vouches can push
//! (anyone it can't vouch for is treated as a reader, and gets no answer), and on a change whose
//! code comes from outside the repository only once a writer approved its head (`approve-run`),
//! which `@roll preview approve` does for the change's current head.

use crate::model::{Change, RepoRow};
use crate::review::{Reviewer, Thread};
use crate::{Code, Result};
use code_review::commands::{self, Command};
use std::future::Future;

/// What a command on outside code (a fork's merge request) gets until its head is approved.
pub(crate) const OUTSIDE: &str =
    "This change's code comes from outside the repository, so I don't act on it until a writer approves its head (`@roll preview approve`, or `approve-run` in roll).";

/// Who wrote a command, as roll code can vouch for them on another repo than the one their
/// comment is on (`@roll preview with acme/api#481`): the rights roll code reads for a caller of
/// its own API, or the word of the host the comment came from, asked about that other repo. An
/// account on one host is nobody on another, so a repo that isn't on the commenter's host (or is
/// only in roll) is one roll code can't vouch for them on.
#[derive(Clone)]
pub(crate) enum Who {
    /// A caller of roll's API (a thread in roll).
    Roll(crate::Caller),
    /// A GitHub login; `inside`: its comment's association said so (`OWNER`, `MEMBER`,
    /// `COLLABORATOR`), as GitHub's verdicts need.
    GitHub { login: String, inside: bool },
    /// An account on another host: the host (`kind` at `base_url`), its name there and the host's
    /// id for it where the delivery said.
    Host { kind: code_forge::HostKind, base_url: String, name: String, id: Option<String> },
}

impl Who {
    /// An account on the host of `side`'s repo.
    pub(crate) fn on_host(side: &super::sync::HostSide, name: &str, id: Option<&str>) -> Who {
        Who::Host { kind: side.remote.kind, base_url: side.remote.base_url.clone(), name: name.to_string(), id: id.map(str::to_string) }
    }

    /// Whether they can push to `other` too, read now.
    async fn can_push(&self, code: &Code, other: &RepoRow) -> bool {
        match self {
            Who::Roll(caller) => code.check_write(caller, other).is_ok(),
            Who::GitHub { login, inside } => {
                let (Some(hub), Some(link)) = (code.github_hub(), crate::github::link_of(other).filter(|l| l.connected)) else { return false };
                *inside && crate::github::commands::can_write(hub, &link, login).await
            }
            Who::Host { kind, base_url, name, id } => {
                // The same host only: there the account is the same one.
                let same = super::remote_of(other).is_some_and(|rm| rm.connected && rm.kind == *kind && super::same_base(&rm.base_url, base_url));
                let Some(side) = same.then(|| super::sync::HostSide::of(code, other).ok()).flatten() else { return false };
                super::trust::inside(code, &side, &other.id, Some(name), id.as_deref(), true).await
            }
        }
    }
}

/// [`Who`] as a preview backend asks about them ([`crate::ext::Commenter`]).
struct Vouch<'a> {
    code: &'a Code,
    who: &'a Who,
}

#[async_trait::async_trait]
impl crate::ext::Commenter for Vouch<'_> {
    async fn can_push(&self, repo: &str) -> bool {
        let Some((owner, name)) = repo.split_once('/') else { return false };
        match self.code.find_repo_following(owner, name) {
            Ok(other) => self.who.can_push(self.code, &other).await,
            Err(_) => false,
        }
    }
}

/// What approving a change's head from its host came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Approval {
    Approved,
    /// That head was already approved: nothing new.
    Already,
    /// The change moved on to another head: nothing approved.
    Moved,
    /// Its code is the repository's own: nothing to approve.
    Inside,
}

/// `actor` (`<host>:<login>`, someone the host vouches can push: the caller checked) approves
/// running `head` of `c`, the head they saw (the button's check run's, or the change's when they
/// wrote the command), through roll's `approve-run`. `via` names where, for the audit.
pub(crate) fn approve(code: &Code, r: &RepoRow, c: &Change, head: &str, actor: &str, via: &str) -> Result<Approval> {
    if c.trusted && !c.outside {
        return Ok(Approval::Inside);
    }
    if c.head != head {
        return Ok(Approval::Moved);
    }
    if c.run_approved {
        return Ok(Approval::Already);
    }
    Ok(if code.approve_run_as(r, c, head, actor, via)? { Approval::Approved } else { Approval::Moved })
}

/// roll's answer to `@roll preview approve` (and the check run's words after a click).
pub(crate) fn approval_words(a: Approval, by: &str) -> String {
    match a {
        Approval::Approved => format!("Approved by {by}: this head runs now (its checks and preview). The next push waits for a writer again."),
        Approval::Already => "This head is already approved to run.".into(),
        Approval::Moved => "That push isn't this change's head any more, so nothing was approved: approve the newest one.".into(),
        Approval::Inside => "This change's code is the repository's own, so there's nothing to approve.".into(),
    }
}

/// `@roll …` in merge request `number`'s conversation, from `by`: roll's answer, to post back
/// there, if it has one. `can_push` is the host's word on the author, asked only once there's a
/// command (it can cost the host a request). `source` is the host's name for chat ops' triggers.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn conversation(code: &Code, r: &RepoRow, source: &str, number: u64, by: &Reviewer, who: &Who, body: &str, can_push: impl Future<Output = bool>) -> Result<Option<String>> {
    let Some(cmd) = commands::parse(body) else { return Ok(None) };
    // A plain `@roll …` is the owner's automations' when one listens for it (chat ops), so it
    // isn't answered twice; the reviewer keeps its own commands (review, fix, …).
    if matches!(cmd, Command::Ask(_)) && crate::chatops::anyone_listens(code, &r.owner_id, source, "comment.mention") {
        return Ok(None);
    }
    let Some(change) = super::ingest::change_by_number(code, &r.id, number)? else { return Ok(None) };
    let c = code.change_or_404(&change)?;
    if !can_push.await {
        tracing::debug!(change = %c.id, user = %by.name, "ignoring @roll from someone the host doesn't say can push");
        return Ok(None);
    }
    if cmd == Command::ApproveRun {
        let a = approve(code, r, &c, &c.head, &format!("{source}:{}", by.name), &format!("{source} comment"))?;
        return Ok(Some(approval_words(a, &format!("@{}", by.name))));
    }
    if !c.trusted && !c.run_approved {
        return Ok(Some(OUTSIDE.into()));
    }
    if let Command::Preview(action) = cmd {
        return Ok(Some(preview(code, &c, action, &format!("@{}", by.name), who).await));
    }
    code.run_command_now(r, &c, None, by, who, cmd)
}

/// A command in an inline comment that's now a roll thread: answered in the thread, which is
/// posted back to the host like any reply roll makes. `source` is the host's name.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn in_thread(code: &Code, r: &RepoRow, source: &str, change_id: &str, th: &Thread, by: &Reviewer, who: &Who, body: &str, can_push: impl Future<Output = bool>) -> Result<()> {
    let Some(cmd) = commands::parse(body) else { return Ok(()) };
    if !can_push.await {
        tracing::debug!(change = change_id, user = %by.name, "ignoring @roll from someone the host doesn't say can push");
        return Ok(());
    }
    let c = code.change_or_404(change_id)?;
    if cmd == Command::ApproveRun {
        let a = approve(code, r, &c, &c.head, &format!("{source}:{}", by.name), &format!("{source} comment"))?;
        code.reply(r, &c, th, &Reviewer::roll(), &approval_words(a, &format!("@{}", by.name)), &crate::review::Origin::ROLL)?;
        return Ok(());
    }
    if !c.trusted && !c.run_approved {
        code.reply(r, &c, th, &Reviewer::roll(), OUTSIDE, &crate::review::Origin::ROLL)?;
        return Ok(());
    }
    code.command_in_thread(r, &c, th, by, who, cmd)
}

/// `@roll preview …` from someone who can write to the repo (`by`, as the activity names them;
/// `who`, for what the command reaches beyond it): done by the change's preview backend, answered
/// with what it did or why not (never a stack of internals).
pub(crate) async fn preview(code: &Code, c: &Change, action: Option<commands::PreviewAction>, by: &str, who: &Who) -> String {
    let Some(action) = action else { return format!("I know these: {}.", commands::PreviewAction::HELP) };
    let Some(backend) = code.previews.read().clone() else { return "This repo's changes have no previews here.".into() };
    match backend.act(c, action, by, &Vouch { code, who }).await {
        Ok(done) => done,
        Err(e) => format!("I couldn't: {}", format!("{e:#}").lines().next().unwrap_or("it failed")),
    }
}
