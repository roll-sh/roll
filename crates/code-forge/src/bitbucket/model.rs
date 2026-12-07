//! Bitbucket's records, as the REST API and webhook deliveries share them, and their drafts.
//! Every field is optional or defaulted: Atlassian adds and drops fields, and a delivery's
//! entities carry fewer than the API's.

use crate::draft::{sha_side, ChangeDraft, ChangeState, PushCommit, PushDraft};
use crate::forge::{RemoteRepo, RepoPath};
use crate::MAX_PAGE;
use serde::Deserialize;
use url::Url;

#[derive(Debug, Deserialize)]
pub(super) struct Paged<T> {
    #[serde(default = "Vec::new")]
    pub values: Vec<T>,
    /// The next page as a full URL; absent on the last.
    #[serde(default)]
    pub next: Option<String>,
}

impl<T> Paged<T> {
    /// At most [`MAX_PAGE`] rows, whatever the host sent.
    pub fn take(mut self) -> (Vec<T>, Option<String>) {
        self.values.truncate(MAX_PAGE);
        (self.values, self.next)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Href {
    pub href: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct CloneLink {
    pub name: String,
    pub href: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Links {
    pub html: Option<Href>,
    pub clone: Vec<CloneLink>,
}

impl Links {
    pub(super) fn html(&self) -> Option<String> {
        self.html.as_ref().map(|h| h.href.clone()).filter(|h| !h.is_empty())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Named {
    pub name: String,
}

/// A user, team or app user. Bitbucket dropped usernames from the API (GDPR, 2019): the
/// `{uuid}` is the one stable handle, and what [`crate::Forge::can_push`] takes.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Account {
    pub uuid: Option<String>,
    pub account_id: Option<String>,
    pub nickname: Option<String>,
    pub display_name: Option<String>,
}

impl Account {
    pub fn id(&self) -> Option<String> {
        self.uuid.clone().or_else(|| self.account_id.clone())
    }

    /// How Bitbucket shows the account to people (its nickname, else its display name): never
    /// what roll tells it by, since both can change and repeat.
    pub fn name(&self) -> Option<String> {
        [&self.nickname, &self.display_name].into_iter().flatten().map(|n| n.trim()).find(|n| !n.is_empty()).map(|n| n.chars().take(100).collect())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Repository {
    pub uuid: String,
    pub full_name: String,
    pub description: Option<String>,
    pub is_private: bool,
    pub mainbranch: Option<Named>,
    pub links: Links,
}

impl Repository {
    pub fn remote(&self, can_push: Option<bool>) -> RemoteRepo {
        let web_url = self.links.html().unwrap_or_default();
        let clone_url = self
            .links
            .clone
            .iter()
            .find(|c| c.name == "https")
            .map(|c| without_userinfo(&c.href))
            .unwrap_or_else(|| format!("{web_url}.git"));
        RemoteRepo {
            id: self.uuid.clone(),
            path: RepoPath(self.full_name.clone()),
            description: self.description.clone().filter(|d| !d.is_empty()),
            default_branch: self.mainbranch.as_ref().map(|b| b.name.clone()).filter(|n| !n.is_empty()),
            private: self.is_private,
            web_url,
            clone_url,
            can_push,
            // Bitbucket Cloud has no archived repositories.
            archived: false,
        }
    }
}

/// Signed in, Bitbucket's clone links carry the account (`https://name@bitbucket.org/…`): the
/// clone URL is credential-free, git gets the username from [`crate::Forge::git_credentials`].
fn without_userinfo(href: &str) -> String {
    match Url::parse(href) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.into()
        }
        Err(_) => href.to_owned(),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Commit {
    pub hash: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Endpoint {
    pub branch: Named,
    pub commit: Option<Commit>,
    pub repository: Option<Repository>,
}

impl Endpoint {
    pub fn hash(&self) -> &str {
        self.commit.as_ref().map_or("", |c| c.hash.as_str())
    }

    fn repo_name(&self) -> Option<&str> {
        self.repository.as_ref().map(|r| r.full_name.as_str()).filter(|n| !n.is_empty())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct PullRequest {
    pub id: u64,
    pub title: String,
    pub description: Option<String>,
    pub state: String,
    /// Absent on pull requests from before Bitbucket had drafts.
    pub draft: Option<bool>,
    pub author: Option<Account>,
    pub source: Endpoint,
    pub destination: Endpoint,
    pub links: Links,
    /// Everyone who took part, each with their verdict now (one per person).
    pub participants: Vec<Participant>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Participant {
    pub user: Option<Account>,
    /// `approved`, `changes_requested`, or none.
    pub state: Option<String>,
    pub approved: bool,
}

impl PullRequest {
    /// Its draft, with the 12-character hashes Bitbucket puts in pull requests: the client
    /// swaps in full ones ([`super::Client::change`]); a delivery can't.
    pub fn draft(&self) -> ChangeDraft {
        let fork = match (self.source.repo_name(), self.destination.repo_name()) {
            (Some(s), Some(d)) if s != d => Some(s.to_owned()),
            _ => None,
        };
        let head_clone_url = fork.as_ref().and_then(|_| self.fork_clone_url());
        ChangeDraft {
            number: self.id,
            title: self.title.clone(),
            body: self.description.clone().unwrap_or_default(),
            head_ref: self.source.branch.name.clone(),
            head_sha: self.source.hash().to_owned(),
            base_ref: self.destination.branch.name.clone(),
            // Bitbucket only reports the base's short hash; roll reads the base over git.
            base_sha: String::new(),
            state: match self.state.as_str() {
                "OPEN" => ChangeState::Open,
                "MERGED" => ChangeState::Merged,
                // DECLINED, and SUPERSEDED (an older Bitbucket state for replaced pull requests).
                _ => ChangeState::Closed,
            },
            draft: self.draft.unwrap_or(false),
            url: self.links.html(),
            author: self.author.as_ref().and_then(Account::id),
            author_name: self.author.as_ref().and_then(Account::name),
            fork,
            // A deleted fork's pull request names no source repository: its code is still outside.
            outside: self.source.repo_name().is_none(),
            head_clone_url,
            // Bitbucket pull requests have no labels.
            labels: Vec::new(),
        }
    }

    /// Where git fetches a fork's head: its page's URL plus `.git`, only when the fork's page is on
    /// the same host as the base repository's (Bitbucket keeps no ref for a pull request's head).
    fn fork_clone_url(&self) -> Option<String> {
        let source = self.source.repository.as_ref()?.links.html()?;
        let base = self.destination.repository.as_ref()?.links.html()?;
        let (s, b) = (Url::parse(&source).ok()?, Url::parse(&base).ok()?);
        if s.origin() != b.origin() || !s.username().is_empty() || s.password().is_some() {
            return None;
        }
        Some(format!("{}.git", source.trim_end_matches('/')))
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Comment {
    pub id: u64,
    pub content: Content,
    pub links: Links,
    /// On lines: `to` in the new file, `from` in the old one.
    pub inline: Option<Inline>,
    /// The comment it answers.
    pub parent: Option<Parent>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Inline {
    pub path: String,
    pub from: Option<u64>,
    pub to: Option<u64>,
}

impl Inline {
    pub fn at(&self) -> Option<crate::forge::Position> {
        use crate::forge::{Position, Side};
        let (side, line) = match (self.to, self.from) {
            (Some(l), _) => (Side::New, l),
            (None, Some(l)) => (Side::Old, l),
            (None, None) => return None,
        };
        (!self.path.is_empty()).then(|| Position { path: self.path.clone(), side, line: line.max(1), start_line: line.max(1) })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Parent {
    pub id: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Content {
    pub raw: String,
}

impl Comment {
    pub fn url(&self) -> Option<String> {
        self.links.html()
    }
}

/// One ref a `repo:push` moved.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct RefChange {
    pub new: Option<RefState>,
    pub old: Option<RefState>,
    pub forced: bool,
    pub commits: Vec<PushedCommit>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct RefState {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub target: Option<Commit>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct PushedCommit {
    pub hash: String,
    pub message: String,
    pub date: Option<String>,
    pub author: Option<Author>,
}

/// A commit's author: `raw` is the git `Name <email>`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Author {
    pub raw: String,
}

impl RefChange {
    /// The push as a draft; `None` for refs that are neither branches nor tags.
    pub fn draft(&self, sender: Option<String>) -> Option<PushDraft> {
        let side = self.new.as_ref().or(self.old.as_ref())?;
        let prefix = match side.kind.as_str() {
            "branch" => "refs/heads/",
            "tag" | "annotated_tag" => "refs/tags/",
            _ => return None,
        };
        let sha = |s: &Option<RefState>| s.as_ref().and_then(|s| s.target.as_ref()).and_then(|c| sha_side(&c.hash));
        Some(PushDraft {
            ref_name: format!("{prefix}{}", side.name),
            before: sha(&self.old),
            after: sha(&self.new),
            forced: self.forced,
            // A delivery's repository doesn't say which branch is the main one.
            default_branch: false,
            // As Bitbucket lists them: the newest five at most.
            commits: self
                .commits
                .iter()
                .map(|c| {
                    let (name, email) = c.author.as_ref().map(|a| split_author(&a.raw)).unwrap_or_default();
                    PushCommit { id: c.hash.clone(), message: c.message.clone(), author_name: name, author_email: email, timestamp: c.date.clone() }
                })
                .collect(),
            sender,
        })
    }
}

/// `Ada Lovelace <ada@example.com>` into its name and email.
fn split_author(raw: &str) -> (Option<String>, Option<String>) {
    let some = |s: &str| Some(s.trim().to_owned()).filter(|s| !s.is_empty());
    match raw.rsplit_once('<') {
        Some((name, rest)) if rest.ends_with('>') => (some(name), some(&rest[..rest.len() - 1])),
        _ => (some(raw), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authors_split_into_name_and_email() {
        assert_eq!(split_author("Ada Lovelace <ada@example.com>"), (Some("Ada Lovelace".into()), Some("ada@example.com".into())));
        assert_eq!(split_author("ada"), (Some("ada".into()), None));
        assert_eq!(split_author(""), (None, None));
    }
}
