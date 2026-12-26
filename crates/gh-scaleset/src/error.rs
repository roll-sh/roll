//! What can go wrong (scaleset's `errors.go`). No error holds a token, a runner config or a
//! successful response's body.

use reqwest::StatusCode;
use std::time::Duration;

pub type Result<T> = std::result::Result<T, Error>;
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// `what` is the request, in words.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not a GitHub URL runners can register at: {0}")]
    ConfigUrl(&'static str),
    /// The caller's [`InstallationTokens`](crate::InstallationTokens) failed.
    #[error("no installation token: {0}")]
    InstallationToken(BoxError),
    /// No whole answer came: a connection that failed or a timeout.
    #[error("{what}: {reason}")]
    Transport { what: &'static str, reason: String },
    /// GitHub answered with an error.
    #[error("{what}: GitHub answered {status}{}{message}{}", if .message.is_empty() { "" } else { ": " }, activity(.activity_id))]
    Api {
        what: &'static str,
        status: StatusCode,
        kind: ApiErrorKind,
        message: String,
        /// The Actions service's `ActivityId` (or GitHub's request id), which GitHub's support asks for.
        activity_id: Option<String>,
    },
    #[error("{what}: GitHub limits the rate{}", retry(.retry_after))]
    RateLimited {
        what: &'static str,
        /// `None`: GitHub didn't say. Wait a minute at least.
        retry_after: Option<Duration>,
    },
    /// A successful answer that isn't what the protocol says.
    #[error("{what}: an answer that can't be used: {reason}")]
    Decode { what: &'static str, reason: String },
    #[error("{what}: an answer over {} bytes", crate::MAX_BODY)]
    TooLarge { what: &'static str },
}

/// The Actions service's own name for an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiErrorKind {
    /// A runner of that name is registered already.
    RunnerExists,
    RunnerNotFound,
    /// The runner can't be removed: its job is still running.
    JobStillRunning,
    Other,
}

fn activity(id: &Option<String>) -> String {
    id.as_ref()
        .map(|id| format!(" (activity {id})"))
        .unwrap_or_default()
}

fn retry(after: &Option<Duration>) -> String {
    after
        .map(|d| format!(", again in {} s", d.as_secs()))
        .unwrap_or_default()
}

impl Error {
    /// The status GitHub refused the request with (not a rate limit's).
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Error::Api { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn kind(&self) -> Option<ApiErrorKind> {
        match self {
            Error::Api { kind, .. } => Some(*kind),
            _ => None,
        }
    }

    pub(crate) fn is_not_found(&self) -> bool {
        self.status() == Some(StatusCode::NOT_FOUND)
            || self.kind() == Some(ApiErrorKind::RunnerNotFound)
    }

    /// Whether the same request may work later with nobody changing anything.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::InstallationToken(_)
            | Error::Transport { .. }
            | Error::RateLimited { .. }
            | Error::Decode { .. } => true,
            Error::Api { status, .. } => {
                status.is_server_error() || *status == StatusCode::REQUEST_TIMEOUT
            }
            Error::ConfigUrl(_) | Error::TooLarge { .. } => false,
        }
    }
}
