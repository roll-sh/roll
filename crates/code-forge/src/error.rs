//! What can go wrong talking to a host, sorted by what the caller does next.

use crate::forge::HostKind;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum ForgeError {
    /// The host has no such thing (a plain git remote has no issues): the caller skips it.
    #[error("{host} has no {what}")]
    Unsupported { what: &'static str, host: HostKind },
    /// 404, or 403 on hosts that hide what a token can't see.
    #[error("not found on the host")]
    NotFound,
    /// The host refused the credentials (401, a revoked or expired token): the connection is
    /// lost until someone renews it.
    #[error("the host refused the credentials")]
    Unauthorized,
    /// Retry after the wait, without counting it as a failure.
    #[error("rate limited by the host")]
    RateLimited { retry_after: Option<Duration> },
    /// Any other 4xx: the request itself is wrong, and counts toward giving up.
    #[error("the host answered {status}: {message}")]
    Refused { status: u16, message: String },
    /// Network errors and 5xx: retried for as long as it takes.
    #[error("{0}")]
    Transient(String),
    /// A payload that couldn't be read, or a webhook that didn't verify.
    #[error("{0}")]
    Invalid(String),
    /// A list that couldn't be read whole (it moved under the read, or a page couldn't be read):
    /// what it would say is unknown, never "nothing". Retried later, with the usual backoff.
    #[error("{0}")]
    Incomplete(String),
    /// A list longer than roll reads: unknown too, but the same until it changes, so not retried
    /// on its own (read again when something about it changes).
    #[error("{0}")]
    TooMany(String),
}

impl ForgeError {
    /// Worth trying again without anyone changing anything.
    pub fn retryable(&self) -> bool {
        matches!(self, ForgeError::RateLimited { .. } | ForgeError::Transient(_) | ForgeError::Incomplete(_))
    }
}
