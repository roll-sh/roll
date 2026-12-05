//! A webhook delivery from a host. Each host module has the same functions:
//!
//! ```ignore
//! pub fn verify(headers: &Headers, body: &[u8], secret: &str) -> Result<()>;
//! /// Every event in the delivery, in order: one push can move several refs (Bitbucket's
//! /// `repo:push`, Azure's `git.push` with several `refUpdates`).
//! pub fn parse_all(headers: &Headers, body: &[u8]) -> Result<Vec<Event>>;
//! /// The host's own id for the delivery, from a header or the body, if it sends one.
//! pub fn delivery_id(headers: &Headers, body: &[u8]) -> Option<String>;
//! /// The host's id ([`crate::RemoteRepo::id`]) of the repository the delivery is about.
//! pub fn repository_id(headers: &Headers, body: &[u8]) -> Option<String>;
//! ```
//!
//! `verify` gets every header of the request (Azure DevOps authenticates with HTTP Basic in
//! `Authorization`). roll's webhook route is one per connected repository, and a host's "test"
//! button sends made-up repositories, so after `verify` the caller drops (as ignored) a delivery
//! whose `repository_id` isn't its link's.
//!
//! `verify` first, always, in constant time; `parse_all` only reads what verified. A delivery
//! roll doesn't act on is [`Event::Ignored`], never an error, so the host isn't told to retry it.
//! Callers go through [`crate::connect`]'s dispatch by kind.
//!
//! Who may do what: hosts often can't say what an author may do (GitLab never does), so
//! `outside: false` on a draft may be believed and `outside: true` means "ask": before anything
//! treats an author as inside (running a merge request's checks on its own, obeying an `@roll`
//! command), the caller asks [`crate::Forge::can_push`]. A fork's merge request is outside code
//! whoever wrote it.
//!
//! Some hosts never deliver a rename, move, deletion or visibility change (GitLab's project
//! hooks), so the caller re-reads the repository by the host's id ([`crate::RemoteRepo::id`],
//! which every host's [`crate::Forge::repository`] takes as the path too) when it reconciles.
//!
//! What a delivery carries can be partial: a merge request's head sha may be short (Bitbucket
//! sends 12 characters) or missing, so the caller re-reads it ([`crate::Forge::change`]); a
//! push's `default_branch` is `false` when the delivery doesn't say, so the caller compares the
//! ref with the default branch it knows; `base_sha` may be empty.

use crate::draft::{ChangeDraft, PushDraft, WorkItemDraft};

/// A delivery's headers, names compared without case.
#[derive(Clone, Copy)]
pub struct Headers<'a>(pub &'a [(String, String)]);

impl<'a> Headers<'a> {
    pub fn get(&self, name: &str) -> Option<&'a str> {
        self.0.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The host's "is this hook alive" delivery.
    Ping,
    Push(PushDraft),
    /// A merge request opened, updated, closed, reopened or merged: its state now.
    Change(ChangeDraft),
    /// An issue opened, edited, closed or reopened: its state now.
    Issue(WorkItemDraft),
    Comment(CommentDraft),
    /// Someone's verdict on a merge request: an approval, a request for changes, or one taken back.
    Review(ReviewDraft),
    /// A thread on a merge request's lines resolved or reopened on the host.
    Resolved { change: u64, thread: String, resolved: bool, by: Option<String> },
    /// The repository itself changed.
    Repository(RepositoryChange),
    /// Verified, but nothing roll acts on: what it was, for the delivery log.
    Ignored(String),
}

/// A comment on an issue or a merge request (`@roll` commands, review notes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentDraft {
    /// The host's id for the comment, as text.
    pub id: String,
    pub on: crate::forge::Thread,
    pub body: String,
    pub author: Option<String>,
    /// The author can't push to the repo, or the host didn't say.
    pub outside: bool,
    pub url: Option<String>,
    /// Where it is in the merge request's diff, when it's on lines.
    pub at: Option<crate::forge::Position>,
    /// The host's id for the thread it's in, as [`crate::Forge::reply`] takes it (GitLab's
    /// discussion, Azure's thread, the first comment's on Bitbucket): `None` when it starts one,
    /// or isn't in one.
    pub thread: Option<String>,
    /// The delivery is an edit of the comment, not its making: never a command (the host may name
    /// the comment's first author, not whoever edited it).
    pub edited: bool,
    /// The host's stable id for the author (GitLab's and Gitea's numeric user id), where it says:
    /// what roll keys its answers about them by, since a username can change hands.
    pub author_id: Option<String>,
}

/// A verdict on a merge request, as the host records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewDraft {
    pub change: u64,
    /// The host's id for the review. Hosts that keep only each person's current verdict
    /// (GitLab's approvals, Bitbucket's, Azure's votes) name it after the person, so a later one
    /// replaces it.
    pub id: String,
    pub author: Option<String>,
    /// As [`CommentDraft::author_id`].
    pub author_id: Option<String>,
    pub verdict: crate::forge::Verdict,
    pub body: String,
    /// The author can't push to the repo, or the host didn't say (it never decides then).
    pub outside: bool,
    /// The head it reviewed, where the host says.
    pub head: Option<String>,
    pub url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepositoryChange {
    /// Moved or renamed: its path now.
    Renamed { path: String },
    Visibility { private: bool },
    DefaultBranch { name: String },
    Deleted,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_names_compare_without_case() {
        let h = [("X-Gitlab-Token".to_string(), "t".to_string())];
        assert_eq!(Headers(&h).get("x-gitlab-token"), Some("t"));
        assert_eq!(Headers(&h).get("x-other"), None);
    }
}
