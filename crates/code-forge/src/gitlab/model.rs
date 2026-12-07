//! GitLab's records as it sends them (REST v4 and webhook payloads), read leniently: a field a
//! version leaves out reads as empty, never fails the whole page. Then into drafts.

use crate::draft::{ChangeDraft, ChangeState, DraftState, PushCommit, PushDraft, WorkItemDraft, sha_side};
use crate::event::CommentDraft;
use crate::forge::{RemoteRepo, RepoPath, Thread};
use serde::de::{Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde::Deserialize;
use std::marker::PhantomData;

/// Developer: the lowest role that can push (to unprotected branches).
pub(crate) const DEVELOPER: u32 = 30;

/// A JSON array read up to [`crate::MAX_PAGE`] items; the rest is skipped without being kept.
pub(crate) struct Capped<T>(pub Vec<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Capped<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = Capped<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a list")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Capped<T>, A::Error> {
                let mut out = Vec::new();
                while out.len() < crate::MAX_PAGE {
                    match seq.next_element()? {
                        Some(x) => out.push(x),
                        None => return Ok(Capped(out)),
                    }
                }
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Capped(out))
            }
        }
        d.deserialize_seq(V(PhantomData))
    }
}

#[derive(Deserialize)]
pub(crate) struct User {
    #[serde(default)]
    pub id: Option<u64>,
    #[serde(default)]
    pub username: Option<String>,
    /// A project or group access token's bot (`/user` says; payloads don't).
    #[serde(default)]
    pub bot: bool,
}

// ── REST ──

#[derive(Deserialize)]
pub(crate) struct Project {
    pub id: u64,
    pub path_with_namespace: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub web_url: String,
    #[serde(default)]
    pub http_url_to_repo: String,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub permissions: Option<Permissions>,
}

#[derive(Deserialize)]
pub(crate) struct Permissions {
    #[serde(default)]
    pub project_access: Option<Access>,
    #[serde(default)]
    pub group_access: Option<Access>,
}

#[derive(Deserialize)]
pub(crate) struct Access {
    pub access_level: u32,
}

impl Project {
    /// `permissions` names the token's own role. Both empty says nothing: an administrator, or
    /// membership inherited from a group above the parent, which GitLab doesn't report there.
    fn can_push(&self) -> Option<bool> {
        let p = self.permissions.as_ref()?;
        let level = [&p.project_access, &p.group_access].into_iter().flatten().map(|a| a.access_level).max()?;
        Some(level >= DEVELOPER)
    }

    pub fn remote(&self) -> RemoteRepo {
        RemoteRepo {
            id: self.id.to_string(),
            path: RepoPath(self.path_with_namespace.clone()),
            description: self.description.clone().filter(|d| !d.is_empty()),
            default_branch: self.default_branch.clone(),
            // `internal` is readable by every signed-in account on the instance: not public.
            private: self.visibility.as_deref() != Some("public"),
            web_url: self.web_url.clone(),
            clone_url: self.http_url_to_repo.clone(),
            can_push: self.can_push(),
            archived: self.archived,
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Member {
    pub access_level: u32,
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Branch {
    #[serde(default)]
    pub protected: bool,
}

#[derive(Deserialize)]
pub(crate) struct Hook {
    pub id: u64,
    #[serde(default)]
    pub url: String,
}

#[derive(Deserialize)]
pub(crate) struct Note {
    pub id: u64,
}

#[derive(Deserialize)]
pub(crate) struct Issue {
    pub iid: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub web_url: Option<String>,
    #[serde(default)]
    pub author: Option<User>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub issue_type: Option<String>,
    #[serde(default, rename = "_links")]
    pub links: Option<IssueLinks>,
}

#[derive(Deserialize)]
pub(crate) struct IssueLinks {
    #[serde(default)]
    pub closed_as_duplicate_of: Option<String>,
}

impl Issue {
    /// Issues and incidents; GitLab's list also has tasks and test cases, which its webhooks
    /// send as `work_item` (ignored), so polling skips them too.
    pub fn is_issue(&self) -> bool {
        matches!(self.issue_type.as_deref(), None | Some("issue" | "incident"))
    }

    pub fn draft(&self) -> WorkItemDraft {
        let duplicate = self.links.as_ref().is_some_and(|l| l.closed_as_duplicate_of.is_some());
        WorkItemDraft {
            external_id: format!("gitlab#{}", self.iid),
            number: self.iid,
            title: self.title.clone(),
            body: self.description.clone().unwrap_or_default(),
            labels: self.labels.clone(),
            state: issue_state(&self.state, duplicate),
            url: self.web_url.clone(),
            author: self.author.as_ref().and_then(|u| u.username.clone()),
            // GitLab's issues don't say what their author may do: `Forge::can_push` does.
            outside: true,
            updated_at: self.updated_at.as_deref().map(rfc3339),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct MergeRequest {
    pub iid: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub work_in_progress: bool,
    #[serde(default)]
    pub source_branch: String,
    #[serde(default)]
    pub target_branch: String,
    #[serde(default)]
    pub sha: Option<String>,
    pub source_project_id: u64,
    pub target_project_id: u64,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub web_url: Option<String>,
    #[serde(default)]
    pub author: Option<User>,
    #[serde(default)]
    pub diff_refs: Option<DiffRefs>,
}

#[derive(Deserialize)]
pub(crate) struct DiffRefs {
    /// The target branch's commit the diff starts from.
    #[serde(default)]
    pub start_sha: Option<String>,
    #[serde(default)]
    pub base_sha: Option<String>,
    #[serde(default)]
    pub head_sha: Option<String>,
}

/// A discussion (a thread of notes).
#[derive(Deserialize)]
pub(crate) struct Discussion {
    pub id: String,
}

/// Where a fork's merge request comes from: its path and clone URL.
#[derive(Clone)]
pub(crate) struct Source {
    pub path: String,
    pub clone_url: Option<String>,
}

impl MergeRequest {
    pub fn is_fork(&self) -> bool {
        self.source_project_id != self.target_project_id
    }

    /// `source` is the fork when [`MergeRequest::is_fork`].
    pub fn draft(&self, source: Option<Source>) -> ChangeDraft {
        let (fork, head_clone_url) = match source {
            Some(s) if self.is_fork() => (Some(s.path), s.clone_url),
            // A fork whose project the token can't read is still a fork; its id addresses it.
            _ if self.is_fork() => (Some(self.source_project_id.to_string()), None),
            _ => (None, None),
        };
        ChangeDraft {
            number: self.iid,
            title: self.title.clone(),
            body: self.description.clone().unwrap_or_default(),
            head_ref: self.source_branch.clone(),
            head_sha: self.sha.clone().unwrap_or_default(),
            base_ref: self.target_branch.clone(),
            base_sha: self.diff_refs.as_ref().and_then(|d| d.start_sha.clone()).unwrap_or_default(),
            state: change_state(&self.state),
            draft: self.draft || self.work_in_progress,
            url: self.web_url.clone(),
            author: self.author.as_ref().and_then(|u| u.username.clone()),
            author_name: None,
            fork,
            outside: false,
            head_clone_url,
            labels: self.labels.clone(),
        }
    }
}

// ── webhooks (docs.gitlab.com/user/project/integrations/webhook_events/) ──

#[derive(Deserialize)]
pub(crate) struct Label {
    #[serde(default)]
    pub title: String,
}

#[derive(Deserialize)]
pub(crate) struct HookProject {
    #[serde(default)]
    pub path_with_namespace: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default)]
    pub git_http_url: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct PushHook {
    #[serde(rename = "ref")]
    pub ref_name: String,
    #[serde(default)]
    pub before: String,
    #[serde(default)]
    pub after: String,
    #[serde(default)]
    pub user_username: Option<String>,
    #[serde(default)]
    pub project: Option<HookProject>,
    #[serde(default)]
    pub commits: Vec<HookCommit>,
}

#[derive(Deserialize)]
pub(crate) struct HookCommit {
    pub id: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub timestamp: Option<String>,
    #[serde(default)]
    pub author: Option<HookAuthor>,
}

#[derive(Deserialize)]
pub(crate) struct HookAuthor {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}

impl PushHook {
    pub fn draft(self) -> PushDraft {
        let default_branch = self
            .project
            .as_ref()
            .and_then(|p| p.default_branch.as_deref())
            .is_some_and(|b| self.ref_name.strip_prefix("refs/heads/") == Some(b));
        PushDraft {
            before: sha_side(&self.before),
            after: sha_side(&self.after),
            ref_name: self.ref_name,
            // GitLab's push events don't say; git tells when the caller fetches.
            forced: false,
            default_branch,
            commits: self
                .commits
                .into_iter()
                .map(|c| PushCommit {
                    id: c.id,
                    message: c.message,
                    author_name: c.author.as_ref().and_then(|a| a.name.clone()),
                    author_email: c.author.and_then(|a| a.email),
                    timestamp: c.timestamp.as_deref().map(rfc3339),
                })
                .collect(),
            sender: self.user_username,
        }
    }
}

/// The actor of a delivery is the record's author only when their ids match: GitLab's
/// payloads name the author by id alone.
fn author_of(user: Option<&User>, author_id: Option<u64>) -> Option<String> {
    let user = user?;
    (user.id.is_some() && user.id == author_id).then(|| user.username.clone()).flatten()
}

#[derive(Deserialize)]
pub(crate) struct MergeRequestHook {
    #[serde(default)]
    pub user: Option<User>,
    pub object_attributes: MergeRequestAttributes,
}

#[derive(Deserialize)]
pub(crate) struct MergeRequestAttributes {
    pub iid: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub work_in_progress: bool,
    #[serde(default)]
    pub source_branch: String,
    #[serde(default)]
    pub target_branch: String,
    pub source_project_id: u64,
    pub target_project_id: u64,
    #[serde(default)]
    pub source: Option<HookProject>,
    #[serde(default)]
    pub last_commit: Option<LastCommit>,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub author_id: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct LastCommit {
    pub id: String,
}

impl MergeRequestHook {
    /// An approval given or taken back (`approval`/`approved`, `unapproval`/`unapproved`): the
    /// person's verdict now. GitLab keeps one approval per person, so it's named after them.
    pub fn review(&self) -> Option<crate::event::ReviewDraft> {
        let a = &self.object_attributes;
        let verdict = match a.action.as_deref()? {
            "approval" | "approved" => crate::forge::Verdict::Approve,
            "unapproval" | "unapproved" => crate::forge::Verdict::Comment,
            _ => return None,
        };
        let user = self.user.as_ref()?;
        let who = user.username.clone().filter(|u| !u.is_empty())?;
        Some(crate::event::ReviewDraft {
            change: a.iid,
            id: format!("approval:{who}"),
            author: Some(who),
            author_id: user.id.map(|id| id.to_string()),
            verdict,
            body: String::new(),
            // An approval says nothing of the approver's role: the caller asks.
            outside: true,
            head: a.last_commit.as_ref().map(|c| c.id.clone()),
            url: a.url.clone(),
        })
    }

    pub fn draft(self) -> ChangeDraft {
        let a = self.object_attributes;
        let fork = a.source_project_id != a.target_project_id;
        let source = a.source.as_ref();
        ChangeDraft {
            number: a.iid,
            body: a.description.unwrap_or_default(),
            head_sha: a.last_commit.map(|c| c.id).unwrap_or_default(),
            // The target's sha isn't in the payload.
            base_sha: String::new(),
            state: change_state(&a.state),
            draft: a.draft || a.work_in_progress,
            author: author_of(self.user.as_ref(), a.author_id),
            author_name: None,
            fork: fork.then(|| {
                source.and_then(|s| s.path_with_namespace.clone()).unwrap_or_else(|| a.source_project_id.to_string())
            }),
            outside: false,
            head_clone_url: fork.then(|| source.and_then(|s| s.git_http_url.clone())).flatten(),
            labels: a.labels.into_iter().map(|l| l.title).collect(),
            title: a.title,
            head_ref: a.source_branch,
            base_ref: a.target_branch,
            url: a.url,
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct IssueHook {
    #[serde(default)]
    pub user: Option<User>,
    pub object_attributes: IssueAttributes,
}

#[derive(Deserialize)]
pub(crate) struct IssueAttributes {
    pub iid: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub author_id: Option<u64>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub confidential: bool,
    #[serde(default)]
    pub duplicated_to_id: Option<u64>,
}

impl IssueHook {
    pub fn draft(self) -> WorkItemDraft {
        let a = self.object_attributes;
        WorkItemDraft {
            external_id: format!("gitlab#{}", a.iid),
            number: a.iid,
            title: a.title,
            body: a.description.unwrap_or_default(),
            labels: a.labels.into_iter().map(|l| l.title).collect(),
            state: issue_state(&a.state, a.duplicated_to_id.is_some()),
            url: a.url,
            author: author_of(self.user.as_ref(), a.author_id),
            outside: true,
            updated_at: a.updated_at.as_deref().map(rfc3339),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct NoteHook {
    #[serde(default)]
    pub user: Option<User>,
    pub object_attributes: NoteAttributes,
    #[serde(default)]
    pub issue: Option<Noteable>,
    #[serde(default)]
    pub merge_request: Option<Noteable>,
}

#[derive(Deserialize)]
pub(crate) struct NoteAttributes {
    pub id: u64,
    /// `DiffNote` for a note on a merge request's lines.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub position: Option<NotePosition>,
    #[serde(default)]
    pub discussion_id: Option<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub noteable_type: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub author_id: Option<u64>,
    #[serde(default)]
    pub system: bool,
    /// `create` or `update` (GitLab 16 and later).
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

/// Where a diff note is: a line of the new file, of the old one, or (an unchanged line) both.
#[derive(Deserialize)]
pub(crate) struct NotePosition {
    #[serde(default)]
    pub new_path: Option<String>,
    #[serde(default)]
    pub old_path: Option<String>,
    #[serde(default)]
    pub new_line: Option<u64>,
    #[serde(default)]
    pub old_line: Option<u64>,
}

impl NotePosition {
    fn at(&self) -> Option<crate::forge::Position> {
        use crate::forge::{Position, Side};
        let (side, path, line) = match (self.new_line, self.old_line) {
            (Some(l), _) => (Side::New, self.new_path.as_ref().or(self.old_path.as_ref())?, l),
            (None, Some(l)) => (Side::Old, self.old_path.as_ref().or(self.new_path.as_ref())?, l),
            (None, None) => return None,
        };
        Some(Position { path: path.clone(), side, line: line.max(1), start_line: line.max(1) })
    }
}

#[derive(Deserialize)]
pub(crate) struct Noteable {
    pub iid: u64,
    #[serde(default)]
    pub confidential: bool,
}

impl NoteHook {
    /// `Err` names what roll doesn't act on: commit and snippet comments, GitLab's own
    /// system notes, comments on confidential issues.
    pub fn draft(self) -> Result<CommentDraft, String> {
        let a = &self.object_attributes;
        if a.system {
            return Err("system note".into());
        }
        let on = match (a.noteable_type.as_str(), &self.issue, &self.merge_request) {
            ("Issue", Some(i), _) if i.confidential => return Err("note on a confidential issue".into()),
            ("Issue", Some(i), _) => Thread::Issue(i.iid),
            ("MergeRequest", _, Some(m)) => Thread::Change(m.iid),
            (kind, _, _) => return Err(format!("note on {kind}")),
        };
        let at = match (&on, a.kind.as_deref()) {
            (Thread::Change(_), Some("DiffNote")) => a.position.as_ref().and_then(NotePosition::at),
            _ => None,
        };
        // Every note is in a discussion; only a diff note's or a reply's is a thread roll keeps.
        let thread = a.discussion_id.clone().filter(|d| !d.is_empty());
        // Older GitLab sends no `action`: an update is a note changed after it was made.
        let edited = a.action.as_deref() == Some("update") || (a.action.is_none() && a.updated_at.is_some() && a.updated_at != a.created_at);
        let author_id = a.author_id.map(|id| id.to_string());
        Ok(CommentDraft {
            id: a.id.to_string(),
            on,
            author: author_of(self.user.as_ref(), a.author_id),
            body: self.object_attributes.note,
            // A note's author is anyone who can read the project.
            outside: true,
            url: self.object_attributes.url,
            at,
            thread,
            edited,
            author_id,
        })
    }
}

// ── shared ──

fn issue_state(state: &str, duplicate: bool) -> DraftState {
    match state {
        "closed" if duplicate => DraftState::NotPlanned,
        "closed" => DraftState::Completed,
        _ => DraftState::Open,
    }
}

/// `locked` is the moment a merge runs: still open until GitLab says merged.
fn change_state(state: &str) -> ChangeState {
    match state {
        "merged" => ChangeState::Merged,
        "closed" => ChangeState::Closed,
        _ => ChangeState::Open,
    }
}

/// GitLab before 19.0 writes some payload times as `2013-12-03 17:15:43 UTC`; drafts carry
/// RFC 3339, which `since` cursors compare.
pub(crate) fn rfc3339(s: &str) -> String {
    if chrono::DateTime::parse_from_rfc3339(s).is_ok() {
        return s.to_owned();
    }
    for format in ["%Y-%m-%d %H:%M:%S UTC", "%Y-%m-%d %H:%M:%S %z"] {
        if let Ok(t) = chrono::DateTime::parse_from_str(s, format) {
            return t.to_utc().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        }
        if let Ok(t) = chrono::NaiveDateTime::parse_from_str(s, format) {
            return t.and_utc().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        }
    }
    s.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_payload_times_read_as_rfc3339() {
        assert_eq!(rfc3339("2013-12-03 17:15:43 UTC"), "2013-12-03T17:15:43Z");
        assert_eq!(rfc3339("2015-04-08 21:00:25 -0700"), "2015-04-09T04:00:25Z");
        assert_eq!(rfc3339("2013-12-03T17:15:43.000Z"), "2013-12-03T17:15:43.000Z");
    }
}
