//! A webhook delivery from a host. Each host module has the same two functions:
//!
//! ```ignore
//! pub fn verify(headers: &Headers, body: &[u8], secret: &str) -> Result<()>;
//! pub fn parse(headers: &Headers, body: &[u8]) -> Result<Event>;
//! ```
//!
//! `verify` first, always, in constant time; `parse` only reads what verified. A delivery roll
//! doesn't act on is [`Event::Ignored`], never an error, so the host isn't told to retry it.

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
