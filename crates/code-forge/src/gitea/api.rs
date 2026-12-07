//! The API's records, only the fields roll reads, and the drafts they become. Webhook payloads
//! carry the same records, so [`super::webhook`] maps through here too.

use crate::draft::{ChangeDraft, ChangeState, DraftState, WorkItemDraft};
use crate::forge::{RemoteRepo, RepoPath};
use serde::{Deserialize, Deserializer};

/// `null` reads as the type's default: the API sends `null` for empty strings and lists in places.
pub(super) fn nullable<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct User {
    #[serde(default)]
    pub id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub login: String,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct Permissions {
    #[serde(default)]
    pub push: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct Repository {
    pub id: i64,
    pub full_name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub description: String,
    #[serde(default, deserialize_with = "nullable")]
    pub default_branch: String,
    #[serde(default)]
    pub private: bool,
    /// Visible only to the instance's signed-in users (an owner with limited visibility).
    #[serde(default)]
    pub internal: bool,
    #[serde(default)]
    pub archived: bool,
    /// No commits yet: its `default_branch` names a branch that doesn't exist.
    #[serde(default)]
    pub empty: bool,
    #[serde(default, deserialize_with = "nullable")]
    pub html_url: String,
    #[serde(default, deserialize_with = "nullable")]
    pub clone_url: String,
    #[serde(default)]
    pub permissions: Option<Permissions>,
}

impl Repository {
    pub fn remote(self) -> RemoteRepo {
        RemoteRepo {
            id: self.id.to_string(),
            path: RepoPath(self.full_name),
            description: (!self.description.is_empty()).then_some(self.description),
            default_branch: (!self.default_branch.is_empty() && !self.empty).then_some(self.default_branch),
            // An internal repository isn't public: only the instance's accounts can read it.
            private: self.private || self.internal,
            web_url: self.html_url,
            clone_url: self.clone_url,
            can_push: self.permissions.map(|p| p.push),
            archived: self.archived,
        }
    }
}

/// `/repos/search` wraps its page.
#[derive(Debug, Deserialize)]
pub(super) struct SearchResults {
    #[serde(default, deserialize_with = "nullable")]
    pub data: Vec<Repository>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Label {
    pub name: String,
}

fn label_names(labels: Vec<Label>) -> Vec<String> {
    labels.into_iter().map(|l| l.name).collect()
}

#[derive(Debug, Deserialize)]
pub(super) struct Issue {
    pub number: u64,
    #[serde(default, deserialize_with = "nullable")]
    pub title: String,
    #[serde(default, deserialize_with = "nullable")]
    pub body: String,
    #[serde(default, deserialize_with = "nullable")]
    pub state: String,
    #[serde(default, deserialize_with = "nullable")]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    /// Set when the issue is a pull request: the issues list and `issue_comment` include them.
    #[serde(default)]
    pub pull_request: Option<serde_json::Value>,
}

impl Issue {
    pub fn is_pull(&self) -> bool {
        self.pull_request.as_ref().is_some_and(|p| !p.is_null())
    }

    pub fn draft(self) -> WorkItemDraft {
        // No "not planned" here: a closed issue is just closed.
        let state = if self.state == "closed" { DraftState::Completed } else { DraftState::Open };
        WorkItemDraft {
            external_id: format!("gitea#{}", self.number),
            number: self.number,
            title: self.title,
            body: self.body,
            labels: label_names(self.labels),
            state,
            url: self.html_url,
            author: self.user.map(|u| u.login).filter(|l| !l.is_empty()),
            // Issues don't say whether their author can push; `Forge::can_push` does.
            outside: true,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct BranchInfo {
    /// A branch name, or `refs/pull/<n>/head` for an AGit-flow pull request.
    #[serde(rename = "ref", default, deserialize_with = "nullable")]
    pub ref_name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub sha: String,
    /// `-1` or `0` when the head repository was deleted.
    #[serde(default)]
    pub repo_id: i64,
    #[serde(default)]
    pub repo: Option<Repository>,
}

#[derive(Debug, Deserialize)]
pub(super) struct PullRequest {
    pub number: u64,
    #[serde(default, deserialize_with = "nullable")]
    pub title: String,
    #[serde(default, deserialize_with = "nullable")]
    pub body: String,
    #[serde(default, deserialize_with = "nullable")]
    pub state: String,
    /// Not on older versions; the title's WIP prefix says the same there.
    #[serde(default)]
    pub draft: Option<bool>,
    #[serde(default)]
    pub merged: bool,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default, deserialize_with = "nullable")]
    pub labels: Vec<Label>,
    pub head: BranchInfo,
    pub base: BranchInfo,
    /// Forgejo only: 1 for AGit flow (`git push origin HEAD:refs/for/<base>/<topic>`).
    #[serde(default)]
    pub flow: Option<i64>,
}

/// The prefixes Gitea and Forgejo ship with (`[repository.pull-request] WORK_IN_PROGRESS_PREFIXES`).
const WIP_PREFIXES: [&str; 2] = ["WIP:", "[WIP]"];

pub(super) fn wip_title(title: &str) -> bool {
    WIP_PREFIXES.iter().any(|p| title.len() >= p.len() && title.is_char_boundary(p.len()) && title[..p.len()].eq_ignore_ascii_case(p))
}

impl PullRequest {
    pub fn draft(self) -> ChangeDraft {
        let state = match (self.merged, self.state.as_str()) {
            (true, _) => ChangeState::Merged,
            (false, "closed") => ChangeState::Closed,
            _ => ChangeState::Open,
        };
        // AGit flow lets anyone who can read the repository propose a change without a branch:
        // its head sits in the base repository under `refs/pull/<n>/head` and its author may not
        // be able to push. Outside code, like a fork's.
        let agit = self.flow == Some(1) || self.head.ref_name.starts_with("refs/");
        let (fork, head_clone_url) = if self.head.repo_id != self.base.repo_id {
            let path = self.head.repo.as_ref().map(|r| r.full_name.clone()).unwrap_or_else(|| "(deleted fork)".into());
            (Some(path), self.head.repo.map(|r| r.clone_url).filter(|u| !u.is_empty()))
        } else {
            (None, None)
        };
        let draft = self.draft.unwrap_or_else(|| wip_title(&self.title));
        ChangeDraft {
            number: self.number,
            title: self.title,
            body: self.body,
            head_ref: self.head.ref_name,
            head_sha: self.head.sha,
            base_ref: self.base.ref_name,
            base_sha: self.base.sha,
            state,
            draft,
            url: self.html_url,
            author: self.user.map(|u| u.login).filter(|l| !l.is_empty()),
            author_name: None,
            fork,
            outside: agit,
            head_clone_url,
            labels: label_names(self.labels),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct Comment {
    pub id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub body: String,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub html_url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Hook {
    pub id: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub config: serde_json::Map<String, serde_json::Value>,
}

impl Hook {
    pub fn url(&self) -> Option<&str> {
        self.config.get("url").and_then(|u| u.as_str())
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct Branch {
    #[serde(default)]
    pub protected: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct Permission {
    /// `none`, `read`, `write`, `admin` or `owner`.
    #[serde(default, deserialize_with = "nullable")]
    pub permission: String,
}

impl Permission {
    pub fn can_push(&self) -> bool {
        matches!(self.permission.as_str(), "write" | "admin" | "owner")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wip_prefixes_mark_a_draft() {
        assert!(wip_title("WIP: x"));
        assert!(wip_title("wip: x"));
        assert!(wip_title("[WIP] x"));
        assert!(!wip_title("WIP"));
        assert!(!wip_title("Wipe the cache"));
        assert!(!wip_title("é"));
    }
}

/// A pull request review.
#[derive(Debug, Deserialize)]
pub(super) struct Review {
    pub id: u64,
    #[serde(default)]
    pub user: Option<User>,
    /// `APPROVED`, `REQUEST_CHANGES`, `COMMENT`, `PENDING`, `REQUEST_REVIEW`.
    #[serde(default, deserialize_with = "nullable")]
    pub state: String,
    #[serde(default)]
    pub dismissed: bool,
    /// Of an older head than the pull request's (set on every push, cleared for the head reviewed).
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub commit_id: Option<String>,
    /// When the row last changed (a dismissal, a submit): two reads agree only when this does too.
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub body: String,
}
