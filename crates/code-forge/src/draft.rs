//! A host's records as plain drafts. code-control turns these into work items, changes and landed
//! history; nothing here knows roll's ids. The shapes are `code-github`'s `mapping` drafts with
//! the host taken out of the names.

/// Where a host's issue stands, in work-item terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftState {
    Open,
    /// Closed as done (or closed with no reason).
    Completed,
    /// Closed as not planned (won't fix, duplicate), on hosts that tell the two apart.
    NotPlanned,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkItemDraft {
    /// `<host kind>#<number>` (`gitlab#12`): unique within the connected repository.
    pub external_id: String,
    pub number: u64,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub state: DraftState,
    pub url: Option<String>,
    pub author: Option<String>,
    /// The author can't push to the repo, or the host didn't say: anyone can open an issue on a
    /// public repository.
    pub outside: bool,
    pub updated_at: Option<String>,
}

/// Where a host's merge request (pull request) stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeState {
    Open,
    Closed,
    /// Merged on the host (not by roll).
    Merged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeDraft {
    /// The merge request's number on the host (GitLab's `iid`, Bitbucket's and Azure's id).
    pub number: u64,
    pub title: String,
    pub body: String,
    /// Branch names, without `refs/heads/`.
    pub head_ref: String,
    pub head_sha: String,
    pub base_ref: String,
    /// The base branch's sha as the host reported it; empty where it doesn't.
    pub base_sha: String,
    pub state: ChangeState,
    pub draft: bool,
    pub url: Option<String>,
    /// The account that opened it, as the host names it to roll (what `can_push` and roll's own
    /// account are compared with): GitLab's and Gitea's username, Bitbucket Cloud's `{uuid}`,
    /// Bitbucket Data Center's login, Azure's unique name. `None` where the record doesn't say
    /// (a GitLab delivery whose actor isn't the author).
    pub author: Option<String>,
    /// How the host shows that account to people, where it isn't `author` (Bitbucket Cloud's
    /// nickname for its `{uuid}`); `None`: `author` is it.
    pub author_name: Option<String>,
    /// The head repository's path when it isn't the base repository (a fork). `None` for
    /// same-repo merge requests. A fork's code is outside code: `trusted: false` in roll.
    pub fork: Option<String>,
    /// Outside code that isn't a fork's: its author may not be able to push (Gitea's and
    /// Forgejo's AGit flow, a head pushed to `refs/for/…`). Untrusted in roll, as a fork's is.
    pub outside: bool,
    /// Clone URL for fetching `head_sha` from a fork.
    pub head_clone_url: Option<String>,
    pub labels: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushCommit {
    pub id: String,
    pub message: String,
    pub author_name: Option<String>,
    pub author_email: Option<String>,
    pub timestamp: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushDraft {
    /// Full ref, `refs/heads/main`.
    pub ref_name: String,
    /// `None` for a created ref.
    pub before: Option<String>,
    /// `None` for a deleted ref.
    pub after: Option<String>,
    pub forced: bool,
    /// The ref is the repository's default branch, when the delivery says which that is.
    pub default_branch: bool,
    /// The commits as the host reports them (hosts cap the list); the full set comes over git.
    pub commits: Vec<PushCommit>,
    pub sender: Option<String>,
}

impl PushDraft {
    /// The branch name for `refs/heads/*` pushes (tags and other refs return `None`).
    pub fn branch(&self) -> Option<&str> {
        self.ref_name.strip_prefix("refs/heads/")
    }
}

/// The all-zero sha hosts send for the missing side of a created or deleted ref: `None`.
pub fn sha_side(sha: &str) -> Option<String> {
    (!sha.is_empty() && !sha.bytes().all(|b| b == b'0')).then(|| sha.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zero_sha_is_a_missing_side() {
        assert_eq!(sha_side("0000000000000000000000000000000000000000"), None);
        assert_eq!(sha_side(""), None);
        assert_eq!(sha_side("a1b2"), Some("a1b2".into()));
    }
}
