//! GitHub records as `code_forge`'s plain drafts. code-control turns these into work items,
//! changes and landed history; nothing here knows roll's ids.

use crate::model::{Issue, PullRequest};
use crate::webhook::PushEvent;
use code_forge::draft::sha_side;
use code_forge::{ChangeDraft, ChangeState, DraftState, PushCommit, PushDraft, WorkItemDraft};

/// An issue: its author counts as inside only when GitHub's `author_association` says they can
/// push ([`can_push`]); anyone can open an issue on a public repo.
pub fn issue_draft(issue: &Issue) -> WorkItemDraft {
    let state = match (issue.state.as_str(), issue.state_reason.as_deref()) {
        ("closed", Some("not_planned")) => DraftState::NotPlanned,
        ("closed", _) => DraftState::Completed,
        _ => DraftState::Open,
    };
    WorkItemDraft {
        external_id: format!("github#{}", issue.number),
        number: issue.number,
        title: issue.title.clone(),
        body: issue.body.clone().unwrap_or_default(),
        labels: issue.labels.iter().map(|l| l.name.clone()).collect(),
        state,
        url: issue.html_url.clone(),
        author: issue.user.as_ref().map(|u| u.login.clone()),
        outside: !can_push(issue.author_association.as_deref()),
        updated_at: issue.updated_at.clone(),
    }
}

/// Does GitHub's `author_association` mean the author can push to the repo? Missing: no.
pub fn can_push(association: Option<&str>) -> bool {
    matches!(association.map(str::to_ascii_uppercase).as_deref(), Some("OWNER" | "MEMBER" | "COLLABORATOR"))
}

pub fn pull_request_draft(pr: &PullRequest) -> ChangeDraft {
    let state = if pr.merged == Some(true) || pr.merged_at.is_some() {
        ChangeState::Merged
    } else if pr.state == "closed" {
        ChangeState::Closed
    } else {
        ChangeState::Open
    };
    let base_repo = pr.base.repo.as_ref().map(|r| r.full_name.as_str());
    let head_repo = pr.head.repo.as_ref();
    let fork = head_repo
        .filter(|r| Some(r.full_name.as_str()) != base_repo)
        .map(|r| r.full_name.clone());
    ChangeDraft {
        number: pr.number,
        title: pr.title.clone(),
        body: pr.body.clone().unwrap_or_default(),
        head_ref: pr.head.ref_name.clone(),
        head_sha: pr.head.sha.clone(),
        base_ref: pr.base.ref_name.clone(),
        base_sha: pr.base.sha.clone(),
        state,
        draft: pr.draft,
        url: pr.html_url.clone(),
        author: pr.user.as_ref().map(|u| u.login.clone()),
        author_name: None,
        head_clone_url: head_repo.and_then(|r| r.clone_url.clone()),
        labels: pr.labels.iter().map(|l| l.name.clone()).collect(),
        fork,
        // A deleted fork's pull request names no head repository: its code is still outside.
        outside: head_repo.is_none(),
    }
}

pub fn push_draft(push: &PushEvent) -> PushDraft {
    let default_branch = push
        .repository
        .default_branch
        .as_deref()
        .is_some_and(|b| push.ref_name.strip_prefix("refs/heads/") == Some(b));
    PushDraft {
        ref_name: push.ref_name.clone(),
        before: if push.created {
            None
        } else {
            sha_side(&push.before)
        },
        after: if push.deleted {
            None
        } else {
            sha_side(&push.after)
        },
        forced: push.forced,
        default_branch,
        commits: push
            .commits
            .iter()
            .map(|c| PushCommit {
                id: c.id.clone(),
                message: c.message.clone(),
                author_name: c.author.as_ref().and_then(|a| a.name.clone()),
                author_email: c.author.as_ref().and_then(|a| a.email.clone()),
                timestamp: c.timestamp.clone(),
            })
            .collect(),
        sender: push.sender.as_ref().map(|s| s.login.clone()),
    }
}
