//! What roll asks of a host. One [`Forge`] is one connection: a host (its base URL) and the
//! credentials someone gave roll for it. What a host can't do answers
//! [`ForgeError::Unsupported`] (the defaults here), and [`Features`] says so up front, so the
//! caller can offer only what works.

use crate::draft::{ChangeDraft, DraftState, WorkItemDraft};
use crate::error::ForgeError;
use crate::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// The hosts roll connects to. `Git` is any remote that speaks git over HTTPS and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostKind {
    GitHub,
    GitLab,
    /// Bitbucket Cloud.
    Bitbucket,
    /// Bitbucket Data Center (formerly Bitbucket Server): someone's own server.
    #[serde(rename = "bitbucket-dc")]
    BitbucketDc,
    /// Gitea, Forgejo and Codeberg: one API.
    Gitea,
    Azure,
    Git,
}

impl HostKind {
    pub const ALL: [HostKind; 7] =
        [HostKind::GitHub, HostKind::GitLab, HostKind::Bitbucket, HostKind::BitbucketDc, HostKind::Gitea, HostKind::Azure, HostKind::Git];

    /// The name in the API, in `repos.source` and before `#` in a draft's `external_id`.
    pub fn as_str(self) -> &'static str {
        match self {
            HostKind::GitHub => "github",
            HostKind::GitLab => "gitlab",
            HostKind::Bitbucket => "bitbucket",
            // The product's name since Bitbucket Server ended (2024): what its people search for.
            HostKind::BitbucketDc => "bitbucket-dc",
            HostKind::Gitea => "gitea",
            HostKind::Azure => "azure",
            HostKind::Git => "git",
        }
    }

    pub fn parse(s: &str) -> Option<HostKind> {
        HostKind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// The ref a merge request's head is fetched from on the base repository, where the host
    /// keeps one. Elsewhere the head comes from the draft's `head_clone_url` and `head_ref`.
    pub fn change_head_ref(self, number: u64) -> Option<String> {
        match self {
            HostKind::GitHub | HostKind::Gitea => Some(format!("refs/pull/{number}/head")),
            HostKind::GitLab => Some(format!("refs/merge-requests/{number}/head")),
            HostKind::BitbucketDc => Some(format!("refs/pull-requests/{number}/from")),
            // Azure only keeps the would-be merge (`refs/pull/N/merge`), Bitbucket Cloud nothing.
            HostKind::Azure | HostKind::Bitbucket | HostKind::Git => None,
        }
    }
}

impl std::fmt::Display for HostKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a connection can do, so the caller offers only that.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Features {
    /// Issues become work items.
    pub issues: bool,
    /// Merge requests become changes.
    pub changes: bool,
    /// roll registers its own webhook ([`Forge::ensure_hook`]). Without it roll polls.
    pub hooks: bool,
    /// Commit statuses ([`Forge::set_status`]).
    pub statuses: bool,
    /// The repositories the credentials reach can be listed ([`Forge::repositories`]).
    pub listing: bool,
}

/// A secret that doesn't print: a token, a webhook secret.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Secret {
        Secret(s.into())
    }

    /// The value, for the one place that sends it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// A repository on a host, as the host names it in URLs: `owner/name`, GitLab's
/// `group/subgroup/project`, Azure's `organization/project/repository`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RepoPath(pub String);

impl RepoPath {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The last segment: the repository's own name.
    pub fn name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }
}

/// A repository as its host describes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteRepo {
    /// The host's own id, as text: a rename never hands it to someone else.
    pub id: String,
    pub path: RepoPath,
    pub description: Option<String>,
    pub default_branch: Option<String>,
    pub private: bool,
    /// Where people read it.
    pub web_url: String,
    /// Where git reaches it over HTTPS, without credentials.
    pub clone_url: String,
    /// The credentials can push to it. `None` where the host doesn't say.
    pub can_push: Option<bool>,
    pub archived: bool,
}

/// What someone gave roll for a host. Each host module reads what it needs and refuses what it
/// can't use.
#[derive(Clone, Debug, Default)]
pub struct Login {
    /// How the host takes the token, in the host module's words (GitLab: `access`, sent as
    /// `PRIVATE-TOKEN`, or `oauth`, a Bearer; Bitbucket: `access` or `api`). `None`: the host's
    /// usual kind of token.
    pub scheme: Option<String>,
    /// The account's username or email, where the host needs one next to the token (a
    /// Bitbucket API token's email).
    pub username: Option<String>,
    pub token: Secret,
    /// The host's grouping a connection is to, where the host needs one (Bitbucket's workspace).
    pub workspace: Option<String>,
}

/// What git sends as HTTP Basic for a fetch or a push. Short-lived where the host mints them.
#[derive(Clone, Debug)]
pub struct GitCredentials {
    pub username: String,
    pub password: Secret,
}

#[derive(Clone, Debug, Default)]
pub struct PageRequest {
    /// The cursor the last page gave; `None` for the first page.
    pub cursor: Option<String>,
    /// How many to ask for, up to [`crate::MAX_PAGE`].
    pub limit: usize,
    /// Only names containing this, where the host can search.
    pub search: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// `None` on the last page.
    pub next: Option<String>,
}

/// An issue or a merge request, for comments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Thread {
    Issue(u64),
    Change(u64),
}

/// The webhook roll wants on a repository.
#[derive(Clone, Debug)]
pub struct HookSpec {
    /// Where the host delivers: roll's URL for this connection.
    pub url: String,
    /// What deliveries are signed with, or carry, depending on the host.
    pub secret: Secret,
}

/// A merge request roll opens on the host (an agent's fallback, chat ops' `pr`).
#[derive(Clone, Debug)]
pub struct NewChange {
    pub title: String,
    /// Through [`crate::body`], as every body roll writes (GitLab runs quick actions in
    /// descriptions too).
    pub body: crate::body::Body,
    /// Branch names on the host's repository.
    pub head: String,
    pub base: String,
    pub draft: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitState {
    Pending,
    Success,
    Failure,
    Error,
}

/// One of roll's checks on a commit, as the host shows it.
#[derive(Clone, Debug)]
pub struct CommitStatus {
    /// The check's name on the host (`roll/test`): one status per context per commit.
    pub context: String,
    pub state: CommitState,
    pub description: String,
    pub target_url: Option<String>,
}

/// Which version of a file a line is in: the one the merge request changes (`Old`) or its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Old,
    New,
}

/// Lines of a merge request's diff: `start_line..=line`, 1-based, of `path` on `side`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    pub path: String,
    pub side: Side,
    pub line: u64,
    pub start_line: u64,
}

/// The account a connection's credentials act as ([`Forge::whoami`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Me {
    /// As drafts name an author (GitLab's and Gitea's username, Bitbucket's `{uuid}`, Azure's
    /// unique name).
    pub name: String,
    /// The host's stable id for the account: a username can change hands, this can't. Replacing a
    /// connection's token compares it. Authors are told by it only where drafts carry it too
    /// ([`crate::CommentDraft::author_id`]); Azure's don't, so its authors are told by name.
    pub id: Option<String>,
    /// Which product answers, where one kind of host is several (`gitea` or `forgejo`); `None`
    /// where it's one product, or the host didn't say.
    pub product: Option<String>,
    /// The account is a bot the host made for this one token (a GitLab project or group access
    /// token's): any other token is another account, so a new token never replaces it in place.
    pub bot: bool,
}

/// What a host made of roll's verdict ([`Forge::set_verdict`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Placed {
    /// The host kept the body with the verdict (else the caller says it in a comment).
    pub kept_body: bool,
    /// The review the host made for it, where taking it back is by that id (Gitea's): the caller
    /// keeps it and hands it back as `given`.
    pub review: Option<String>,
}

/// What a review decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Approve,
    RequestChanges,
    /// Neither: a review that only comments, or a verdict taken back.
    Comment,
}

fn unsupported<T>(what: &'static str, host: HostKind) -> Result<T> {
    Err(ForgeError::Unsupported { what, host })
}

/// One connection to a host. Every call is idempotent or safe to repeat: the caller retries
/// [`ForgeError::retryable`] failures from a durable queue.
#[async_trait]
pub trait Forge: Send + Sync {
    fn kind(&self) -> HostKind;
    fn features(&self) -> Features;

    /// The repository as the host has it now. `repo` may be its path or the host's id for it
    /// ([`RemoteRepo::id`]): a rename or a move changes the path, never the id.
    async fn repository(&self, repo: &RepoPath) -> Result<RemoteRepo>;

    /// The repositories the credentials reach, for the picker.
    async fn repositories(&self, _page: PageRequest) -> Result<Page<RemoteRepo>> {
        unsupported("repository listing", self.kind())
    }

    /// What git authenticates with to fetch from and push to `repo`; `None` reads it anonymously
    /// (a plain remote given no login). Every host with an API answers `Some`.
    async fn git_credentials(&self, repo: &RepoPath) -> Result<Option<GitCredentials>>;

    /// Whether only some people may push to `branch`. `None` where the host doesn't say.
    async fn branch_protected(&self, _repo: &RepoPath, _branch: &str) -> Result<Option<bool>> {
        Ok(None)
    }

    /// Whether `user` (the host's login) can push to `repo`: what makes an author inside.
    async fn can_push(&self, _repo: &RepoPath, _user: &str) -> Result<bool> {
        unsupported("permissions", self.kind())
    }

    /// The account the credentials act as, in the form drafts carry as `author` (GitLab's and
    /// Gitea's username, Bitbucket's `{uuid}`, Azure's unique name): what roll writes on the host
    /// comes back under it.
    async fn whoami(&self) -> Result<Me> {
        unsupported("who am I", self.kind())
    }

    /// Make sure roll's webhook is on `repo`, once, pointing at `hook.url` with `hook.secret`:
    /// the host's id for it. Calling it again updates the same hook.
    async fn ensure_hook(&self, _repo: &RepoPath, _hook: &HookSpec) -> Result<String> {
        unsupported("webhooks", self.kind())
    }

    /// Remove the hook [`Forge::ensure_hook`] made; one that's already gone is fine.
    async fn remove_hook(&self, _repo: &RepoPath, _id: &str) -> Result<()> {
        unsupported("webhooks", self.kind())
    }

    /// Issues, open ones first seen and any updated since `since` (RFC 3339), oldest update
    /// first, so a caller that stops keeps a usable cursor.
    async fn issues(&self, _repo: &RepoPath, _since: Option<&str>, _page: PageRequest) -> Result<Page<WorkItemDraft>> {
        unsupported("issues", self.kind())
    }

    /// Merge requests, the same way as [`Forge::issues`].
    async fn changes(&self, _repo: &RepoPath, _since: Option<&str>, _page: PageRequest) -> Result<Page<ChangeDraft>> {
        unsupported("merge requests", self.kind())
    }

    /// One merge request as the host has it now: for a delivery's partial draft (a short or
    /// missing head sha).
    async fn change(&self, _repo: &RepoPath, _number: u64) -> Result<ChangeDraft> {
        unsupported("merge requests", self.kind())
    }

    /// Comment on an issue or a merge request: the host's id for the comment.
    async fn comment(&self, _repo: &RepoPath, _on: Thread, _body: &crate::body::Body) -> Result<String> {
        unsupported("comments", self.kind())
    }

    /// Replace a comment roll made.
    async fn edit_comment(&self, _repo: &RepoPath, _on: Thread, _id: &str, _body: &crate::body::Body) -> Result<()> {
        unsupported("comments", self.kind())
    }

    /// Close an issue as `state` (hosts without "not planned" just close it); reopen with
    /// [`DraftState::Open`].
    async fn set_issue_state(&self, _repo: &RepoPath, _number: u64, _state: DraftState) -> Result<()> {
        unsupported("issues", self.kind())
    }

    /// Close a merge request without merging it: roll landed it, or it was closed in roll.
    async fn close_change(&self, _repo: &RepoPath, _number: u64) -> Result<()> {
        unsupported("merge requests", self.kind())
    }

    /// Open a merge request from a branch already pushed to the host.
    async fn open_change(&self, _repo: &RepoPath, _new: &NewChange) -> Result<ChangeDraft> {
        unsupported("merge requests", self.kind())
    }

    /// Start a thread on lines of merge request `number`'s diff, whose head roll knows as `head`:
    /// the host's id for the thread (what [`Forge::reply`] and [`Forge::resolve_thread`] take).
    /// Lines the host's diff doesn't have are refused ([`ForgeError::Refused`]).
    async fn start_thread(&self, _repo: &RepoPath, _number: u64, _head: &str, _at: &Position, _body: &crate::body::Body) -> Result<String> {
        unsupported("line comments", self.kind())
    }

    /// Reply in a thread [`Forge::start_thread`] made or a webhook named: the reply's id.
    async fn reply(&self, _repo: &RepoPath, _number: u64, _thread: &str, _body: &crate::body::Body) -> Result<String> {
        unsupported("line comments", self.kind())
    }

    /// Resolve a thread, or reopen it.
    async fn resolve_thread(&self, _repo: &RepoPath, _number: u64, _thread: &str, _resolved: bool) -> Result<()> {
        unsupported("resolving threads", self.kind())
    }

    /// The credentials' own verdict on merge request `number` (whose head roll knows as `head`):
    /// an approval, a request for changes, or ([`Verdict::Comment`]) neither any more. `body`
    /// goes with it where the host keeps a review's text. `given` is every [`Placed::review`] an
    /// earlier call answered that hasn't been taken back: where the host keeps a verdict as a
    /// review of its own (Gitea), neither any more takes back exactly those, by id, never by
    /// finding them in a list that may be too long to read.
    async fn set_verdict(&self, _repo: &RepoPath, _number: u64, _head: &str, _verdict: Verdict, _body: &crate::body::Body, _given: &[String]) -> Result<Placed> {
        unsupported("reviews", self.kind())
    }

    /// Each person's verdict on merge request `number` now, where the host keeps reviews that a
    /// webhook doesn't report the end of (Gitea's dismissals): one per person who ever decided,
    /// [`Verdict::Comment`] once nothing of theirs decides any more.
    async fn reviews(&self, _repo: &RepoPath, _number: u64) -> Result<Vec<crate::event::ReviewDraft>> {
        unsupported("reading reviews", self.kind())
    }

    /// Report one of roll's checks on a commit.
    async fn set_status(&self, _repo: &RepoPath, _sha: &str, _status: &CommitStatus) -> Result<()> {
        unsupported("commit statuses", self.kind())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_names_round_trip() {
        for k in HostKind::ALL {
            assert_eq!(HostKind::parse(k.as_str()), Some(k));
        }
        assert_eq!(HostKind::parse("svn"), None);
    }

    #[test]
    fn a_secret_never_prints() {
        assert_eq!(format!("{:?}", Secret::new("glpat-abc")), "Secret(…)");
    }
}
