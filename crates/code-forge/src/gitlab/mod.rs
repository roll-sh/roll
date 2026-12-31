//! GitLab: gitlab.com and self-managed instances, REST v4 (docs/code/hosts/gitlab.md).
//!
//! - [`Client`] is a [`crate::Forge`] for one instance and one token ([`Token`]).
//! - [`verify`], [`parse`] / [`parse_all`] and [`delivery_id`] read the project hook's deliveries.
//!
//! A project is addressed by its full path (`group/subgroup/project`) or by its numeric id,
//! which [`crate::RemoteRepo::id`] carries and which survives renames and moves: a
//! [`crate::RepoPath`] of digits alone is an id.
//!
//! GitLab's issues, merge requests and comments never say what their author may do in the
//! project, so every draft from here is `outside`: [`crate::Forge::can_push`] is what makes an
//! author inside.

mod client;
mod model;
mod webhook;

pub use client::{Client, Token};
pub use webhook::{delivery_id, parse, parse_all, repository_id, signing_token, verify, verify_token, PARSE_HEADERS};
