//! Git hosts roll code connects to (docs/code/hosts/). roll is where a repository lives and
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
//! - [`gitlab`], [`bitbucket`] (Cloud), [`bitbucket_dc`] (Data Center), [`gitea`] (Forgejo and Codeberg too), [`azure`]: the hosts;
//!   [`git`]: any git remote over HTTPS, with no API.
//! - [`connect()`]: one way from a connection to an `Arc<dyn Forge>`, and a delivery to its
//!   host's `verify` and `parse`.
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
pub mod bitbucket_dc;
pub mod body;
pub mod connect;
pub mod draft;
pub mod error;
pub mod event;
pub mod forge;
pub mod git;
pub mod gitea;
pub mod gitlab;
pub mod mirror;

pub use draft::{ChangeDraft, ChangeState, DraftState, PushCommit, PushDraft, WorkItemDraft};
pub use connect::{available, connect, delivery_id, delivery_repository, features, kept_headers, parse, verify, verify_headers};
pub use error::ForgeError;
pub use event::{CommentDraft, Event, Headers, ReviewDraft};
pub use mirror::{Ancestry, Blocked, BlockedKind, Mirror, MirrorAction, MirrorConfig, MirrorStatus, PushFailure};
pub use forge::{
    CommitState, CommitStatus, Features, Forge, GitCredentials, HookSpec, HostKind, Login, Me, NewChange, Page, PageRequest, Placed, Position, RemoteRepo, RepoPath, Secret,
    Side, Thread, Verdict,
};

/// The most of one response body a host client reads.
pub const MAX_BODY: usize = 8 << 20;
/// The most items a host client takes from one page, whatever the host sends.
pub const MAX_PAGE: usize = 100;

pub type Result<T> = std::result::Result<T, ForgeError>;

/// A connection's base URL, checked: HTTP(S), a host, no credentials, query or fragment. Whether
/// plain HTTP or a private address may be used is the caller's guarded client's call.
pub fn base_url(s: &str) -> Result<url::Url> {
    let u = url::Url::parse(s.trim()).map_err(|_| ForgeError::Invalid("the base URL isn't a URL".into()))?;
    if !matches!(u.scheme(), "https" | "http") || u.host_str().is_none_or(str::is_empty) {
        return Err(ForgeError::Invalid("the base URL must be an https:// address".into()));
    }
    if !u.username().is_empty() || u.password().is_some() || u.query().is_some() || u.fragment().is_some() {
        return Err(ForgeError::Invalid("the base URL can't carry credentials, a query or a fragment: give the token on its own".into()));
    }
    Ok(u)
}
