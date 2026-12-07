//! Bitbucket Data Center's records, as its REST API and webhook deliveries share them
//! (developer.atlassian.com/server/bitbucket/rest/, the 8.19 and 9.4 OpenAPI documents), and
//! their drafts. Every field is optional or defaulted: a delivery's entities carry fewer fields
//! than the API's, and versions add them.

use crate::draft::{sha_side, ChangeDraft, ChangeState, PushCommit, PushDraft};
use crate::event::ReviewDraft;
use crate::forge::{Position, RemoteRepo, RepoPath, Side, Verdict};
use crate::MAX_PAGE;
use serde::Deserialize;
use url::Url;

/// A page: `start`/`limit` in, `isLastPage` and `nextPageStart` out.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Paged<T> {
    #[serde(default = "Vec::new")]
    pub values: Vec<T>,
    #[serde(default)]
    pub is_last_page: Option<bool>,
    #[serde(default)]
    pub next_page_start: Option<u64>,
}

impl<T> Paged<T> {
    /// At most [`MAX_PAGE`] rows, whatever the host sent, and what comes after them: a next page
    /// that moves past `start`, the end (the host said `isLastPage` and sent no more than a page),
    /// or neither proven (no next page is followed then).
    pub fn take(mut self, start: u64) -> (Vec<T>, After) {
        let over = self.values.len() > MAX_PAGE;
        self.values.truncate(MAX_PAGE);
        let after = match (self.is_last_page, self.next_page_start) {
            (Some(true), _) if !over => After::End,
            (Some(false), Some(n)) if n > start => After::Next(n),
            _ => After::Unproven,
        };
        (self.values, after)
    }
}

/// What follows a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum After {
    Next(u64),
    End,
    Unproven,
}

impl After {
    pub fn next(self) -> Option<u64> {
        match self {
            After::Next(n) => Some(n),
            _ => None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Href {
    pub href: String,
    pub name: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Links {
    #[serde(rename = "self")]
    pub self_: Vec<Option<Href>>,
    pub clone: Vec<Href>,
}

impl Links {
    pub fn web(&self) -> Option<String> {
        self.self_.iter().flatten().map(|h| h.href.clone()).find(|h| !h.is_empty())
    }
}

/// A user. `name` is the login (what drafts carry as `author`, and what `can_push` takes); `id`
/// is the stable number (a login can be renamed).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct User {
    pub name: String,
    pub slug: String,
    pub id: Option<u64>,
    /// Absent in some payloads: then taken as active.
    pub active: Option<bool>,
}

impl User {
    pub fn login(&self) -> Option<String> {
        Some(self.name.clone()).filter(|n| !n.is_empty())
    }

    pub fn key(&self) -> Option<String> {
        self.id.map(|i| i.to_string())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Project {
    pub key: String,
    pub public: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Repository {
    pub id: Option<u64>,
    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub project: Project,
    pub public: bool,
    pub archived: bool,
    /// The configured default branch, where the version sends it.
    pub default_branch: Option<String>,
    pub links: Links,
}

impl Repository {
    /// `KEY/slug`, a personal repository's key being `~USER`.
    pub fn path(&self) -> String {
        format!("{}/{}", self.project.key, self.slug)
    }

    /// As roll sees it. `base` is the connection's web address: the clone and web URLs come
    /// from the host's own links only when they're on it (a server whose base URL setting is
    /// wrong gives others), else they're made from `base`.
    pub fn remote(&self, base: &Url, can_push: Option<bool>) -> RemoteRepo {
        let root = base.as_str().trim_end_matches('/');
        let on_base = |href: &str| Url::parse(href).ok().filter(|u| u.origin() == base.origin());
        let web_url = self
            .links
            .web()
            .and_then(|h| on_base(&h).map(|_| h))
            .map(|h| h.trim_end_matches('/').trim_end_matches("/browse").to_owned())
            .unwrap_or_else(|| format!("{root}/projects/{}/repos/{}", self.project.key, self.slug));
        let clone_url = self
            .links
            .clone
            .iter()
            // Bitbucket names its HTTP(S) clone link `http` whatever the scheme.
            .find(|c| c.name == "http")
            .and_then(|c| on_base(&c.href))
            .map(|mut u| {
                let _ = u.set_username("");
                let _ = u.set_password(None);
                u.to_string()
            })
            .unwrap_or_else(|| format!("{root}/scm/{}/{}.git", self.project.key.to_lowercase(), self.slug));
        RemoteRepo {
            id: self.id.map(|i| i.to_string()).unwrap_or_default(),
            path: RepoPath(self.path()),
            description: self.description.clone().filter(|d| !d.is_empty()),
            default_branch: self.default_branch.as_deref().map(branch_name).filter(|b| !b.is_empty()),
            // Readable without signing in when the repository or its project is public.
            private: !(self.public || self.project.public),
            web_url,
            clone_url,
            can_push,
            archived: self.archived,
        }
    }
}

/// `refs/heads/main` → `main`; a bare name stays.
pub(super) fn branch_name(r: &str) -> String {
    r.strip_prefix("refs/heads/").unwrap_or(r).to_owned()
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Ref {
    pub id: String,
    pub display_id: String,
    pub latest_commit: String,
    pub repository: Option<Repository>,
}

impl Ref {
    fn branch(&self) -> String {
        match self.id.strip_prefix("refs/heads/") {
            Some(b) => b.to_owned(),
            None if !self.display_id.is_empty() => self.display_id.clone(),
            None => self.id.clone(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Participant {
    pub user: User,
    pub role: String,
    pub status: String,
    pub last_reviewed_commit: Option<String>,
}

impl Participant {
    pub fn verdict(&self) -> Option<Verdict> {
        match self.status.as_str() {
            "APPROVED" => Some(Verdict::Approve),
            "NEEDS_WORK" => Some(Verdict::RequestChanges),
            "UNAPPROVED" => Some(Verdict::Comment),
            _ => None,
        }
    }

    /// Their verdict as a review: named after them (by id where the host says), so the next one
    /// replaces it, as each person has one status on a pull request.
    pub fn review(&self, change: u64, url: Option<String>, verdict: Verdict) -> Option<ReviewDraft> {
        let who = self.user.key().or_else(|| self.user.login())?;
        Some(ReviewDraft {
            change,
            id: format!("verdict:{who}"),
            author: self.user.login(),
            author_id: self.user.key(),
            verdict,
            body: String::new(),
            // A status says nothing of its author's rights: the caller asks `can_push`.
            outside: true,
            head: self.last_reviewed_commit.clone().filter(|h| !h.is_empty()),
            url,
        })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct PullRequest {
    pub id: u64,
    pub version: Option<i64>,
    pub title: String,
    pub description: Option<String>,
    pub state: String,
    pub draft: Option<bool>,
    /// Milliseconds since the epoch.
    pub updated_date: Option<i64>,
    pub from_ref: Ref,
    pub to_ref: Ref,
    pub author: Option<Participant>,
    pub reviewers: Vec<Participant>,
    pub participants: Vec<Participant>,
    pub links: Links,
}

impl PullRequest {
    pub fn draft(&self) -> ChangeDraft {
        let (from, to) = (self.from_ref.repository.as_ref(), self.to_ref.repository.as_ref());
        let fork = match (from, to) {
            (Some(f), Some(t)) if f.id != t.id || f.path() != t.path() => Some(f.path()),
            _ => None,
        };
        ChangeDraft {
            number: self.id,
            title: self.title.clone(),
            body: self.description.clone().unwrap_or_default(),
            head_ref: self.from_ref.branch(),
            head_sha: self.from_ref.latest_commit.clone(),
            base_ref: self.to_ref.branch(),
            base_sha: self.to_ref.latest_commit.clone(),
            state: match self.state.as_str() {
                "OPEN" => ChangeState::Open,
                "MERGED" => ChangeState::Merged,
                _ => ChangeState::Closed,
            },
            draft: self.draft.unwrap_or(false),
            url: self.links.web(),
            author: self.author.as_ref().and_then(|a| a.user.login()),
            author_name: None,
            fork,
            // A pull request whose source repository is gone: outside code still.
            outside: from.is_none(),
            // Data Center keeps the head on the target repository (`refs/pull-requests/N/from`):
            // a fork's head is fetched from there, never with the fork's address.
            head_clone_url: None,
            labels: Vec::new(),
        }
    }

    pub fn url(&self) -> Option<String> {
        self.links.web()
    }

    /// Everyone with a status on it, the author aside, once each.
    pub fn deciders(&self) -> Vec<&Participant> {
        let mut seen = std::collections::HashSet::new();
        self.reviewers
            .iter()
            .chain(&self.participants)
            .filter(|p| p.role != "AUTHOR")
            .filter(|p| seen.insert(p.user.key().or_else(|| p.user.login()).unwrap_or_default()))
            .collect()
    }
}

/// A path in an anchor: a string in requests, `{components, parent, name, toString}` in answers.
#[derive(Debug, Default)]
pub(super) struct PathValue(pub String);

impl<'de> Deserialize<'de> for PathValue {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        let s = match &v {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Object(o) => match (o.get("toString").and_then(|t| t.as_str()), o.get("components").and_then(|c| c.as_array())) {
                (Some(t), _) => t.to_owned(),
                (None, Some(c)) => c.iter().filter_map(|p| p.as_str()).collect::<Vec<_>>().join("/"),
                _ => String::new(),
            },
            _ => String::new(),
        };
        Ok(PathValue(s))
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Anchor {
    pub path: PathValue,
    pub line: Option<u64>,
    pub line_type: String,
    pub file_type: String,
}

impl Anchor {
    /// Its line, on the side it's on: `TO` the pull request's version, `FROM` the one it changes.
    /// A comment on a whole file has no line.
    pub fn at(&self) -> Option<Position> {
        let line = self.line.filter(|l| *l > 0)?;
        let side = match (self.file_type.as_str(), self.line_type.as_str()) {
            ("FROM", _) | ("", "REMOVED") => Side::Old,
            _ => Side::New,
        };
        (!self.path.0.is_empty()).then(|| Position { path: self.path.0.clone(), side, line, start_line: line })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Parent {
    pub id: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Comment {
    pub id: u64,
    pub version: Option<i64>,
    pub text: String,
    pub author: Option<User>,
    pub anchor: Option<Anchor>,
    pub parent: Option<Parent>,
    pub thread_resolved: Option<bool>,
}

/// One ref a `repo:refs_changed` moved.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct RefChange {
    #[serde(rename = "ref")]
    pub reference: MinimalRef,
    pub ref_id: String,
    pub from_hash: String,
    pub to_hash: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct MinimalRef {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct PushedCommit {
    pub id: String,
    pub message: String,
    pub author: Option<Person>,
    pub author_timestamp: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Person {
    pub name: String,
    pub email_address: String,
}

impl RefChange {
    /// The push as a draft; `None` for refs that are neither branches nor tags. `commits` are the
    /// delivery's (the newest few of the whole push): they go with the ref they end at.
    pub fn draft(&self, sender: Option<String>, commits: &[PushedCommit]) -> Option<PushDraft> {
        let name = [self.reference.id.as_str(), self.ref_id.as_str()].into_iter().find(|r| r.starts_with("refs/"))?.to_owned();
        if !(name.starts_with("refs/heads/") || name.starts_with("refs/tags/")) {
            return None;
        }
        let after = sha_side(&self.to_hash);
        let mine = after.is_some() && commits.first().is_some_and(|c| Some(&c.id) == after.as_ref());
        Some(PushDraft {
            ref_name: name,
            before: sha_side(&self.from_hash),
            after,
            // Data Center doesn't say whether an update rewrote history.
            forced: false,
            default_branch: false,
            commits: if mine {
                commits
                    .iter()
                    .map(|c| {
                        let some = |s: &str| Some(s.to_owned()).filter(|s| !s.is_empty());
                        PushCommit {
                            id: c.id.clone(),
                            message: c.message.clone(),
                            author_name: c.author.as_ref().and_then(|a| some(&a.name)),
                            author_email: c.author.as_ref().and_then(|a| some(&a.email_address)),
                            timestamp: c.author_timestamp.and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.to_rfc3339()),
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            },
            sender,
        })
    }
}

/// A pull request's diff of one file (`…/diff/{path}`), for anchoring a comment. The OpenAPI
/// document gives the answer as one file's diff (`hunks` at the top); servers have long wrapped it
/// as `{fromHash, toHash, diffs: […]}`. Both are read.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Diff {
    pub from_hash: Option<String>,
    pub to_hash: Option<String>,
    pub diffs: Vec<FileDiff>,
    pub hunks: Vec<Hunk>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct FileDiff {
    pub hunks: Vec<Hunk>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Hunk {
    pub segments: Vec<Segment>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Segment {
    #[serde(rename = "type")]
    pub kind: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct DiffLine {
    pub source: u64,
    pub destination: u64,
}

impl Diff {
    /// The type of the hunk `line` of `side` is in (`ADDED`, `REMOVED` or `CONTEXT`), if the diff
    /// shows it.
    pub fn line_type(&self, side: Side, line: u64) -> Option<&str> {
        self.diffs.iter().flat_map(|d| &d.hunks).chain(&self.hunks).flat_map(|h| &h.segments).find_map(|s| {
            let ok = match (side, s.kind.as_str()) {
                (Side::New, "ADDED" | "CONTEXT") => s.lines.iter().any(|l| l.destination == line),
                (Side::Old, "REMOVED" | "CONTEXT") => s.lines.iter().any(|l| l.source == line),
                _ => false,
            };
            ok.then_some(s.kind.as_str())
        })
    }
}
