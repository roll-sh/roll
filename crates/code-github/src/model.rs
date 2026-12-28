//! The parts of GitHub's REST and webhook payloads that roll reads. Unknown fields are ignored and
//! most fields are optional, because webhook payloads carry slimmer objects than the REST API.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct User {
    pub login: String,
    #[serde(default)]
    pub id: u64,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Label {
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Repository {
    pub id: u64,
    pub name: String,
    pub full_name: String,
    #[serde(default)]
    pub owner: Option<User>,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default)]
    pub clone_url: Option<String>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub fork: bool,
    /// When something was last pushed: RFC 3339 in REST answers, unix seconds in `push`
    /// webhooks. [`Repository::pushed_at_unix`] reads either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed_at: Option<serde_json::Value>,
    /// What the token that read it may do there: in answers to a person's own token (and the
    /// App's), never in webhooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<RepoPermissions>,
}

/// A repository's `permissions` for whoever asked.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct RepoPermissions {
    #[serde(default)]
    pub admin: bool,
    #[serde(default)]
    pub maintain: bool,
    #[serde(default)]
    pub push: bool,
    #[serde(default)]
    pub pull: bool,
}

impl Repository {
    /// [`Repository::pushed_at`] in unix seconds.
    pub fn pushed_at_unix(&self) -> Option<u64> {
        match self.pushed_at.as_ref()? {
            serde_json::Value::Number(n) => n.as_u64(),
            serde_json::Value::String(s) => crate::auth::parse_timestamp(s),
            _ => None,
        }
    }

    /// Whoever read it can push to it (write, maintain or admin).
    pub fn can_push(&self) -> bool {
        self.permissions.is_some_and(|p| p.push || p.maintain || p.admin)
    }

    /// `owner/name` split.
    pub fn owner_and_name(&self) -> (&str, &str) {
        self.full_name
            .split_once('/')
            .unwrap_or(("", &self.full_name))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Installation {
    pub id: u64,
    #[serde(default)]
    pub account: Option<User>,
    #[serde(default)]
    pub repository_selection: Option<String>,
    #[serde(default)]
    pub app_slug: Option<String>,
    #[serde(default)]
    pub suspended_at: Option<String>,
    /// What the account let the App do, by GitHub's names (`workflows`: `read`, `write`): what the
    /// App asks for now may be more, until an owner approves it.
    #[serde(default)]
    pub permissions: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    /// `open` or `closed`.
    pub state: String,
    /// `completed`, `not_planned` or `reopened` once closed or reopened.
    #[serde(default)]
    pub state_reason: Option<String>,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub user: Option<User>,
    /// Present when the issue is a pull request (the issues API lists both).
    #[serde(default)]
    pub pull_request: Option<serde_json::Value>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub closed_at: Option<String>,
    /// The author's relation to the repository (see [`Review::author_association`]).
    #[serde(default)]
    pub author_association: Option<String>,
}

impl Issue {
    pub fn is_pull_request(&self) -> bool {
        self.pull_request.is_some()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PrRef {
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub sha: String,
    #[serde(default)]
    pub label: Option<String>,
    /// `None` when the fork the PR came from was deleted.
    #[serde(default)]
    pub repo: Option<Repository>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    /// `open` or `closed`.
    pub state: String,
    #[serde(default)]
    pub merged: Option<bool>,
    #[serde(default)]
    pub merged_at: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub labels: Vec<Label>,
    pub head: PrRef,
    pub base: PrRef,
    #[serde(default)]
    pub updated_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Comment {
    pub id: u64,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    /// The author's relation to the repository (see [`Review::author_association`]).
    #[serde(default)]
    pub author_association: Option<String>,
}

/// A pull request review (`pull_request_review` webhooks, `POST …/pulls/{n}/reviews`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Review {
    pub id: u64,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub body: Option<String>,
    /// `approved`, `changes_requested`, `commented`, `dismissed` or `pending` (webhooks use
    /// lowercase, the REST API uppercase).
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub commit_id: Option<String>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub submitted_at: Option<String>,
    /// The reviewer's relation to the repository: `OWNER`, `MEMBER`, `COLLABORATOR` (can push),
    /// or `CONTRIBUTOR`, `FIRST_TIME_CONTRIBUTOR`, `FIRST_TIMER`, `MANNEQUIN`, `NONE` (can't).
    #[serde(default)]
    pub author_association: Option<String>,
}

/// An inline review comment on a pull request's diff.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReviewComment {
    pub id: u64,
    #[serde(default)]
    pub pull_request_review_id: Option<u64>,
    /// The thread's first comment, for replies.
    #[serde(default)]
    pub in_reply_to_id: Option<u64>,
    #[serde(default)]
    pub path: String,
    /// `None` once the line is outdated on GitHub (see `original_line`), and on a file comment.
    #[serde(default)]
    pub line: Option<u64>,
    /// `file`: on the whole file, no line (`line` is null); else `line`.
    #[serde(default)]
    pub subject_type: Option<String>,
    #[serde(default)]
    pub start_line: Option<u64>,
    #[serde(default)]
    pub original_line: Option<u64>,
    #[serde(default)]
    pub original_start_line: Option<u64>,
    /// `RIGHT` (the PR's version) or `LEFT` (the base's).
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub commit_id: Option<String>,
    #[serde(default)]
    pub original_commit_id: Option<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    /// The author's relation to the repository (see [`Review::author_association`]).
    #[serde(default)]
    pub author_association: Option<String>,
}

/// A review thread (`pull_request_review_thread` webhooks).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReviewThread {
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub comments: Vec<ReviewComment>,
}

/// One inline comment of a review being created.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct DraftReviewComment {
    pub path: String,
    /// None on a file comment (`subject_type: "file"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_side: Option<String>,
    pub body: String,
}

/// Body of `POST …/pulls/{n}/reviews`.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CreateReview {
    pub commit_id: String,
    pub body: String,
    /// `APPROVE`, `REQUEST_CHANGES` or `COMMENT`.
    pub event: String,
    pub comments: Vec<DraftReviewComment>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CommitRef {
    pub sha: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub commit: CommitRef,
    #[serde(default)]
    pub protected: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Queued,
    InProgress,
    Completed,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckConclusion {
    Success,
    Failure,
    Neutral,
    Cancelled,
    Skipped,
    TimedOut,
    ActionRequired,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct CheckOutput {
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Body of `POST /check-runs` and `PATCH /check-runs/{id}`. Unset fields are left out, so a
/// PATCH only changes what's set.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct CheckRunRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<CheckStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<CheckConclusion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<CheckOutput>,
    /// Buttons on the check run (at most 3); a click is a `check_run` `requested_action` event.
    /// `Some(vec![])` takes them away.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<CheckAction>>,
}

/// A check run to make, or (`id`, GraphQL's) to bring up to date: [`crate::Client::check_runs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckRunWrite {
    pub id: Option<String>,
    pub run: CheckRunRequest,
}

/// A button on a check run: its label (20 characters), description (40) and identifier (20).
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CheckAction {
    pub label: String,
    pub description: String,
    pub identifier: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CheckRun {
    pub id: u64,
    pub name: String,
    pub head_sha: String,
    pub status: CheckStatus,
    #[serde(default)]
    pub conclusion: Option<CheckConclusion>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub details_url: Option<String>,
    #[serde(default)]
    pub external_id: Option<String>,
}

// ── what pickers list ──

/// A person in a repo's lists (assignees, collaborators).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Person {
    pub login: String,
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub avatar_url: Option<String>,
    /// `User`, `Bot` or `Organization`.
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
}

/// A repo's label as its labels list has it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RepoLabel {
    pub name: String,
    /// `rrggbb`, without `#`.
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// An organization's team.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Team {
    pub id: u64,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Milestone {
    pub number: u64,
    pub title: String,
    /// `open` or `closed`.
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub due_on: Option<String>,
    #[serde(default)]
    pub open_issues: Option<u64>,
}

/// A GitHub Actions workflow.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Workflow {
    pub id: u64,
    pub name: String,
    /// `.github/workflows/ci.yml`.
    pub path: String,
    /// `active`, `disabled_manually`…
    #[serde(default)]
    pub state: Option<String>,
}

/// One run of a workflow, as far as roll reads it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct WorkflowRun {
    pub id: u64,
    #[serde(default)]
    pub event: Option<String>,
    /// The branch (or tag) it runs for: a pull request's own, in [`WorkflowRun::head_repository`].
    #[serde(default)]
    pub head_branch: Option<String>,
    /// Whose code it is: a fork, for a pull request from one. `None` once that's deleted.
    #[serde(default)]
    pub head_repository: Option<HeadRepository>,
    /// Empty for a fork's pull request.
    #[serde(default)]
    pub pull_requests: Vec<RunPullRequest>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct HeadRepository {
    pub full_name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RunPullRequest {
    #[serde(default)]
    pub base: Option<RunBase>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RunBase {
    #[serde(rename = "ref")]
    pub name: String,
}

/// A deployment environment.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Environment {
    pub id: u64,
    pub name: String,
}

/// One attempt in the App's webhook delivery log (`GET /app/hook/deliveries`). A redelivery is a
/// new attempt with the same `guid` (GitHub's `X-GitHub-Delivery`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct HookDelivery {
    pub id: u64,
    pub guid: String,
    /// When GitHub sent it (ISO 8601).
    #[serde(default)]
    pub delivered_at: Option<String>,
    #[serde(default)]
    pub redelivery: bool,
    /// The receiver's HTTP status (0: it couldn't be reached).
    #[serde(default)]
    pub status_code: u16,
    #[serde(default)]
    pub event: Option<String>,
}

impl HookDelivery {
    /// The receiver took it (2xx).
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status_code)
    }
}
