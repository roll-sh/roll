//! Git hosts roll code connects to (docs/code/hosts.md). roll is where a repository lives and
//! lands; a host is somewhere it's also kept: history imported byte-exactly, its merge requests
//! and issues read as changes and work items, the landed head mirrored back.
//!
//! A library with no knowledge of roll's own records, like `code-github`:
//!
//! - [`Forge`]: what roll asks of a host, one implementation per host.
//! - [`draft`]: a host's issues, merge requests and pushes as plain drafts.
//! - [`event`]: a webhook delivery, verified and read into an [`Event`].
//! - [`Mirror`]: when to push roll's landed head to a host, so thousands of landings become one
//!   fast-forward push.
//! - [`gitlab`], [`bitbucket`], [`gitea`] (Forgejo and Codeberg too), [`azure`]: the hosts.
//!
//! Rules every host follows:
//!
//! - A host's base URL is a tenant's choice. The `reqwest::Client` is handed in by the caller
//!   (rolld's guarded one: public addresses only, no redirects); nothing here builds its own.
//! - Never size an allocation from a count or length the host sent: read bodies up to
//!   [`MAX_BODY`], pages up to [`MAX_PAGE`] items.
//! - A token never goes in an error, a log line or a `Debug` ([`Secret`]).
//! - Model output and host payloads are untrusted data: an author counts as inside only when the
//!   host says they can push ([`draft::ChangeDraft::fork`], [`draft::WorkItemDraft::outside`]).

pub mod azure;
pub mod bitbucket;
pub mod draft;
pub mod error;
pub mod event;
pub mod forge;
pub mod gitea;
pub mod gitlab;
pub mod mirror;

pub use draft::{ChangeDraft, ChangeState, DraftState, PushCommit, PushDraft, WorkItemDraft};
pub use error::ForgeError;
pub use event::{Event, Headers};
pub use mirror::{Ancestry, Blocked, BlockedKind, Mirror, MirrorAction, MirrorConfig, MirrorStatus, PushFailure};
pub use forge::{
    CommitState, CommitStatus, Features, Forge, GitCredentials, HookSpec, HostKind, NewChange, Page, PageRequest, RemoteRepo, RepoPath, Secret,
    Thread,
};

/// The most of one response body a host client reads.
pub const MAX_BODY: usize = 8 << 20;
/// The most items a host client takes from one page, whatever the host sends.
pub const MAX_PAGE: usize = 100;

pub type Result<T> = std::result::Result<T, ForgeError>;
