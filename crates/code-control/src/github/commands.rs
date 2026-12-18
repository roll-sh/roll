//! `@roll` commands written on GitHub: in a pull request's conversation (`issue_comment`) or in
//! an inline review comment (ingested as a roll thread), through the commands every host shares
//! ([`crate::hosts::commands`]). GitHub vouches for people with write access (admin, maintain or
//! write; anyone it can't vouch for is treated as a reader). Answers go back to the pull
//! request: a conversation comment, or a reply in the review thread.

use super::{Hub, Link};
use crate::hosts::commands;
use crate::model::RepoRow;
use crate::review::{Reviewer, Thread};
use crate::{Code, Result};
use code_github::webhook::{CommentAction, IssueCommentEvent};

const WRITERS: [&str; 3] = ["admin", "maintain", "write"];

/// Can this GitHub user write to the linked repository?
pub(crate) async fn can_write(hub: &Hub, link: &Link, login: &str) -> bool {
    match hub.client.collaborator_permission(link.installation_id, &link.owner, &link.repo, login).await {
        Ok(p) => WRITERS.contains(&p.as_str()),
        Err(e) => {
            tracing::debug!(user = login, error = %e, "couldn't read a GitHub permission; treating as read-only");
            false
        }
    }
}

/// A comment on a pull request's conversation.
pub(crate) async fn pr_comment(code: &Code, hub: &Hub, r: &RepoRow, link: &Link, e: &IssueCommentEvent) -> Result<()> {
    if e.action != CommentAction::Created || !e.issue.is_pull_request() {
        return Ok(());
    }
    let Some(user) = e.comment.user.as_ref() else { return Ok(()) };
    if user.login.eq_ignore_ascii_case(&hub.config.bot_login()) {
        return Ok(());
    }
    let by = super::reviews::reviewer_of(Some(user));
    let body = e.comment.body.as_deref().unwrap_or("");
    // roll's (another deployment's too) answers carry its mark: never commands.
    if code_forge::body::said_by_roll(body) {
        return Ok(());
    }
    // Approving a fork's head (`@roll preview approve`) also needs GitHub's association to say
    // they're inside (`OWNER`, `MEMBER`, `COLLABORATOR`), as verdicts from GitHub do.
    let approving = code_review::commands::parse(body) == Some(code_review::commands::Command::ApproveRun);
    let inside = !approving || code_github::mapping::can_push(e.comment.author_association.as_deref());
    let vouched = async { inside && can_write(hub, link, &user.login).await };
    let who = commands::Who::GitHub { login: user.login.clone(), inside: code_github::mapping::can_push(e.comment.author_association.as_deref()) };
    let asked = commands::conversation(code, r, crate::chatops::github::SOURCE, e.issue.number, &by, &who, body, vouched).await?;
    if let Some(reply) = asked {
        let reply = code_forge::body::Body::new().prose(reply).render(code_forge::HostKind::GitHub);
        hub.client.create_comment(link.installation_id, &link.owner, &link.repo, e.issue.number, &reply).await.map_err(|e| crate::Error::Internal(e.into()))?;
    }
    Ok(())
}

/// A command in an inline review comment that's now a roll thread.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn thread_comment(code: &Code, hub: &Hub, r: &RepoRow, link: &Link, change_id: &str, th: &Thread, author: &Reviewer, login: &str, inside: bool, body: &str) -> Result<()> {
    let who = commands::Who::GitHub { login: login.to_string(), inside };
    commands::in_thread(code, r, crate::chatops::github::SOURCE, change_id, th, author, &who, body, can_write(hub, link, login)).await
}
